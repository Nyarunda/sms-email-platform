//! Background workers: the part that actually SENDS the messages.
//!
//! WHY NOT SEND DURING THE API REQUEST?
//! Sending 10,000 SMS can take minutes. If we did it while the client waited,
//! their request would time out, and if our server restarted halfway, we'd
//! lose track of who was messaged. So instead:
//!
//!   1. The API saves every message to the `messages` table as 'queued' and
//!      replies right away ("202 Accepted").
//!   2. Workers loop forever. Each round they:
//!      a. CLAIM a group of queued messages (one SQL statement)
//!      b. SEND them, many at the same time
//!      c. SAVE results in small groups as soon as they're ready
//!
//! PERFORMANCE: steps (a) and (c) touch many messages per database call.
//! Database round-trips are usually the bottleneck, so this is what lets one
//! database keep up with very high volumes.
//!
//! SAFETY
//!   * `FOR UPDATE SKIP LOCKED` lets many workers (on many servers) share the
//!     queue without two taking the same message.
//!   * Each claim gets a random LEASE TOKEN. Results are saved only if the
//!     token still matches ("fencing"): a worker that stalled past its 5-minute
//!     lease can't overwrite what the worker that took over recorded.
//!   * Fencing protects OUR records, not the outside world: if a server dies
//!     after a provider accepted a message but before we saved that, nobody
//!     can know whether it went out. LEASE_EXPIRY_POLICY decides:
//!       - "resend" (default, AT-LEAST-ONCE): send it again after the lease.
//!         A rare duplicate is possible; nothing is silently lost.
//!       - "mark_unknown" (AT-MOST-ONCE): never resend; mark it 'unknown'
//!         (credits kept, since it may have been delivered). For messages
//!         where a duplicate is worse than a gap, like payment reminders.
//!
//!     Saving results in small groups keeps that window small either way.
//!     (Africa's Talking has no idempotency key we could pass to make a
//!     resend harmless, so this choice can't be avoided entirely.)
//!     The same policy applies when a SEND ITSELF has an unknown result
//!     (the request went out but the reply was lost): see FailureKind::Uncertain.
//!   * A lease HEARTBEAT renews the lease every 100 s while a round runs, so
//!     a slow or rate-limited round doesn't lose its messages to another worker.
//!   * Each provider has a PACER (pacer.rs) that keeps sends under its rate
//!     limit. "Slow down" replies pause all workers on the server and don't
//!     use up the message's attempts.

use std::collections::BTreeMap;
use std::time::Duration;

use futures::stream::{self, StreamExt};
use tokio::sync::watch;
use tracing::{error, info, warn};
use uuid::Uuid;

use crate::credits;
use crate::error::AppError;
use crate::models::Channel;
use crate::providers::FailureKind;
use crate::security::mask_recipient;
use crate::webhooks;
use crate::AppState;

/// Give up after this many tries, then refund the credits.
pub const MAX_ATTEMPTS: i32 = 5;
/// If a worker crashes mid-send, other workers may take its messages after this long.
const LEASE_SECONDS: f64 = 300.0;
/// Results are saved in groups of up to this many, as soon as they're ready.
const RESULT_CHUNK: usize = 100;
/// While a round is running, its lease is renewed this often (well inside
/// LEASE_SECONDS), so slow or rate-limited rounds never lose their messages
/// to another worker. See `renew_lease`.
const HEARTBEAT_SECONDS: f64 = LEASE_SECONDS / 3.0;
/// Pause for everyone when a provider says "slow down" without saying how long.
const DEFAULT_THROTTLE_SECONDS: f64 = 5.0;

/// One message ready to send, joined with its batch (which holds the text).
#[derive(Debug, sqlx::FromRow)]
struct Job {
    id: i64,
    recipient: String,
    attempts: i32,
    sender_id: Option<String>,
    subject: Option<String>,
    body: String,
    body_html: Option<String>,
    /// The company's own From address, if it chose one (email only).
    from_address: Option<String>,
    /// WhatsApp only: the template's name at Meta, its language and values.
    wa_template: Option<String>,
    wa_language: Option<String>,
    wa_params: Option<Vec<String>>,
    /// Premium-rate SMS: the service keyword, and the linkId being answered.
    premium_keyword: Option<String>,
    premium_link_id: Option<String>,
}

/// What happened when we tried to send one message.
enum Outcome {
    Sent {
        provider_id: String,
        /// The provider account that sent it (None = the environment fallback).
        account_id: Option<Uuid>,
    },
    /// Try again later. `counts_as_attempt` is false when the provider only
    /// said "slow down": that's not the message's fault.
    Retry {
        delay_seconds: f64,
        error: String,
        counts_as_attempt: bool,
    },
    /// Will never work: mark failed and refund.
    Failed { error: String },
    /// We can't tell whether it was delivered: mark 'unknown', no resend, no refund.
    Unknown { error: String },
}

/// Runs until the stop switch is flipped.
pub async fn run(state: AppState, channel: Channel, mut stop: watch::Receiver<bool>) {
    info!("{} worker started", channel.as_str());
    loop {
        if *stop.borrow() {
            break;
        }
        match run_once(&state, channel).await {
            // Full batch: there's probably more waiting, go again immediately.
            Ok(count) if count as i64 >= state.config.claim_batch_size => continue,
            // Partial batch: queue is nearly empty, take a short breath.
            Ok(count) if count > 0 => sleep_or_stop(&mut stop, Duration::from_millis(50)).await,
            // Empty queue: check again shortly.
            Ok(_) => sleep_or_stop(&mut stop, Duration::from_millis(500)).await,
            Err(err) => {
                // Probably the database is briefly unavailable. Wait and try again.
                error!("{} worker error: {err:?}", channel.as_str());
                sleep_or_stop(&mut stop, Duration::from_secs(5)).await;
            }
        }
    }
    info!("{} worker stopped", channel.as_str());
}

/// One round: claim, send, save. Returns how many messages were handled.
/// Public so the tests can drive the worker step by step.
pub async fn run_once(state: &AppState, channel: Channel) -> Result<usize, AppError> {
    if state.config.lease_expiry_policy == "mark_unknown" {
        mark_expired_leases_unknown(state, channel).await?;
    }
    // A fresh token for this claim. Every result update below must present it.
    let lease = Uuid::new_v4();
    let jobs = claim_jobs(state, channel, lease).await?;
    let count = jobs.len();
    if count == 0 {
        return Ok(0);
    }

    let concurrency = match channel {
        Channel::Sms => state.config.sms_concurrency,
        Channel::Email => state.config.email_concurrency,
        Channel::Whatsapp => state.config.whatsapp_concurrency,
    };

    // `buffer_unordered` keeps up to `concurrency` sends running at once;
    // `ready_chunks` hands us whatever has finished (up to RESULT_CHUNK) so
    // we can save it straight away instead of waiting for the whole batch.
    let finished = stream::iter(jobs)
        .map(|job| {
            let state = state.clone();
            async move {
                let outcome = send_one(&state, channel, &job).await;
                (job, outcome)
            }
        })
        .buffer_unordered(concurrency)
        .ready_chunks(RESULT_CHUNK);
    // Pin the stream in place so we can call `.next()` on it.
    let mut finished = std::pin::pin!(finished);

    let work = async {
        while let Some(results) = finished.next().await {
            save_results(state, channel, lease, results).await?;
        }
        Ok::<(), AppError>(())
    };
    // LEASE HEARTBEAT. A round normally takes seconds, but a slow provider
    // or a low rate limit can stretch it past the 5-minute lease; then
    // another worker would take (and resend) messages we're still working
    // on. So while the round runs, we renew our lease every 100 seconds.
    // `select!` runs both side by side and stops the heartbeat the moment
    // the work finishes.
    let heartbeat = async {
        let mut tick = tokio::time::interval(Duration::from_secs_f64(HEARTBEAT_SECONDS));
        tick.tick().await; // the first tick fires immediately; skip it
        loop {
            tick.tick().await;
            if let Err(err) = renew_lease(state, channel, lease).await {
                warn!("couldn't renew {} lease {lease}: {err:?}", channel.as_str());
            }
        }
    };
    tokio::select! {
        result = work => result?,
        _ = heartbeat => unreachable!("the heartbeat loop never ends"),
    }
    Ok(count)
}

/// Pushes this round's lease forward. Only rows still carrying OUR token are
/// touched, so a lease another worker already took over is never extended.
pub async fn renew_lease(state: &AppState, channel: Channel, lease: Uuid) -> Result<u64, AppError> {
    let result = sqlx::query(
        "UPDATE messages SET next_attempt_at = now() + make_interval(secs => $3)
         WHERE channel = $1 AND status = 'sending' AND lease_token = $2",
    )
    .bind(channel.as_str())
    .bind(lease)
    .bind(LEASE_SECONDS)
    .execute(&state.db)
    .await?;
    Ok(result.rows_affected())
}

/// LEASE_EXPIRY_POLICY=mark_unknown: messages whose worker vanished
/// mid-send are closed as 'unknown' instead of being sent again.
/// Public so the tests can run it. Returns how many were marked.
pub async fn mark_expired_leases_unknown(
    state: &AppState,
    channel: Channel,
) -> Result<u64, AppError> {
    let result = sqlx::query(
        "UPDATE messages
         SET status = 'unknown', lease_token = NULL,
             last_error = 'worker stopped mid-send; delivery unknown, not resent (LEASE_EXPIRY_POLICY=mark_unknown)'
         WHERE channel = $1 AND status = 'sending' AND next_attempt_at <= now()",
    )
    .bind(channel.as_str())
    .execute(&state.db)
    .await?;
    if result.rows_affected() > 0 {
        warn!(
            "{} {} message(s) had an expired lease and were marked unknown",
            result.rows_affected(),
            channel.as_str()
        );
    }
    Ok(result.rows_affected())
}

// Read this SQL in two parts:
//  1. `picked`: choose up to N due messages. `FOR UPDATE SKIP LOCKED` locks
//     them and makes other workers SKIP rows already taken. In the "resend"
//     version, messages stuck in 'sending' whose lease expired (a worker
//     crashed) are picked up again.
//  2. The UPDATE marks them 'sending', counts the attempt, sets a lease
//     time and stamps this claim's token. RETURNING gives the rows back,
//     joined with the batch text.
//
// Two fixed SQL strings (not one built at runtime) so each is easy to read,
// and the database can cache each plan.
const CLAIM_RESEND: &str = "WITH picked AS (
         SELECT id FROM messages
         WHERE channel = $1
           AND status IN ('queued', 'sending')
           AND next_attempt_at <= now()
         ORDER BY next_attempt_at
         LIMIT $2
         FOR UPDATE SKIP LOCKED
     )
     UPDATE messages m
     SET status = 'sending',
         attempts = m.attempts + 1,
         next_attempt_at = now() + make_interval(secs => $3),
         lease_token = $4
     FROM picked, batches b
     LEFT JOIN whatsapp_templates t ON t.id = b.wa_template_id
     WHERE m.id = picked.id AND b.id = m.batch_id
     RETURNING m.id, m.recipient, m.attempts, b.sender_id,
               COALESCE(m.subject_override, b.subject) AS subject,
               COALESCE(m.body_override, b.body) AS body,
               COALESCE(m.body_html_override, b.body_html) AS body_html, b.from_address,
               t.meta_name AS wa_template, t.language AS wa_language,
               COALESCE(m.wa_params, b.wa_params) AS wa_params,
               b.premium_keyword, m.premium_link_id";

const CLAIM_QUEUED_ONLY: &str = "WITH picked AS (
         SELECT id FROM messages
         WHERE channel = $1
           AND status = 'queued'
           AND next_attempt_at <= now()
         ORDER BY next_attempt_at
         LIMIT $2
         FOR UPDATE SKIP LOCKED
     )
     UPDATE messages m
     SET status = 'sending',
         attempts = m.attempts + 1,
         next_attempt_at = now() + make_interval(secs => $3),
         lease_token = $4
     FROM picked, batches b
     LEFT JOIN whatsapp_templates t ON t.id = b.wa_template_id
     WHERE m.id = picked.id AND b.id = m.batch_id
     RETURNING m.id, m.recipient, m.attempts, b.sender_id,
               COALESCE(m.subject_override, b.subject) AS subject,
               COALESCE(m.body_override, b.body) AS body,
               COALESCE(m.body_html_override, b.body_html) AS body_html, b.from_address,
               t.meta_name AS wa_template, t.language AS wa_language,
               COALESCE(m.wa_params, b.wa_params) AS wa_params,
               b.premium_keyword, m.premium_link_id";

/// Takes the next group of due messages and marks them 'sending'.
async fn claim_jobs(
    state: &AppState,
    channel: Channel,
    lease: Uuid,
) -> Result<Vec<Job>, sqlx::Error> {
    let sql = if state.config.lease_expiry_policy == "mark_unknown" {
        CLAIM_QUEUED_ONLY
    } else {
        CLAIM_RESEND
    };
    sqlx::query_as::<_, Job>(sql)
        .bind(channel.as_str())
        .bind(state.config.claim_batch_size)
        .bind(LEASE_SECONDS)
        .bind(lease)
        .fetch_all(&state.db)
        .await
}

async fn send_one(state: &AppState, channel: Channel, job: &Job) -> Outcome {
    let pacer = match channel {
        Channel::Sms => &state.sms_pacer,
        Channel::Email => &state.email_pacer,
        Channel::Whatsapp => &state.whatsapp_pacer,
    };
    // Wait for our slot under the provider's rate limit.
    pacer.wait_turn().await;

    // The router picks the provider account and falls over to the next one
    // when a send certainly didn't go out (routing.rs).
    let delivery = match channel {
        Channel::Sms => match job.premium_keyword.as_deref() {
            // Premium-rate: from the service's shortcode (the batch's sender).
            Some(keyword) => {
                state
                    .providers
                    .send_sms_premium(
                        &state.db,
                        &state.secrets,
                        &job.recipient,
                        &job.body,
                        job.sender_id.as_deref().unwrap_or(""),
                        crate::providers::Premium {
                            keyword,
                            link_id: job.premium_link_id.as_deref(),
                        },
                    )
                    .await
            }
            None => {
                state
                    .providers
                    .send_sms(
                        &state.db,
                        &state.secrets,
                        &job.recipient,
                        &job.body,
                        job.sender_id.as_deref(),
                    )
                    .await
            }
        },
        Channel::Email => {
            let subject = job.subject.as_deref().unwrap_or("(no subject)");
            state
                .providers
                .send_email_from(
                    &state.db,
                    &state.secrets,
                    job.from_address.as_deref(),
                    &job.recipient,
                    subject,
                    &job.body,
                    job.body_html.as_deref(),
                )
                .await
        }
        Channel::Whatsapp => {
            // A WhatsApp batch always has a template (checked when queued).
            let template = job.wa_template.as_deref().unwrap_or("");
            let language = job.wa_language.as_deref().unwrap_or("en");
            let params = job.wa_params.as_deref().unwrap_or(&[]);
            state
                .providers
                .send_whatsapp(
                    &state.db,
                    &state.secrets,
                    &job.recipient,
                    template,
                    language,
                    params,
                )
                .await
        }
    };

    let err = match delivery.result {
        Ok(provider_id) => {
            return Outcome::Sent {
                provider_id,
                account_id: delivery.account_id,
            }
        }
        Err(err) => err,
    };
    let attempts_left = job.attempts < MAX_ATTEMPTS;
    let resend_policy = state.config.lease_expiry_policy != "mark_unknown";
    match err.kind {
        FailureKind::Permanent => Outcome::Failed { error: err.message },
        FailureKind::Temporary if attempts_left => Outcome::Retry {
            delay_seconds: retry_delay_seconds(job.attempts, random_fraction()),
            error: err.message,
            counts_as_attempt: true,
        },
        FailureKind::Temporary => Outcome::Failed { error: err.message },
        FailureKind::Throttled {
            retry_after_seconds,
        } => {
            // Slow down EVERY worker on this server, then try this one again
            // later without using up one of its attempts.
            let pause = retry_after_seconds
                .unwrap_or(DEFAULT_THROTTLE_SECONDS)
                .min(300.0);
            pacer.back_off(Duration::from_secs_f64(pause));
            Outcome::Retry {
                delay_seconds: pause + retry_delay_seconds(1, random_fraction()),
                error: err.message,
                counts_as_attempt: false,
            }
        }
        // It may have been delivered. Resend only if the policy says so and
        // attempts remain; otherwise record "unknown" (keeping the credits,
        // because the customer may have received it).
        FailureKind::Uncertain if resend_policy && attempts_left => Outcome::Retry {
            delay_seconds: retry_delay_seconds(job.attempts, random_fraction()),
            error: err.message,
            counts_as_attempt: true,
        },
        FailureKind::Uncertain => Outcome::Unknown { error: err.message },
    }
}

/// Waits longer after each failure: about 15s, 30s, 60s, 120s, capped at an
/// hour ("exponential backoff" — gives a struggling provider time to recover).
///
/// JITTER: each delay is randomly 75%–125% of that. Without it, 10,000
/// messages that failed together during an outage would all retry at the
/// same second and knock the provider over again ("thundering herd").
/// `fraction` is a random number from 0 to 1 (a parameter, so tests can fix it).
fn retry_delay_seconds(attempts: i32, fraction: f64) -> f64 {
    let base = (15.0 * 2f64.powi(attempts.clamp(1, 20) - 1)).min(3600.0);
    base * (0.75 + 0.5 * fraction.clamp(0.0, 1.0))
}

/// A random number from 0 to 1. A random UUID already holds 122 random bits
/// from the operating system, so we borrow some instead of adding a crate.
fn random_fraction() -> f64 {
    (Uuid::new_v4().as_u128() % 1_000_000) as f64 / 1_000_000.0
}

/// Saves one group of results with a handful of SQL statements.
async fn save_results(
    state: &AppState,
    channel: Channel,
    lease: Uuid,
    results: Vec<(Job, Outcome)>,
) -> Result<(), AppError> {
    // Sort results into three lists. Each list becomes ONE SQL statement.
    // UNNEST turns parallel arrays into rows: ([1,2], ['a','b']) -> (1,'a'), (2,'b').
    let mut sent_ids = Vec::new();
    let mut sent_provider_ids = Vec::new();
    let mut sent_account_ids: Vec<Option<Uuid>> = Vec::new();
    let mut retry_ids = Vec::new();
    let mut retry_delays = Vec::new();
    let mut retry_errors = Vec::new();
    let mut retry_free = Vec::new(); // true = give the attempt back (throttled)
    let mut failed_ids = Vec::new();
    let mut failed_errors = Vec::new();
    let mut unknown_ids = Vec::new();
    let mut unknown_errors = Vec::new();

    for (job, outcome) in results {
        match outcome {
            Outcome::Sent {
                provider_id,
                account_id,
            } => {
                sent_ids.push(job.id);
                sent_provider_ids.push(provider_id);
                sent_account_ids.push(account_id);
            }
            Outcome::Retry {
                delay_seconds,
                error,
                counts_as_attempt,
            } => {
                warn!(
                    "message {} to {} failed (attempt {}/{MAX_ATTEMPTS}), retrying in {delay_seconds}s: {error}",
                    job.id,
                    mask_recipient(&job.recipient), // never log full phone numbers/emails
                    job.attempts
                );
                retry_ids.push(job.id);
                retry_delays.push(delay_seconds);
                retry_errors.push(error);
                retry_free.push(!counts_as_attempt);
            }
            Outcome::Unknown { error } => {
                warn!(
                    "message {} to {}: delivery unknown, not resent: {error}",
                    job.id,
                    mask_recipient(&job.recipient)
                );
                unknown_ids.push(job.id);
                unknown_errors.push(error);
            }
            Outcome::Failed { error } => {
                warn!(
                    "message {} to {} failed permanently: {error}",
                    job.id,
                    mask_recipient(&job.recipient)
                );
                failed_ids.push(job.id);
                failed_errors.push(error);
            }
        }
    }

    // Every update below requires `status = 'sending' AND lease_token = <ours>`:
    // only messages THIS claim still owns are changed. That makes each step
    // safe to repeat, and stops a stale worker overwriting a newer one.

    if !sent_ids.is_empty() {
        // RETURNING tells us which messages THIS claim really updated, so a
        // stale worker never fires a "sent" webhook for someone else's work.
        // Update and webhook queueing share one transaction.
        let mut tx = state.db.begin().await?;
        let updated: Vec<i64> = sqlx::query_scalar(
            "UPDATE messages m
             SET status = 'sent', sent_at = now(), provider_message_id = u.provider_id,
                 provider_account_id = u.account_id, last_error = NULL
             FROM UNNEST($1::bigint[], $2::text[], $4::uuid[]) AS u(id, provider_id, account_id)
             WHERE m.id = u.id AND m.status = 'sending' AND m.lease_token = $3
             RETURNING m.id",
        )
        .bind(&sent_ids)
        .bind(&sent_provider_ids)
        .bind(lease)
        .bind(&sent_account_ids)
        .fetch_all(&mut *tx)
        .await?;
        webhooks::enqueue_message_events(&mut *tx, &updated, "message.sent").await?;
        tx.commit().await?;
    }

    if !retry_ids.is_empty() {
        sqlx::query(
            "UPDATE messages m
             SET status = 'queued', next_attempt_at = now() + make_interval(secs => u.delay), last_error = u.error,
                 attempts = m.attempts - CASE WHEN u.free THEN 1 ELSE 0 END
             FROM UNNEST($1::bigint[], $2::float8[], $3::text[], $5::bool[]) AS u(id, delay, error, free)
             WHERE m.id = u.id AND m.status = 'sending' AND m.lease_token = $4",
        )
        .bind(&retry_ids)
        .bind(&retry_delays)
        .bind(&retry_errors)
        .bind(lease)
        .bind(&retry_free)
        .execute(&state.db)
        .await?;
    }

    if !unknown_ids.is_empty() {
        sqlx::query(
            "UPDATE messages m
             SET status = 'unknown', last_error = u.error
             FROM UNNEST($1::bigint[], $2::text[]) AS u(id, error)
             WHERE m.id = u.id AND m.status = 'sending' AND m.lease_token = $3",
        )
        .bind(&unknown_ids)
        .bind(&unknown_errors)
        .bind(lease)
        .execute(&state.db)
        .await?;
    }

    if !failed_ids.is_empty() {
        refund_failures(state, channel, lease, &failed_ids, &failed_errors).await?;
    }
    Ok(())
}

/// Marks messages failed and refunds their credits — all in ONE transaction,
/// so it's impossible to mark failed without refunding, or the other way round.
async fn refund_failures(
    state: &AppState,
    channel: Channel,
    lease: Uuid,
    ids: &[i64],
    errors: &[String],
) -> Result<(), AppError> {
    let mut tx = state.db.begin().await?;

    // RETURNING tells us exactly which messages WE changed (and their cost).
    let failed: Vec<(i64, Uuid, Uuid, i64)> = sqlx::query_as(
        "UPDATE messages m
         SET status = 'failed', last_error = u.error
         FROM UNNEST($1::bigint[], $2::text[]) AS u(id, error)
         WHERE m.id = u.id AND m.status = 'sending' AND m.lease_token = $3
         RETURNING m.id, m.client_id, m.batch_id, m.credits",
    )
    .bind(ids)
    .bind(errors)
    .bind(lease)
    .fetch_all(&mut *tx)
    .await?;
    let failed_ids: Vec<i64> = failed.iter().map(|f| f.0).collect();
    webhooks::enqueue_message_events(&mut *tx, &failed_ids, "message.failed").await?;

    // Add up refunds per (client, batch) so each client's balance is updated once.
    // A BTreeMap keeps keys SORTED. Locking balance rows in the same order in
    // every worker prevents "deadlocks" (two workers each waiting for the other).
    let mut totals: BTreeMap<(Uuid, Uuid), i64> = BTreeMap::new();
    for (_, client_id, batch_id, credits) in failed {
        *totals.entry((client_id, batch_id)).or_insert(0) += credits;
    }
    for ((client_id, batch_id), amount) in totals {
        credits::refund(&mut tx, client_id, channel, amount, &batch_id.to_string()).await?;
    }

    tx.commit().await?;
    Ok(())
}

/// Sleeps, but wakes up early if the stop switch is flipped.
pub async fn sleep_or_stop(stop: &mut watch::Receiver<bool>, duration: Duration) {
    tokio::select! {
        _ = tokio::time::sleep(duration) => {},
        _ = stop.changed() => {},
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_doubles_with_jitter_and_a_cap() {
        // fraction 0.5 = exactly the base delay
        assert_eq!(retry_delay_seconds(1, 0.5), 15.0);
        assert_eq!(retry_delay_seconds(2, 0.5), 30.0);
        assert_eq!(retry_delay_seconds(4, 0.5), 120.0);
        // jitter range: 75%..125%
        assert_eq!(retry_delay_seconds(1, 0.0), 11.25);
        assert_eq!(retry_delay_seconds(1, 1.0), 18.75);
        // never more than an hour (x1.25), whatever the attempt count
        assert!(retry_delay_seconds(50, 1.0) <= 4500.0);
        let f = random_fraction();
        assert!((0.0..1.0).contains(&f));
    }
}
