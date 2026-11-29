//! Sending SMS and email.
//!
//! What happens when a client calls POST /v1/sms:
//!
//!   1. Check the input (valid numbers? message not empty?)          — validation.rs
//!   2. Work out the cost (segments x recipients)                     — sms_segments.rs
//!   3. In ONE database transaction:
//!        a. create a batch row
//!        b. take the credits (fails if not enough)                   — credits.rs
//!        c. add one 'queued' message row per recipient
//!   4. Reply "202 Accepted" with the batch ID — right away.
//!   5. Later, the background worker sends the messages               — worker.rs
//!
//! The client can check progress with GET /v1/batches/{id}.

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::auth::{ClientPrincipal, Member};
use crate::credits;
use crate::error::{is_unique_violation, AppError};
use crate::models::Channel;
use crate::permissions::perm;
use crate::sms_segments::sms_segments;
use crate::validation::{dedupe, normalize_email, normalize_phone};
use crate::AppState;

/// Most recipients allowed in a single request. Bigger lists: split into several requests.
const MAX_RECIPIENTS: usize = 10_000;
/// About 10 SMS segments. Longer than this is almost always a mistake.
const MAX_SMS_CHARS: usize = 1_600;
const MAX_EMAIL_BODY_CHARS: usize = 100_000;
/// HTML is wordier than text; still well under the 2 MB request limit.
const MAX_EMAIL_HTML_CHARS: usize = 500_000;

// ---------------------------------------------------------------------------
// POST /v1/sms
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(deny_unknown_fields)] // reject unexpected fields instead of silently ignoring them
pub struct SendSmsRequest {
    /// Phone numbers in international format, e.g. ["+447700900123", "+14155550123"]
    to: Vec<String>,
    message: String,
}

pub async fn send_sms(
    client: Member<perm::SmsSend>,
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<SendSmsRequest>,
) -> Result<(StatusCode, Json<Value>), AppError> {
    // 1. Validate the message.
    // NUL characters can't be stored in PostgreSQL and are never legitimate in a message.
    if req.message.contains('\0') {
        return Err(AppError::BadRequest(
            "message contains invalid characters".into(),
        ));
    }
    if req.message.trim().is_empty() {
        return Err(AppError::BadRequest("message cannot be empty".into()));
    }
    if req.message.chars().count() > MAX_SMS_CHARS {
        return Err(AppError::BadRequest(format!(
            "message is longer than {MAX_SMS_CHARS} characters"
        )));
    }

    // 2. Validate every phone number. Report ALL bad ones at once, not just the first.
    let mut good = Vec::with_capacity(req.to.len());
    let mut bad = Vec::new();
    for raw in req.to {
        match normalize_phone(&raw) {
            Some(phone) => good.push(phone),
            None => bad.push(raw),
        }
    }
    if !bad.is_empty() {
        return Err(AppError::BadRequest(format!(
            "{} invalid phone number(s). Use international format with country code, \
             like +447700900123. First invalid: {}",
            bad.len(),
            bad.iter().take(10).cloned().collect::<Vec<_>>().join(", ")
        )));
    }
    let recipients = check_recipient_count(dedupe(good))?;

    // 3. Cost per recipient = number of segments.
    let credits_each = sms_segments(&req.message);

    let batch = NewBatch {
        channel: Channel::Sms,
        sender_id: client.sender_id.clone(),
        subject: None,
        body: req.message,
        body_html: None,
        recipients,
        credits_each,
    };
    let response = create_batch(&state, &client, super::idempotency_key(&headers)?, batch).await?;
    Ok((StatusCode::ACCEPTED, Json(response)))
}

// ---------------------------------------------------------------------------
// POST /v1/email
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(deny_unknown_fields)] // reject unexpected fields instead of silently ignoring them
pub struct SendEmailRequest {
    to: Vec<String>,
    subject: String,
    /// Plain-text version (always required: spam filters and screen readers need it).
    body: String,
    /// Optional HTML version, shown by email apps that support it.
    html: Option<String>,
}

pub async fn send_email(
    client: Member<perm::EmailSend>,
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<SendEmailRequest>,
) -> Result<(StatusCode, Json<Value>), AppError> {
    let subject = req.subject.trim().to_string();
    if subject.is_empty() || subject.chars().count() > 200 {
        return Err(AppError::BadRequest(
            "subject must be 1-200 characters".into(),
        ));
    }
    // SECURITY: a line break in the subject could let an attacker add their own
    // email headers (e.g. "Bcc: thousands@of.people"). This is "header injection".
    if subject.chars().any(|c| c.is_control()) {
        return Err(AppError::BadRequest(
            "subject cannot contain line breaks or control characters".into(),
        ));
    }
    if req.body.contains('\0') {
        return Err(AppError::BadRequest(
            "body contains invalid characters".into(),
        ));
    }
    if let Some(html) = &req.html {
        if html.contains('\0')
            || html.trim().is_empty()
            || html.chars().count() > MAX_EMAIL_HTML_CHARS
        {
            return Err(AppError::BadRequest(format!(
                "html must be 1-{MAX_EMAIL_HTML_CHARS} characters with no invalid characters"
            )));
        }
    }
    if req.body.trim().is_empty() || req.body.chars().count() > MAX_EMAIL_BODY_CHARS {
        return Err(AppError::BadRequest(format!(
            "body must be 1-{MAX_EMAIL_BODY_CHARS} characters"
        )));
    }

    let mut good = Vec::with_capacity(req.to.len());
    let mut bad = Vec::new();
    for raw in req.to {
        match normalize_email(&raw) {
            Some(email) => good.push(email),
            None => bad.push(raw),
        }
    }
    if !bad.is_empty() {
        return Err(AppError::BadRequest(format!(
            "{} invalid email address(es). First invalid: {}",
            bad.len(),
            bad.iter().take(10).cloned().collect::<Vec<_>>().join(", ")
        )));
    }
    let recipients = check_recipient_count(dedupe(good))?;

    let batch = NewBatch {
        channel: Channel::Email,
        sender_id: None,
        subject: Some(subject),
        body: req.body,
        body_html: req.html,
        recipients,
        credits_each: 1, // 1 credit per email
    };
    let response = create_batch(&state, &client, super::idempotency_key(&headers)?, batch).await?;
    Ok((StatusCode::ACCEPTED, Json(response)))
}

// ---------------------------------------------------------------------------
// Shared: charge credits and queue the messages
// ---------------------------------------------------------------------------

struct NewBatch {
    channel: Channel,
    sender_id: Option<String>,
    subject: Option<String>,
    body: String,
    body_html: Option<String>,
    recipients: Vec<String>,
    credits_each: i64,
}

async fn create_batch(
    state: &AppState,
    client: &ClientPrincipal,
    idempotency_key: Option<String>,
    batch: NewBatch,
) -> Result<Value, AppError> {
    let message_count = batch.recipients.len() as i64;
    let total_credits = batch.credits_each * message_count;

    // Everything below happens in one transaction. If ANY step fails (for
    // example, not enough credits), the whole thing is cancelled ("rolled back")
    // automatically when `tx` is dropped without `commit()`.
    let mut tx = state.db.begin().await?;

    // a. Same Idempotency-Key as an earlier request? Return that batch instead
    //    of sending (and charging) twice.
    if let Some(key) = &idempotency_key {
        let existing: Option<(Uuid, i32, i64)> = sqlx::query_as(
            "SELECT id, total_messages, credits_charged FROM batches
             WHERE client_id = $1 AND idempotency_key = $2",
        )
        .bind(client.client_id)
        .bind(key)
        .fetch_optional(&mut *tx)
        .await?;

        if let Some((batch_id, total, charged)) = existing {
            return Ok(json!({
                "batch_id": batch_id,
                "status": "already_accepted",
                "messages": total,
                "credits_charged": charged,
                "note": "A request with this Idempotency-Key was already accepted; nothing new was sent."
            }));
        }
    }

    // b. Create the batch.
    let batch_id: Uuid = sqlx::query_scalar(
        "INSERT INTO batches
            (client_id, channel, sender_id, subject, body, total_messages, credits_charged, idempotency_key, body_html)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
         RETURNING id",
    )
    .bind(client.client_id)
    .bind(batch.channel.as_str())
    .bind(&batch.sender_id)
    .bind(&batch.subject)
    .bind(&batch.body)
    .bind(message_count as i32)
    .bind(total_credits)
    .bind(&idempotency_key)
    .bind(&batch.body_html)
    .fetch_one(&mut *tx)
    .await
    .map_err(|err| {
        if is_unique_violation(&err) {
            // Two requests with the same key arrived at the same moment.
            AppError::Conflict("a request with this Idempotency-Key is already being processed".into())
        } else {
            AppError::from(err)
        }
    })?;

    // c. Take the credits. Returns InsufficientCredits (HTTP 402) if not enough.
    let balance_after = credits::debit(
        &mut tx,
        client.client_id,
        batch.channel,
        total_credits,
        &batch_id.to_string(),
    )
    .await?;

    // d. FAIR QUEUEING. Workers send the messages whose `next_attempt_at`
    //    is earliest. If we stamped all of a 1,000,000-message batch with
    //    "now", every company that sends after it would wait behind it.
    //    Instead each company has a "send rate" (messages per second, default
    //    CLIENT_SEND_RATE) and a cursor: the time its queue is booked until.
    //    A batch is spread out from the cursor at that rate, and the cursor
    //    moves to the end. A company sending 10 messages right after a big
    //    batch from someone else gets "now" and goes straight to the front.
    //
    //    Example at 1,000/s: a 600,000 batch is spread over 10 minutes; a
    //    second batch from the SAME company starts after those 10 minutes.
    //    One UPDATE both reads and moves the cursor, so two batches from one
    //    company can never be booked into the same slot.
    let (start, rate): (chrono::DateTime<chrono::Utc>, f64) = sqlx::query_as(
        "UPDATE clients
         SET queue_cursor = GREATEST(queue_cursor, now())
                            + make_interval(secs => $2::float8 / COALESCE(send_rate_per_second, $3))
         WHERE id = $1
         RETURNING queue_cursor - make_interval(secs => $2::float8 / COALESCE(send_rate_per_second, $3)),
                   COALESCE(send_rate_per_second, $3)::float8",
    )
    .bind(client.client_id)
    .bind(message_count as f64)
    .bind(state.config.client_send_rate as i32)
    .fetch_one(&mut *tx)
    .await?;

    // e. Queue one message per recipient — in ONE query, even for 10,000 recipients.
    //    UNNEST turns the list into rows: ['+44..','+1..'] -> one row each.
    //    WITH ORDINALITY numbers them 1, 2, 3... so message n is due at
    //    start + (n-1)/rate seconds.
    sqlx::query(
        "INSERT INTO messages (batch_id, client_id, channel, recipient, credits, next_attempt_at)
         SELECT $1, $2, $3, r.recipient, $4, $6 + make_interval(secs => (r.n - 1) / $7)
         FROM UNNEST($5::text[]) WITH ORDINALITY AS r(recipient, n)",
    )
    .bind(batch_id)
    .bind(client.client_id)
    .bind(batch.channel.as_str())
    .bind(batch.credits_each)
    .bind(&batch.recipients)
    .bind(start)
    .bind(rate)
    .execute(&mut *tx)
    .await?;

    // f. Save everything for real.
    tx.commit().await?;

    tracing::info!(
        "client {} queued {message_count} {} message(s), batch {batch_id}",
        client.client_id,
        batch.channel.as_str()
    );

    Ok(json!({
        "batch_id": batch_id,
        "status": "queued",
        "messages": message_count,
        "credits_per_message": batch.credits_each,
        "credits_charged": total_credits,
        "balance_after": balance_after,
    }))
}

fn check_recipient_count(recipients: Vec<String>) -> Result<Vec<String>, AppError> {
    if recipients.is_empty() {
        return Err(AppError::BadRequest(
            "add at least one recipient in \"to\"".into(),
        ));
    }
    if recipients.len() > MAX_RECIPIENTS {
        return Err(AppError::BadRequest(format!(
            "too many recipients ({}); the maximum per request is {MAX_RECIPIENTS}",
            recipients.len()
        )));
    }
    Ok(recipients)
}

// ---------------------------------------------------------------------------
// GET /v1/batches/{id} — progress of a send
// ---------------------------------------------------------------------------

pub async fn batch_status(
    client: Member<perm::BatchesRead>,
    State(state): State<AppState>,
    Path(batch_id): Path<Uuid>,
) -> Result<Json<Value>, AppError> {
    // `AND client_id = $2` is essential: a client must never see another
    // client's batches, even if they guess the ID.
    let batch: Option<(String, i32, i64, chrono::DateTime<chrono::Utc>)> = sqlx::query_as(
        "SELECT channel, total_messages, credits_charged, created_at
         FROM batches WHERE id = $1 AND client_id = $2",
    )
    .bind(batch_id)
    .bind(client.client_id)
    .fetch_optional(&state.db)
    .await?;
    let (channel, total, charged, created_at) =
        batch.ok_or_else(|| AppError::NotFound("batch not found".into()))?;

    // Count messages in each status.
    let counts: Vec<(String, i64)> =
        sqlx::query_as("SELECT status, COUNT(*) FROM messages WHERE batch_id = $1 GROUP BY status")
            .bind(batch_id)
            .fetch_all(&state.db)
            .await?;
    let count_of = |status: &str| {
        counts
            .iter()
            .find(|(s, _)| s == status)
            .map(|(_, n)| *n)
            .unwrap_or(0)
    };

    // Show up to 100 failures with the reason, so the client can fix their list.
    let failures: Vec<(String, Option<String>)> = sqlx::query_as(
        "SELECT recipient, last_error FROM messages
         WHERE batch_id = $1 AND status = 'failed' ORDER BY id LIMIT 100",
    )
    .bind(batch_id)
    .fetch_all(&state.db)
    .await?;

    let sent = count_of("sent");
    let failed = count_of("failed");
    // "unknown": the worker died mid-send and LEASE_EXPIRY_POLICY=mark_unknown,
    // so we don't know whether the provider delivered it (and didn't resend).
    let unknown = count_of("unknown");
    let finished = sent + failed + unknown == total as i64;

    Ok(Json(json!({
        "batch_id": batch_id,
        "channel": channel,
        "created_at": created_at,
        "total": total,
        "credits_charged": charged,
        "queued": count_of("queued"),
        "sending": count_of("sending"),
        "sent": sent,
        "failed": failed,
        "unknown": unknown,
        "finished": finished,
        "failures": failures
            .into_iter()
            .map(|(recipient, error)| json!({ "recipient": recipient, "error": error }))
            .collect::<Vec<_>>(),
    })))
}
