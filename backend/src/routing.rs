//! Choosing which provider sends each message.
//!
//! Staff set up PROVIDER ACCOUNTS in the admin API (routes/providers.rs):
//! e.g. "Africa's Talking (main)" at priority 10 and "Backup SMS gateway" at
//! priority 20. For every message the router tries the channel's enabled
//! accounts in priority order:
//!
//! - Success: done. We record which account sent it.
//! - TEMPORARY failure: the message certainly didn't go out, so try the next
//!   account straight away.
//! - THROTTLED ("slow down"): pause that account briefly, try the next.
//! - PERMANENT failure: the recipient is the problem (bad number). Another
//!   provider won't help, so stop.
//! - UNCERTAIN (reply lost): it MAY have been sent. Trying another provider
//!   could deliver it twice, so stop and let the worker's policy decide.
//!
//! CIRCUIT BREAKER: an account that fails 5 times in a row is skipped for
//! 30 seconds ("the circuit opens"), so a provider outage doesn't make every
//! message wait for a timeout before falling over to the backup.
//!
//! If no account is set up for a channel, the provider from the environment
//! variables (SMS_PROVIDER / EMAIL_PROVIDER) is used, as before.
//!
//! CHANGES WITHOUT RESTARTS: the account list is re-read from the database
//! every 30 seconds, and immediately on the server where staff made a change.

use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

use crate::models::Channel;
use crate::providers::{EmailProvider, FailureKind, SendError, SmsProvider};
use crate::secrets::SecretBox;
use crate::whatsapp::WhatsappProvider;

/// How long a loaded account list is trusted before re-reading it.
const RELOAD_EVERY: Duration = Duration::from_secs(30);
/// Consecutive failures that open an account's circuit...
const TRIP_AFTER: u32 = 5;
/// ...and for how long it is then skipped.
const COOL_DOWN: Duration = Duration::from_secs(30);
/// Pause after "slow down" when the provider doesn't say for how long.
const DEFAULT_THROTTLE: Duration = Duration::from_secs(5);

/// The context string a provider account's secret is encrypted with: the
/// encrypted value only opens for THIS account (copying it to another row fails).
pub fn secret_context(account_id: Uuid) -> String {
    format!("provider:{account_id}")
}

// ---------------------------------------------------------------------------
// Circuit breaker (one per account, kept across reloads)
// ---------------------------------------------------------------------------

#[derive(Default)]
pub struct Breaker {
    consecutive_failures: AtomicU32,
    open_until: Mutex<Option<Instant>>,
    last_error: Mutex<Option<String>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    // A panic while holding one of these tiny locks can't leave bad data.
    m.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl Breaker {
    fn is_open(&self, now: Instant) -> bool {
        (*lock(&self.open_until)).is_some_and(|until| until > now)
    }

    fn succeeded(&self) {
        self.consecutive_failures.store(0, Ordering::Relaxed);
    }

    fn failed(&self, error: &str) {
        *lock(&self.last_error) = Some(error.chars().take(300).collect());
        let failures = self.consecutive_failures.fetch_add(1, Ordering::Relaxed) + 1;
        if failures >= TRIP_AFTER {
            self.pause(COOL_DOWN);
            self.consecutive_failures.store(0, Ordering::Relaxed);
            tracing::warn!("provider circuit opened after {failures} failures in a row: {error}");
        }
    }

    fn pause(&self, how_long: Duration) {
        let until = Instant::now() + how_long;
        let mut open_until = lock(&self.open_until);
        if (*open_until).is_none_or(|current| current < until) {
            *open_until = Some(until);
        }
    }

    fn health(&self) -> (u32, Option<u64>, Option<String>) {
        let now = Instant::now();
        let paused_for = (*lock(&self.open_until))
            .filter(|until| *until > now)
            .map(|until| (until - now).as_secs().max(1));
        (
            self.consecutive_failures.load(Ordering::Relaxed),
            paused_for,
            lock(&self.last_error).clone(),
        )
    }
}

// ---------------------------------------------------------------------------
// The loaded account list
// ---------------------------------------------------------------------------

pub struct Route<P> {
    pub account_id: Uuid,
    pub name: String,
    provider: Arc<P>,
    breaker: Arc<Breaker>,
}

// By hand: `derive` would demand `P: Clone`, but only the Arcs are copied.
impl<P> Clone for Route<P> {
    fn clone(&self) -> Self {
        Route {
            account_id: self.account_id,
            name: self.name.clone(),
            provider: self.provider.clone(),
            breaker: self.breaker.clone(),
        }
    }
}

#[derive(Default)]
struct Snapshot {
    loaded_at: Option<Instant>,
    sms: Vec<Route<SmsProvider>>,
    email: Vec<Route<EmailProvider>>,
    whatsapp: Vec<Route<WhatsappProvider>>,
    /// Accounts that couldn't be built (missing setting, undecryptable secret).
    problems: HashMap<Uuid, String>,
}

/// Health of one account, for the admin API.
#[derive(Serialize)]
pub struct AccountHealth {
    /// "active", "paused" (circuit open), "misconfigured" or "disabled".
    pub state: &'static str,
    pub consecutive_failures: u32,
    pub paused_for_seconds: Option<u64>,
    pub last_error: Option<String>,
    pub problem: Option<String>,
}

pub struct ProviderRouter {
    fallback_sms: Arc<SmsProvider>,
    fallback_email: Arc<EmailProvider>,
    /// WhatsApp has no environment-variable provider: only admin accounts.
    fallback_whatsapp: Arc<WhatsappProvider>,
    snapshot: RwLock<Arc<Snapshot>>,
    /// Only one reload at a time.
    reload_lock: tokio::sync::Mutex<()>,
    /// Set when staff change an account on this server: reload before the next send.
    stale: AtomicBool,
    breakers: Mutex<HashMap<Uuid, Arc<Breaker>>>,
    /// Test kinds ("console", "fail-*") are refused in production.
    allow_test_kinds: bool,
}

/// What a send produced, and which account (if any) handled it.
pub struct Delivery {
    pub result: Result<String, SendError>,
    pub account_id: Option<Uuid>,
}

impl ProviderRouter {
    pub fn new(
        fallback_sms: Arc<SmsProvider>,
        fallback_email: Arc<EmailProvider>,
        allow_test_kinds: bool,
    ) -> Self {
        ProviderRouter {
            fallback_sms,
            fallback_email,
            fallback_whatsapp: Arc::new(WhatsappProvider::NotConfigured),
            snapshot: RwLock::new(Arc::new(Snapshot::default())),
            reload_lock: tokio::sync::Mutex::new(()),
            stale: AtomicBool::new(true),
            breakers: Mutex::new(HashMap::new()),
            allow_test_kinds,
        }
    }

    /// Call after any change to provider accounts.
    pub fn invalidate(&self) {
        self.stale.store(true, Ordering::Release);
    }

    pub fn allows_test_kinds(&self) -> bool {
        self.allow_test_kinds
    }

    fn current(&self) -> Arc<Snapshot> {
        self.snapshot
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn needs_reload(&self, snapshot: &Snapshot) -> bool {
        self.stale.load(Ordering::Acquire)
            || snapshot
                .loaded_at
                .is_none_or(|at| at.elapsed() >= RELOAD_EVERY)
    }

    /// The account list, re-read from the database when it's out of date.
    async fn fresh(&self, db: &PgPool, secrets: &SecretBox) -> Arc<Snapshot> {
        let snapshot = self.current();
        if !self.needs_reload(&snapshot) {
            return snapshot;
        }
        let _guard = self.reload_lock.lock().await;
        // Someone else may have reloaded while we waited for the lock.
        let snapshot = self.current();
        if !self.needs_reload(&snapshot) {
            return snapshot;
        }
        self.stale.store(false, Ordering::Release);
        let loaded = match self.load(db, secrets).await {
            Ok(loaded) => loaded,
            Err(err) => {
                // Database trouble: keep using the old list, try again later.
                tracing::error!("couldn't load provider accounts: {err}");
                Snapshot {
                    loaded_at: Some(Instant::now()),
                    sms: snapshot.sms.iter().map(Route::clone_route).collect(),
                    email: snapshot.email.iter().map(Route::clone_route).collect(),
                    whatsapp: snapshot.whatsapp.iter().map(Route::clone_route).collect(),
                    problems: snapshot.problems.clone(),
                }
            }
        };
        let loaded = Arc::new(loaded);
        *self
            .snapshot
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = loaded.clone();
        loaded
    }

    fn breaker(&self, account_id: Uuid) -> Arc<Breaker> {
        lock(&self.breakers).entry(account_id).or_default().clone()
    }

    async fn load(&self, db: &PgPool, secrets: &SecretBox) -> Result<Snapshot, sqlx::Error> {
        let rows: Vec<(Uuid, String, String, String, Value, Option<String>)> = sqlx::query_as(
            "SELECT id, name, channel, kind, settings, secret_encrypted
             FROM provider_accounts WHERE is_enabled AND channel IN ('sms', 'email', 'whatsapp')
             ORDER BY priority, created_at",
        )
        .fetch_all(db)
        .await?;

        let mut snapshot = Snapshot {
            loaded_at: Some(Instant::now()),
            ..Snapshot::default()
        };
        for (id, name, channel, kind, settings, secret_encrypted) in rows {
            let secret = match decrypt_secret(secrets, id, secret_encrypted.as_deref()) {
                Ok(secret) => secret,
                Err(problem) => {
                    snapshot.problems.insert(id, problem);
                    continue;
                }
            };
            if !self.allow_test_kinds && is_test_kind(&kind) {
                snapshot.problems.insert(
                    id,
                    format!("\"{kind}\" is a test kind and is off in production"),
                );
                continue;
            }
            let breaker = self.breaker(id);
            match channel.as_str() {
                "sms" => match SmsProvider::from_account(&kind, &settings, &secret) {
                    Ok(provider) => snapshot.sms.push(Route {
                        account_id: id,
                        name,
                        provider: Arc::new(provider),
                        breaker,
                    }),
                    Err(problem) => {
                        snapshot.problems.insert(id, problem);
                    }
                },
                "email" => match EmailProvider::from_account(&kind, &settings, &secret).await {
                    Ok(provider) => snapshot.email.push(Route {
                        account_id: id,
                        name,
                        provider: Arc::new(provider),
                        breaker,
                    }),
                    Err(problem) => {
                        snapshot.problems.insert(id, problem);
                    }
                },
                "whatsapp" => match WhatsappProvider::from_account(&kind, &settings, &secret) {
                    Ok(provider) => snapshot.whatsapp.push(Route {
                        account_id: id,
                        name,
                        provider: Arc::new(provider),
                        breaker,
                    }),
                    Err(problem) => {
                        snapshot.problems.insert(id, problem);
                    }
                },
                other => {
                    snapshot
                        .problems
                        .insert(id, format!("unknown channel {other}"));
                }
            }
        }
        Ok(snapshot)
    }

    // -----------------------------------------------------------------------
    // Sending
    // -----------------------------------------------------------------------

    pub async fn send_sms(
        &self,
        db: &PgPool,
        secrets: &SecretBox,
        to: &str,
        text: &str,
        sender: Option<&str>,
    ) -> Delivery {
        let snapshot = self.fresh(db, secrets).await;
        if snapshot.sms.is_empty() {
            return Delivery {
                result: self.fallback_sms.send(to, text, sender).await,
                account_id: None,
            };
        }
        try_in_order(&snapshot.sms, |provider| async move {
            provider.send(to, text, sender).await
        })
        .await
    }

    /// Premium-rate SMS: only accounts that can send it are tried (others
    /// are skipped, not counted as failures).
    pub async fn send_sms_premium(
        &self,
        db: &PgPool,
        secrets: &SecretBox,
        to: &str,
        text: &str,
        shortcode: &str,
        premium: crate::providers::Premium<'_>,
    ) -> Delivery {
        let snapshot = self.fresh(db, secrets).await;
        let capable: Vec<Route<SmsProvider>> = snapshot
            .sms
            .iter()
            .filter(|route| route.provider.supports_premium())
            .cloned()
            .collect();
        if capable.is_empty() {
            return Delivery {
                result: self
                    .fallback_sms
                    .send_premium(to, text, shortcode, premium)
                    .await,
                account_id: None,
            };
        }
        try_in_order(&capable, |provider| async move {
            provider.send_premium(to, text, shortcode, premium).await
        })
        .await
    }

    pub async fn send_email(
        &self,
        db: &PgPool,
        secrets: &SecretBox,
        to: &str,
        subject: &str,
        body_text: &str,
        body_html: Option<&str>,
    ) -> Delivery {
        self.send_email_from(db, secrets, None, to, subject, body_text, body_html)
            .await
    }

    /// Like `send_email`, from a company's verified address.
    #[allow(clippy::too_many_arguments)]
    pub async fn send_email_from(
        &self,
        db: &PgPool,
        secrets: &SecretBox,
        from: Option<&str>,
        to: &str,
        subject: &str,
        body_text: &str,
        body_html: Option<&str>,
    ) -> Delivery {
        let snapshot = self.fresh(db, secrets).await;
        if snapshot.email.is_empty() {
            return Delivery {
                result: self
                    .fallback_email
                    .send_from(from, to, subject, body_text, body_html)
                    .await,
                account_id: None,
            };
        }
        try_in_order(&snapshot.email, |provider| async move {
            provider
                .send_from(from, to, subject, body_text, body_html)
                .await
        })
        .await
    }

    /// Sends one WhatsApp template message.
    pub async fn send_whatsapp(
        &self,
        db: &PgPool,
        secrets: &SecretBox,
        to: &str,
        template: &str,
        language: &str,
        params: &[String],
    ) -> Delivery {
        let snapshot = self.fresh(db, secrets).await;
        if snapshot.whatsapp.is_empty() {
            return Delivery {
                result: self
                    .fallback_whatsapp
                    .send_template(to, template, language, params)
                    .await,
                account_id: None,
            };
        }
        try_in_order(&snapshot.whatsapp, |provider| async move {
            provider.send_template(to, template, language, params).await
        })
        .await
    }

    /// The WhatsApp account templates are registered with (the first one).
    pub async fn primary_whatsapp(
        &self,
        db: &PgPool,
        secrets: &SecretBox,
    ) -> (Option<Uuid>, Arc<WhatsappProvider>) {
        let snapshot = self.fresh(db, secrets).await;
        match snapshot.whatsapp.first() {
            Some(route) => (Some(route.account_id), route.provider.clone()),
            None => (None, self.fallback_whatsapp.clone()),
        }
    }

    /// The email provider that holds companies' sending domains: the first
    /// working email account, else the environment fallback. (A domain is
    /// verified in ONE provider account; backups need it added there too.)
    pub async fn primary_email(
        &self,
        db: &PgPool,
        secrets: &SecretBox,
    ) -> (Option<Uuid>, Arc<EmailProvider>) {
        let snapshot = self.fresh(db, secrets).await;
        match snapshot.email.first() {
            Some(route) => (Some(route.account_id), route.provider.clone()),
            None => (None, self.fallback_email.clone()),
        }
    }

    /// Health of one account, for the admin API.
    pub async fn health(
        &self,
        db: &PgPool,
        secrets: &SecretBox,
        account_id: Uuid,
        is_enabled: bool,
    ) -> AccountHealth {
        let snapshot = self.fresh(db, secrets).await;
        let (consecutive_failures, paused_for_seconds, last_error) =
            self.breaker(account_id).health();
        let problem = snapshot.problems.get(&account_id).cloned();
        let state = if !is_enabled {
            "disabled"
        } else if problem.is_some() {
            "misconfigured"
        } else if paused_for_seconds.is_some() {
            "paused"
        } else {
            "active"
        };
        AccountHealth {
            state,
            consecutive_failures,
            paused_for_seconds,
            last_error,
            problem,
        }
    }

    /// Which accounts a channel uses right now, in order (for the admin API).
    pub async fn active_order(
        &self,
        db: &PgPool,
        secrets: &SecretBox,
        channel: Channel,
    ) -> Vec<Uuid> {
        let snapshot = self.fresh(db, secrets).await;
        match channel {
            Channel::Sms => snapshot.sms.iter().map(|r| r.account_id).collect(),
            Channel::Email => snapshot.email.iter().map(|r| r.account_id).collect(),
            Channel::Whatsapp => snapshot.whatsapp.iter().map(|r| r.account_id).collect(),
        }
    }
}

impl<P> Route<P> {
    fn clone_route(&self) -> Route<P> {
        Route {
            account_id: self.account_id,
            name: self.name.clone(),
            provider: self.provider.clone(),
            breaker: self.breaker.clone(),
        }
    }
}

/// The routing rule from the top of this file.
async fn try_in_order<P, F, Fut>(routes: &[Route<P>], send: F) -> Delivery
where
    F: Fn(Arc<P>) -> Fut,
    Fut: Future<Output = Result<String, SendError>>,
{
    let now = Instant::now();
    let mut last: Option<Delivery> = None;
    for route in routes.iter().filter(|r| !r.breaker.is_open(now)) {
        match send(route.provider.clone()).await {
            Ok(provider_id) => {
                route.breaker.succeeded();
                return Delivery {
                    result: Ok(provider_id),
                    account_id: Some(route.account_id),
                };
            }
            Err(err) => match err.kind {
                // Certainly not sent: the next account may do better.
                FailureKind::Temporary => {
                    route.breaker.failed(&err.message);
                    tracing::warn!(
                        "{} failed, trying the next provider: {}",
                        route.name,
                        err.message
                    );
                    last = Some(Delivery {
                        result: Err(err),
                        account_id: Some(route.account_id),
                    });
                }
                FailureKind::Throttled {
                    retry_after_seconds,
                } => {
                    let pause = retry_after_seconds
                        .map(|s| Duration::from_secs_f64(s.min(300.0)))
                        .unwrap_or(DEFAULT_THROTTLE);
                    route.breaker.pause(pause);
                    last = Some(Delivery {
                        result: Err(err),
                        account_id: Some(route.account_id),
                    });
                }
                // Recipient problem: no other provider will help. The provider
                // itself worked, so this doesn't count against it.
                FailureKind::Permanent => {
                    route.breaker.succeeded();
                    return Delivery {
                        result: Err(err),
                        account_id: Some(route.account_id),
                    };
                }
                // May have been sent: never risk a second copy elsewhere.
                FailureKind::Uncertain => {
                    route.breaker.failed(&err.message);
                    return Delivery {
                        result: Err(err),
                        account_id: Some(route.account_id),
                    };
                }
            },
        }
    }
    last.unwrap_or_else(|| Delivery {
        result: Err(SendError::temporary(
            "every provider for this channel is paused after repeated failures",
        )),
        account_id: None,
    })
}

/// Test kinds: fine for development and staging drills, refused in production.
pub fn is_test_kind(kind: &str) -> bool {
    matches!(kind, "console" | "fail-temporary" | "fail-permanent")
}

/// Opens an account's encrypted credentials. No secret = an empty object.
pub fn decrypt_secret(
    secrets: &SecretBox,
    account_id: Uuid,
    stored: Option<&str>,
) -> Result<Value, String> {
    let Some(stored) = stored else {
        return Ok(Value::Object(Default::default()));
    };
    let plaintext = secrets
        .decrypt(stored, &secret_context(account_id))
        .ok_or("its credentials can't be decrypted (was SECRETS_ENCRYPTION_KEY changed without SECRETS_ENCRYPTION_KEY_PREVIOUS?)")?;
    serde_json::from_str(&plaintext).map_err(|_| "its stored credentials are damaged".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::simulated_failure;

    /// A pretend provider for these tests.
    #[derive(Clone, Copy)]
    enum Fake {
        Works,
        Fails(FailureKind),
    }

    fn route(fake: Fake) -> Route<Fake> {
        Route {
            account_id: Uuid::new_v4(),
            name: "fake".into(),
            provider: Arc::new(fake),
            breaker: Arc::new(Breaker::default()),
        }
    }

    async fn run(routes: &[Route<Fake>]) -> Delivery {
        try_in_order(routes, |fake: Arc<Fake>| async move {
            match *fake {
                Fake::Works => Ok("sent".to_string()),
                Fake::Fails(kind) => Err(simulated_failure(kind)),
            }
        })
        .await
    }

    use Fake::{Fails, Works};

    #[tokio::test]
    async fn temporary_failures_fall_over_to_the_next_account() {
        let routes = [route(Fails(FailureKind::Temporary)), route(Works)];
        let delivery = run(&routes).await;
        assert_eq!(delivery.result.unwrap(), "sent");
        assert_eq!(delivery.account_id, Some(routes[1].account_id));
    }

    #[tokio::test]
    async fn uncertain_and_permanent_never_fall_over() {
        for kind in [FailureKind::Uncertain, FailureKind::Permanent] {
            let routes = [route(Fails(kind)), route(Works)];
            let delivery = run(&routes).await;
            assert!(delivery.result.is_err(), "{kind:?} must not try the backup");
            assert_eq!(delivery.account_id, Some(routes[0].account_id));
        }
    }

    #[tokio::test]
    async fn the_circuit_opens_after_repeated_failures() {
        let routes = [route(Fails(FailureKind::Temporary)), route(Works)];
        for _ in 0..TRIP_AFTER {
            run(&routes).await;
        }
        assert!(routes[0].breaker.is_open(Instant::now()));
        // While open, the broken account is skipped entirely.
        let delivery = run(&routes).await;
        assert_eq!(delivery.account_id, Some(routes[1].account_id));
        let (_, paused_for, last_error) = routes[0].breaker.health();
        assert!(paused_for.is_some() && last_error.is_some());
    }

    #[tokio::test]
    async fn all_paused_is_a_temporary_failure() {
        let routes = [route(Fails(FailureKind::Throttled {
            retry_after_seconds: Some(60.0),
        }))];
        let first = run(&routes).await;
        assert!(matches!(
            first.result.unwrap_err().kind,
            FailureKind::Throttled { .. }
        ));
        let second = run(&routes).await;
        assert_eq!(second.result.unwrap_err().kind, FailureKind::Temporary);
        assert_eq!(second.account_id, None);
    }
}
