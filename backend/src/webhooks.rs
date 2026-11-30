//! Customer webhooks: we POST message events to the company's own server,
//! so their system knows the moment a message is sent, delivered or fails.
//!
//! HOW A DELIVERY WORKS
//!   1. Something happens to a message (sent / failed / delivered...). In the
//!      SAME transaction, a row is added to `webhook_deliveries` for every
//!      endpoint subscribed to that event. Nothing is lost if we crash.
//!   2. The dispatcher (this file) claims due rows with SKIP LOCKED and POSTs
//!      them, retrying with growing gaps for about 8 hours.
//!
//! WHAT THE CUSTOMER RECEIVES
//!   POST <their url>
//!   Stemic-Event: message.delivered
//!   Stemic-Delivery: 12345                 (same id on every retry: dedupe on it)
//!   Stemic-Signature: t=1764441600,v1=<hex HMAC-SHA256 of "t.body" with their secret>
//!   {"id": 12345, "event": "message.delivered", "data": {...}}
//!
//! SECURITY
//!   * Signed, so they can check a request really came from us.
//!   * SSRF protection: a customer could register "http://169.254.169.254/"
//!     (the cloud metadata service) or "http://localhost:8081/admin" and make
//!     OUR server call it. So: https only, no private/loopback/link-local
//!     addresses (checked on the URL and again on every DNS lookup, which
//!     also stops "DNS rebinding"), and redirects are never followed.

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use futures::stream::{self, StreamExt};
use hmac::{Hmac, Mac};
use serde_json::{json, Value};
use sha2::Sha256;
use sqlx::PgExecutor;
use tokio::sync::watch;
use uuid::Uuid;

use crate::error::AppError;
use crate::worker::sleep_or_stop;
use crate::AppState;

/// Events a customer can subscribe to.
pub const EVENTS: [&str; 8] = [
    "message.sent",
    "message.failed",
    "message.delivered",
    "message.undelivered",
    "message.bounced",
    "message.complained",
    // Someone texted the company (two-way SMS).
    "message.received",
    // Someone finished a USSD menu or survey (with their answers).
    "flow.completed",
];

const MAX_ATTEMPTS: i32 = 10;
const BATCH: i64 = 50;
const CONCURRENCY: usize = 10;
const TIMEOUT: Duration = Duration::from_secs(10);
const KEEP_DAYS: i32 = 30;

/// Queues `event` for these messages, for every endpoint subscribed to it.
/// Call it with the same transaction (or pool) that changed the messages.
pub async fn enqueue_message_events<'e>(
    db: impl PgExecutor<'e>,
    message_ids: &[i64],
    event: &str,
) -> Result<u64, sqlx::Error> {
    if message_ids.is_empty() {
        return Ok(0);
    }
    let result = sqlx::query(
        "INSERT INTO webhook_deliveries (endpoint_id, client_id, event, payload)
         SELECT e.id, m.client_id, $2, jsonb_build_object(
                    'message_id', m.id,
                    'batch_id', m.batch_id,
                    'channel', m.channel,
                    'recipient', m.recipient,
                    'status', m.status,
                    'delivery_status', m.delivery_status,
                    'error', COALESCE(m.delivery_detail, m.last_error),
                    'provider_message_id', m.provider_message_id,
                    'occurred_at', to_char(now() AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'))
         FROM webhook_endpoints e
         JOIN messages m ON m.client_id = e.client_id
         WHERE e.is_active AND $2 = ANY(e.events) AND m.id = ANY($1)",
    )
    .bind(message_ids)
    .bind(event)
    .execute(db)
    .await?;
    Ok(result.rows_affected())
}

/// Queues a "flow.completed" event: someone finished a USSD menu or survey.
pub async fn enqueue_flow_completed<'e>(
    db: impl PgExecutor<'e>,
    session_id: i64,
) -> Result<u64, sqlx::Error> {
    let result = sqlx::query(
        "INSERT INTO webhook_deliveries (endpoint_id, client_id, event, payload)
         SELECT e.id, s.client_id, 'flow.completed', jsonb_build_object(
                    'session_id', s.id,
                    'flow_id', s.flow_id,
                    'flow_name', f.name,
                    'kind', f.kind,
                    'channel', s.channel,
                    'phone', s.phone,
                    'answers', s.answers,
                    'occurred_at', to_char(now() AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'))
         FROM flow_sessions s
         JOIN flows f ON f.id = s.flow_id
         JOIN webhook_endpoints e ON e.client_id = s.client_id
         WHERE s.id = $1 AND e.is_active AND 'flow.completed' = ANY(e.events)",
    )
    .bind(session_id)
    .execute(db)
    .await?;
    Ok(result.rows_affected())
}

/// Queues a "message.received" event for an inbound SMS.
pub async fn enqueue_inbound_event<'e>(
    db: impl PgExecutor<'e>,
    inbound_id: i64,
) -> Result<u64, sqlx::Error> {
    let result = sqlx::query(
        "INSERT INTO webhook_deliveries (endpoint_id, client_id, event, payload)
         SELECT e.id, i.client_id, 'message.received', jsonb_build_object(
                    'inbound_id', i.id,
                    'from', i.from_number,
                    'to', i.number,
                    'text', i.text,
                    'keyword', k.keyword,
                    'action', i.action,
                    'occurred_at', to_char(i.received_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'))
         FROM inbound_messages i
         JOIN webhook_endpoints e ON e.client_id = i.client_id
         LEFT JOIN keywords k ON k.id = i.keyword_id
         WHERE i.id = $1 AND e.is_active AND 'message.received' = ANY(e.events)",
    )
    .bind(inbound_id)
    .execute(db)
    .await?;
    Ok(result.rows_affected())
}

// ---------------------------------------------------------------------------
// URL checks and the SSRF-safe HTTP client
// ---------------------------------------------------------------------------

/// Is this an address on the public internet (not our own network)?
pub fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, ..] = v4.octets();
            !(v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()        // 169.254.x.x — cloud metadata lives here
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_multicast()
                || v4.is_documentation()
                || a == 0
                || (a == 100 && (64..=127).contains(&b)) // carrier-grade NAT
                || a >= 240)
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_public_ip(IpAddr::V4(v4));
            }
            let first = v6.segments()[0];
            !(v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (first & 0xfe00) == 0xfc00  // unique local fc00::/7
                || (first & 0xffc0) == 0xfe80) // link-local fe80::/10
        }
    }
}

/// Checks a customer's webhook URL. `allow_private` is for local testing only.
pub fn check_url(raw: &str, allow_private: bool) -> Result<reqwest::Url, String> {
    if raw.len() > 2_000 {
        return Err("url is too long".into());
    }
    let url = reqwest::Url::parse(raw.trim())
        .map_err(|_| "url is not a valid web address".to_string())?;
    match url.scheme() {
        "https" => {}
        "http" if allow_private => {}
        _ => return Err("url must start with https://".into()),
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("url must not contain a username or password".into());
    }
    let host = url
        .host_str()
        .ok_or_else(|| "url has no host".to_string())?;
    if !allow_private {
        let lowered = host.to_ascii_lowercase();
        if lowered == "localhost"
            || lowered.ends_with(".localhost")
            || lowered.ends_with(".internal")
        {
            return Err("url must be on the public internet".into());
        }
        let bare = host.trim_start_matches('[').trim_end_matches(']');
        if let Ok(ip) = bare.parse::<IpAddr>() {
            if !is_public_ip(ip) {
                return Err("url must be on the public internet".into());
            }
        }
    }
    Ok(url)
}

/// DNS lookups that drop private addresses, so a public-looking hostname
/// that resolves to 127.0.0.1 or 10.x is refused at connection time.
struct PublicOnlyResolver;

impl reqwest::dns::Resolve for PublicOnlyResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        Box::pin(resolve_public(name.as_str().to_string()))
    }
}

type BoxError = Box<dyn std::error::Error + Send + Sync>;

async fn resolve_public(host: String) -> Result<reqwest::dns::Addrs, BoxError> {
    let found = tokio::net::lookup_host((host.as_str(), 0)).await?;
    let public: Vec<SocketAddr> = found.filter(|a| is_public_ip(a.ip())).collect();
    if public.is_empty() {
        return Err(format!("{host} does not resolve to a public address").into());
    }
    Ok(Box::new(public.into_iter()))
}

/// The HTTP client for webhooks (and SNS subscription confirmations).
pub fn http_client(allow_private: bool) -> reqwest::Client {
    let mut builder = reqwest::Client::builder()
        .timeout(TIMEOUT)
        .connect_timeout(Duration::from_secs(5))
        // Never follow redirects: a public URL could redirect to a private one.
        .redirect(reqwest::redirect::Policy::none())
        .user_agent("Stemic-Webhooks/1.0");
    if !allow_private {
        builder = builder.dns_resolver(Arc::new(PublicOnlyResolver));
    }
    builder.build().expect("webhook HTTP client")
}

/// `t=<unix seconds>,v1=<hex HMAC-SHA256(secret, "<t>.<body>")>`
pub fn signature(secret: &str, timestamp: i64, body: &str) -> String {
    let mut mac =
        Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("HMAC takes any key length");
    mac.update(timestamp.to_string().as_bytes());
    mac.update(b".");
    mac.update(body.as_bytes());
    format!(
        "t={timestamp},v1={}",
        hex::encode(mac.finalize().into_bytes())
    )
}

/// The context string the endpoint's secret is encrypted with.
pub fn secret_context(endpoint_id: Uuid) -> String {
    format!("webhook:{endpoint_id}")
}

// ---------------------------------------------------------------------------
// The dispatcher
// ---------------------------------------------------------------------------

pub async fn run(state: AppState, mut stop: watch::Receiver<bool>) {
    tracing::info!("webhook dispatcher started");
    let mut passes: u64 = 0;
    loop {
        if *stop.borrow() {
            break;
        }
        match deliver_due(&state).await {
            Ok(n) if n as i64 == BATCH => continue, // more waiting: go again at once
            Ok(_) => {}
            Err(err) => tracing::error!("webhook dispatch failed: {err:?}"),
        }
        // About once an hour (1,800 x 2 s), forget old finished deliveries.
        if passes % 1_800 == 0 {
            if let Err(err) = sqlx::query(
                "DELETE FROM webhook_deliveries
                 WHERE status <> 'pending' AND created_at < now() - make_interval(days => $1)",
            )
            .bind(KEEP_DAYS)
            .execute(&state.db)
            .await
            {
                tracing::error!("webhook retention failed: {err:?}");
            }
        }
        passes += 1;
        sleep_or_stop(&mut stop, Duration::from_secs(2)).await;
    }
}

#[derive(sqlx::FromRow)]
struct DueDelivery {
    id: i64,
    event: String,
    payload: Value,
    attempts: i32,
    endpoint_id: Uuid,
    url: String,
    secret_encrypted: String,
    is_active: bool,
}

/// One pass. Public so the tests can run it. Returns how many were attempted.
pub async fn deliver_due(state: &AppState) -> Result<usize, AppError> {
    // Claim: push next_attempt_at out (a 2-minute lease) and count the attempt,
    // so another server won't pick the same rows while we're sending.
    let due: Vec<DueDelivery> = sqlx::query_as(
        "UPDATE webhook_deliveries d
         SET next_attempt_at = now() + interval '2 minutes', attempts = d.attempts + 1
         FROM (SELECT id FROM webhook_deliveries
               WHERE status = 'pending' AND next_attempt_at <= now()
               ORDER BY next_attempt_at LIMIT $1
               FOR UPDATE SKIP LOCKED) picked,
              webhook_endpoints e
         WHERE d.id = picked.id AND e.id = d.endpoint_id
         RETURNING d.id, d.event, d.payload, d.attempts, e.id AS endpoint_id, e.url,
                   e.secret_encrypted, e.is_active",
    )
    .bind(BATCH)
    .fetch_all(&state.db)
    .await?;
    let count = due.len();

    let results: Vec<(i64, i32, Result<u16, String>)> = stream::iter(due)
        .map(|d| async move {
            let outcome = deliver_one(state, &d).await;
            (d.id, d.attempts, outcome)
        })
        .buffer_unordered(CONCURRENCY)
        .collect()
        .await;

    for (id, attempts, outcome) in results {
        match outcome {
            Ok(code) if (200..300).contains(&code) => {
                sqlx::query(
                    "UPDATE webhook_deliveries
                     SET status = 'delivered', delivered_at = now(), last_status_code = $2, last_error = NULL
                     WHERE id = $1",
                )
                .bind(id)
                .bind(code as i32)
                .execute(&state.db)
                .await?;
            }
            other => {
                let (code, error) = match other {
                    Ok(code) => (
                        Some(code as i32),
                        format!("their server answered HTTP {code}"),
                    ),
                    Err(e) => (None, e),
                };
                // 30 s, 1 min, 2 min ... up to 2 h between tries; ~8.5 h in total.
                let wait_secs = (30i64 << (attempts - 1).clamp(0, 8)).min(7_200);
                let give_up = attempts >= MAX_ATTEMPTS;
                sqlx::query(
                    "UPDATE webhook_deliveries
                     SET status = CASE WHEN $2 THEN 'failed' ELSE 'pending' END,
                         next_attempt_at = now() + make_interval(secs => $3::float8),
                         last_status_code = $4, last_error = $5
                     WHERE id = $1",
                )
                .bind(id)
                .bind(give_up)
                .bind(wait_secs as f64)
                .bind(code)
                .bind(error.chars().take(300).collect::<String>())
                .execute(&state.db)
                .await?;
            }
        }
    }
    Ok(count)
}

async fn deliver_one(state: &AppState, d: &DueDelivery) -> Result<u16, String> {
    if !d.is_active {
        return Err("endpoint was disabled".into());
    }
    let secret = state
        .secrets
        .decrypt(&d.secret_encrypted, &secret_context(d.endpoint_id))
        .ok_or_else(|| "signing secret can't be decrypted".to_string())?;
    let body = json!({ "id": d.id, "event": d.event, "data": d.payload }).to_string();
    let timestamp = time::OffsetDateTime::now_utc().unix_timestamp();
    let response = state
        .webhook_http
        .post(&d.url)
        .header("Content-Type", "application/json")
        .header("Stemic-Event", &d.event)
        .header("Stemic-Delivery", d.id.to_string())
        .header("Stemic-Signature", signature(&secret, timestamp, &body))
        .body(body)
        .send()
        .await
        .map_err(|e| format!("couldn't reach their server: {e}"))?;
    Ok(response.status().as_u16())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_addresses_are_refused() {
        for ip in [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "0.0.0.0",
            "::1",
            "fc00::1",
            "fe80::1",
            "::ffff:127.0.0.1",
        ] {
            assert!(!is_public_ip(ip.parse().unwrap()), "{ip} must be refused");
        }
        for ip in ["8.8.8.8", "41.90.64.1", "2606:4700:4700::1111"] {
            assert!(is_public_ip(ip.parse().unwrap()), "{ip} is public");
        }
    }

    #[test]
    fn webhook_urls_are_checked() {
        assert!(check_url("https://hooks.example.com/stemic", false).is_ok());
        assert!(check_url("http://hooks.example.com/stemic", false).is_err());
        assert!(check_url("https://localhost/x", false).is_err());
        assert!(check_url("https://169.254.169.254/latest/meta-data", false).is_err());
        assert!(check_url("https://[::1]/x", false).is_err());
        assert!(check_url("https://user:pw@example.com/", false).is_err());
        assert!(check_url("ftp://example.com/", false).is_err());
        // Local testing only:
        assert!(check_url("http://127.0.0.1:9000/hook", true).is_ok());
    }

    #[test]
    fn signatures_are_stable_and_keyed() {
        let a = signature("whsec_one", 1_764_441_600, "{\"id\":1}");
        assert!(a.starts_with("t=1764441600,v1="));
        assert_eq!(a, signature("whsec_one", 1_764_441_600, "{\"id\":1}"));
        assert_ne!(a, signature("whsec_two", 1_764_441_600, "{\"id\":1}"));
        assert_ne!(a, signature("whsec_one", 1_764_441_600, "{\"id\":2}"));
    }
}
