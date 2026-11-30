//! Sending SMS and email, and working with what was sent.
//!
//! What happens when a client calls POST /v1/sms:
//!
//!   1. Check the input (valid numbers? message not empty?)          — sending.rs
//!   2. Work out the cost (segments x recipients)                     — sms_segments.rs
//!   3. In ONE database transaction:
//!      a. create a batch row
//!      b. take the credits (fails if not enough)                     — credits.rs
//!      c. add one 'queued' message row per recipient
//!   4. Reply "202 Accepted" with the batch ID — right away.
//!   5. Later, the background worker sends the messages               — worker.rs
//!
//! Also here: batch progress, cancelling a batch, retrying its failures,
//! searching messages and exporting them as CSV.

use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::audit;
use crate::auth::{ClientSession, Member};
use crate::credits;
use crate::error::AppError;
use crate::models::Channel;
use crate::permissions::{perm, ClientPermission};
use crate::sending::{self, check_content, normalize_recipients, NewBatch, NewMessage};
use crate::sms_segments::sms_segments;
use crate::timestamp::Timestamp;
use crate::AppState;

// ---------------------------------------------------------------------------
// POST /v1/sms
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(deny_unknown_fields)] // reject unexpected fields instead of silently ignoring them
pub struct SendSmsRequest {
    /// Phone numbers in international format, e.g. ["+447700900123", "+14155550123"]
    to: Vec<String>,
    message: String,
    /// One of your active sender IDs. Leave out to use your default.
    from: Option<String>,
}

pub async fn send_sms(
    client: Member<perm::SmsSend>,
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<SendSmsRequest>,
) -> Result<(StatusCode, Json<Value>), AppError> {
    check_content(Channel::Sms, None, &req.message, None)?;
    let recipients = normalize_recipients(Channel::Sms, req.to)?;
    if recipients.is_empty() {
        return Err(AppError::BadRequest(
            "add at least one recipient in \"to\"".into(),
        ));
    }
    // Cost per recipient = number of segments.
    let credits_each = sms_segments(&req.message);

    let mut batch = NewBatch {
        channel: Channel::Sms,
        // No `from`: the default from the login cache, saving a query per send.
        sender_id: match req.from.as_deref() {
            None => client.sender_id.clone(),
            Some(from) => sending::sender_for(&state, client.client_id, Some(from)).await?,
        },
        from_address: None,
        urgent: false,
        wa_template_id: None,
        wa_params: None,
        subject: None,
        body: req.message,
        body_html: None,
        messages: recipients
            .into_iter()
            .map(|r| NewMessage::plain(r, credits_each))
            .collect(),
        hold: None,
        premium: None,
    };
    batch.hold = super::approvals::hold_for(&state, &client, batch.messages.len()).await?;
    let key = super::idempotency_key(&headers)?;
    let response = sending::queue_batch(&state, client.client_id, key, batch).await?;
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
    /// Optional: send from your own address, on a verified domain
    /// (see /v1/email-domains). Default: the platform's address.
    from: Option<String>,
}

pub async fn send_email(
    client: Member<perm::EmailSend>,
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<SendEmailRequest>,
) -> Result<(StatusCode, Json<Value>), AppError> {
    let subject = req.subject.trim().to_string();
    check_content(
        Channel::Email,
        Some(&subject),
        &req.body,
        req.html.as_deref(),
    )?;
    let recipients = normalize_recipients(Channel::Email, req.to)?;
    if recipients.is_empty() {
        return Err(AppError::BadRequest(
            "add at least one recipient in \"to\"".into(),
        ));
    }

    // Optional: an address on one of the company's verified domains.
    let from_address =
        sending::email_from_for(&state, client.client_id, req.from.as_deref()).await?;
    let mut batch = NewBatch {
        channel: Channel::Email,
        sender_id: None,
        from_address,
        urgent: false,
        wa_template_id: None,
        wa_params: None,
        subject: Some(subject),
        body: req.body,
        body_html: req.html,
        messages: recipients
            .into_iter()
            .map(|r| NewMessage::plain(r, 1)) // 1 credit per email
            .collect(),
        hold: None,
        premium: None,
    };
    batch.hold = super::approvals::hold_for(&state, &client, batch.messages.len()).await?;
    let key = super::idempotency_key(&headers)?;
    let response = sending::queue_batch(&state, client.client_id, key, batch).await?;
    Ok((StatusCode::ACCEPTED, Json(response)))
}

// ---------------------------------------------------------------------------
// GET /v1/batches/{id} — progress of a send
// ---------------------------------------------------------------------------

/// channel, total, credits, created, approval status, review note, from, subject, body
type BatchRow = (
    String,
    i32,
    i64,
    Timestamp,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    String,
);

pub async fn batch_status(
    client: Member<perm::BatchesRead>,
    State(state): State<AppState>,
    Path(batch_id): Path<Uuid>,
) -> Result<Json<Value>, AppError> {
    // `AND client_id = $2` is essential: a client must never see another
    // client's batches, even if they guess the ID.
    let batch: Option<BatchRow> = sqlx::query_as(
        "SELECT channel, total_messages, credits_charged, created_at, approval_status, review_note,
                COALESCE(from_address, sender_id), subject, body
         FROM batches WHERE id = $1 AND client_id = $2",
    )
    .bind(batch_id)
    .bind(client.client_id)
    .fetch_optional(&state.db)
    .await?;
    let (channel, total, charged, created_at, approval_status, review_note, from, subject, body) =
        batch.ok_or_else(|| AppError::NotFound("batch not found".into()))?;

    // Count messages by status, and by what the network finally reported.
    let counts: Vec<(String, Option<String>, i64)> = sqlx::query_as(
        "SELECT status, delivery_status, COUNT(*) FROM messages WHERE batch_id = $1
         GROUP BY status, delivery_status",
    )
    .bind(batch_id)
    .fetch_all(&state.db)
    .await?;
    let status_count = |status: &str| -> i64 {
        counts
            .iter()
            .filter(|(s, _, _)| s == status)
            .map(|(_, _, n)| *n)
            .sum()
    };
    let delivery_count = |delivery: &str| -> i64 {
        counts
            .iter()
            .filter(|(_, d, _)| d.as_deref() == Some(delivery))
            .map(|(_, _, n)| *n)
            .sum()
    };

    // Show up to 100 failures with the reason, so the client can fix their list.
    let failures: Vec<(String, Option<String>)> = sqlx::query_as(
        "SELECT recipient, last_error FROM messages
         WHERE batch_id = $1 AND status = 'failed' ORDER BY id LIMIT 100",
    )
    .bind(batch_id)
    .fetch_all(&state.db)
    .await?;

    // Personalised: at least one person got their own text.
    let personalised: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM messages WHERE batch_id = $1 AND body_override IS NOT NULL)",
    )
    .bind(batch_id)
    .fetch_one(&state.db)
    .await?;

    let sent = status_count("sent");
    let failed = status_count("failed");
    // "unknown": the worker died mid-send and LEASE_EXPIRY_POLICY=mark_unknown,
    // so we don't know whether the provider delivered it (and didn't resend).
    let unknown = status_count("unknown");
    let cancelled = status_count("cancelled");
    let finished = sent + failed + unknown + cancelled == total as i64;

    Ok(Json(json!({
        "batch_id": batch_id,
        "channel": channel,
        "created_at": created_at,
        // What was sent, so the portal can show it. `from` is the sender ID
        // or email address chosen (null: the platform default). For
        // personalised sends, `body` is the shared text with blank fields.
        "from": from,
        "subject": subject,
        "body": body,
        // True when people got different texts: see each one in GET /v1/messages?batch_id=.
        "personalised": personalised,
        "total": total,
        "credits_charged": charged,
        // not_required | pending | approved | rejected | cancelled
        "approval_status": approval_status,
        "review_note": review_note,
        "queued": status_count("queued"),
        "sending": status_count("sending"),
        "sent": sent,
        "failed": failed,
        "unknown": unknown,
        "cancelled": cancelled,
        "finished": finished,
        // From delivery reports (only for providers that send them).
        "delivered": delivery_count("delivered"),
        "undelivered": delivery_count("undelivered") + delivery_count("bounced"),
        "complained": delivery_count("complained"),
        "failures": failures
            .into_iter()
            .map(|(recipient, error)| json!({ "recipient": recipient, "error": error }))
            .collect::<Vec<_>>(),
    })))
}

/// Loads a batch's channel and checks the caller may SEND on it (cancel and
/// retry change what's sent, so reading isn't enough).
async fn batch_for_change(
    state: &AppState,
    principal: &crate::auth::ClientPrincipal,
    batch_id: Uuid,
) -> Result<Channel, AppError> {
    let channel: Option<String> =
        sqlx::query_scalar("SELECT channel FROM batches WHERE id = $1 AND client_id = $2")
            .bind(batch_id)
            .bind(principal.client_id)
            .fetch_optional(&state.db)
            .await?;
    let channel = channel
        .as_deref()
        .and_then(Channel::parse)
        .ok_or_else(|| AppError::NotFound("batch not found".into()))?;
    principal.require(send_permission(channel))?;
    Ok(channel)
}

pub fn send_permission(channel: Channel) -> ClientPermission {
    match channel {
        Channel::Sms => ClientPermission::SmsSend,
        Channel::Email => ClientPermission::EmailSend,
        Channel::Whatsapp => ClientPermission::WhatsappSend,
    }
}

// ---------------------------------------------------------------------------
// POST /v1/batches/{id}/cancel — stop messages that haven't gone out yet
// ---------------------------------------------------------------------------

pub async fn cancel_batch(
    State(state): State<AppState>,
    ClientSession(client): ClientSession,
    Path(batch_id): Path<Uuid>,
) -> Result<Json<Value>, AppError> {
    let channel = batch_for_change(&state, &client, batch_id).await?;

    // Only 'queued' messages: ones a worker is sending right now ('sending')
    // may already be with the provider, so they can't be called back.
    let mut tx = state.db.begin().await?;
    let cancelled: Vec<i64> = sqlx::query_scalar(
        "UPDATE messages SET status = 'cancelled', last_error = 'cancelled by the customer'
         WHERE batch_id = $1 AND client_id = $2 AND status = 'queued'
         RETURNING credits",
    )
    .bind(batch_id)
    .bind(client.client_id)
    .fetch_all(&mut *tx)
    .await?;
    let refund: i64 = cancelled.iter().sum();
    // A send waiting for approval is withdrawn.
    sqlx::query(
        "UPDATE batches SET approval_status = 'cancelled' WHERE id = $1 AND approval_status = 'pending'",
    )
    .bind(batch_id)
    .execute(&mut *tx)
    .await?;
    let balance = if refund > 0 {
        Some(
            credits::refund(
                &mut tx,
                client.client_id,
                channel,
                refund,
                &batch_id.to_string(),
            )
            .await?,
        )
    } else {
        None
    };
    audit::record(
        &mut *tx,
        client.audit_actor(),
        Some(client.client_id),
        "batch.cancelled",
        json!({ "batch_id": batch_id, "messages": cancelled.len(), "credits_refunded": refund }),
    )
    .await?;
    tx.commit().await?;

    Ok(Json(json!({
        "batch_id": batch_id,
        "cancelled": cancelled.len(),
        "credits_refunded": refund,
        "balance_after": balance,
    })))
}

// ---------------------------------------------------------------------------
// POST /v1/batches/{id}/retry-failed — send the failed ones again
// ---------------------------------------------------------------------------

pub async fn retry_failed(
    State(state): State<AppState>,
    ClientSession(client): ClientSession,
    Path(batch_id): Path<Uuid>,
) -> Result<Json<Value>, AppError> {
    let channel = batch_for_change(&state, &client, batch_id).await?;

    let mut tx = state.db.begin().await?;
    // Lock the failed messages so two retry clicks can't both charge.
    let failed: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT id, credits FROM messages
         WHERE batch_id = $1 AND client_id = $2 AND status = 'failed'
         FOR UPDATE",
    )
    .bind(batch_id)
    .bind(client.client_id)
    .fetch_all(&mut *tx)
    .await?;
    if failed.is_empty() {
        return Err(AppError::Conflict(
            "this batch has no failed messages to retry".into(),
        ));
    }
    let ids: Vec<i64> = failed.iter().map(|(id, _)| *id).collect();
    let cost: i64 = failed.iter().map(|(_, c)| *c).sum();

    // Failed messages were refunded, so retrying charges them again.
    let balance_after = credits::debit(
        &mut tx,
        client.client_id,
        channel,
        cost,
        &format!("retry:{batch_id}"),
    )
    .await?;
    sqlx::query(
        "UPDATE messages
         SET status = 'queued', attempts = 0, next_attempt_at = now(), last_error = NULL,
             lease_token = NULL
         WHERE id = ANY($1)",
    )
    .bind(&ids)
    .execute(&mut *tx)
    .await?;
    sqlx::query("UPDATE batches SET credits_charged = credits_charged + $2 WHERE id = $1")
        .bind(batch_id)
        .bind(cost)
        .execute(&mut *tx)
        .await?;
    audit::record(
        &mut *tx,
        client.audit_actor(),
        Some(client.client_id),
        "batch.retried",
        json!({ "batch_id": batch_id, "messages": ids.len(), "credits_charged": cost }),
    )
    .await?;
    tx.commit().await?;

    Ok(Json(json!({
        "batch_id": batch_id,
        "requeued": ids.len(),
        "credits_charged": cost,
        "balance_after": balance_after,
    })))
}

// ---------------------------------------------------------------------------
// GET /v1/messages — search what was sent
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MessageSearch {
    batch_id: Option<Uuid>,
    status: Option<String>,
    channel: Option<Channel>,
    /// Exact phone number or email address.
    recipient: Option<String>,
    /// Only messages created in the last N days (default 30, max 366).
    days: Option<i32>,
    limit: Option<i64>,
    /// For the next page: pass the smallest `id` you received.
    before_id: Option<i64>,
}

#[derive(Serialize, sqlx::FromRow)]
pub struct MessageView {
    id: i64,
    batch_id: Uuid,
    channel: String,
    recipient: String,
    status: String,
    delivery_status: Option<String>,
    credits: i64,
    attempts: i32,
    last_error: Option<String>,
    delivery_detail: Option<String>,
    created_at: Timestamp,
    sent_at: Option<Timestamp>,
    delivered_at: Option<Timestamp>,
    /// The text this person got (personalised sends differ per person).
    /// Only in the list, not the CSV export; omitted when absent.
    #[sqlx(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<String>,
}

/// The list also returns each message's text: its own if personalised, else
/// the batch's (looked up by primary key, at most 200 rows a page).
const MESSAGE_TEXT: &str =
    "COALESCE(body_override, (SELECT b.body FROM batches b WHERE b.id = messages.batch_id)) AS text";

const MESSAGE_COLUMNS: &str =
    "id, batch_id, channel, recipient, status, delivery_status, credits, attempts, \
     last_error, delivery_detail, created_at, sent_at, delivered_at";

/// Every filter is a bound value: `$n IS NULL OR column = $n` skips a filter
/// that wasn't given, so one fixed SQL text serves every combination.
const MESSAGE_FILTER: &str = "client_id = $1
       AND created_at >= now() - make_interval(days => $2)
       AND ($3::uuid IS NULL OR batch_id = $3)
       AND ($4::text IS NULL OR status = $4)
       AND ($5::text IS NULL OR channel = $5)
       AND ($6::text IS NULL OR recipient = $6)";

const STATUSES: [&str; 6] = [
    "queued",
    "sending",
    "sent",
    "failed",
    "unknown",
    "cancelled",
];

impl MessageSearch {
    fn days(&self) -> Result<i32, AppError> {
        let days = self.days.unwrap_or(30);
        if !(1..=366).contains(&days) {
            return Err(AppError::BadRequest("days must be 1-366".into()));
        }
        Ok(days)
    }

    fn status(&self) -> Result<Option<&str>, AppError> {
        match self.status.as_deref() {
            None => Ok(None),
            Some(s) if STATUSES.contains(&s) => Ok(Some(s)),
            Some(_) => Err(AppError::BadRequest(format!(
                "status must be one of: {}",
                STATUSES.join(", ")
            ))),
        }
    }

    fn recipient(&self) -> Option<String> {
        let raw = self.recipient.as_deref()?.trim();
        // Accept the forms people type; compare in our stored form.
        Some(
            crate::validation::normalize_phone(raw)
                .or_else(|| crate::validation::normalize_email(raw))
                .unwrap_or_else(|| raw.to_string()),
        )
    }
}

pub async fn list_messages(
    client: Member<perm::BatchesRead>,
    State(state): State<AppState>,
    Query(q): Query<MessageSearch>,
) -> Result<Json<Value>, AppError> {
    let limit = q.limit.unwrap_or(50).clamp(1, 200);
    let rows = sqlx::query_as::<_, MessageView>(&format!(
        "SELECT {MESSAGE_COLUMNS}, {MESSAGE_TEXT} FROM messages
         WHERE {MESSAGE_FILTER} AND ($7::bigint IS NULL OR id < $7)
         ORDER BY id DESC LIMIT $8"
    ))
    .bind(client.client_id)
    .bind(q.days()?)
    .bind(q.batch_id)
    .bind(q.status()?)
    .bind(q.channel.map(Channel::as_str))
    .bind(q.recipient())
    .bind(q.before_id)
    .bind(limit)
    .fetch_all(&state.db)
    .await?;
    let next = (rows.len() as i64 == limit)
        .then(|| rows.last().map(|m| m.id))
        .flatten();
    Ok(Json(json!({ "messages": rows, "next_before_id": next })))
}

// ---------------------------------------------------------------------------
// GET /v1/messages/export — the same search as a CSV file for Excel
// ---------------------------------------------------------------------------

/// Bigger exports: narrow the date range or export per batch.
const MAX_EXPORT_ROWS: i64 = 100_000;

pub async fn export_messages(
    client: Member<perm::BatchesRead>,
    State(state): State<AppState>,
    Query(q): Query<MessageSearch>,
) -> Result<Response, AppError> {
    let rows = sqlx::query_as::<_, MessageView>(&format!(
        "SELECT {MESSAGE_COLUMNS} FROM messages WHERE {MESSAGE_FILTER}
         ORDER BY id LIMIT {}",
        MAX_EXPORT_ROWS + 1
    ))
    .bind(client.client_id)
    .bind(q.days()?)
    .bind(q.batch_id)
    .bind(q.status()?)
    .bind(q.channel.map(Channel::as_str))
    .bind(q.recipient())
    .fetch_all(&state.db)
    .await?;
    if rows.len() as i64 > MAX_EXPORT_ROWS {
        return Err(AppError::BadRequest(format!(
            "more than {MAX_EXPORT_ROWS} messages match; narrow the date range or export one batch at a time"
        )));
    }

    let mut csv = String::from(
        "id,batch_id,channel,recipient,status,delivery_status,credits,attempts,error,created_at,sent_at,delivered_at\n",
    );
    let ts = |t: &Option<Timestamp>| t.map(|t| t.to_rfc3339()).unwrap_or_default();
    for m in &rows {
        let error = m
            .last_error
            .clone()
            .or_else(|| m.delivery_detail.clone())
            .unwrap_or_default();
        let fields = [
            m.id.to_string(),
            m.batch_id.to_string(),
            m.channel.clone(),
            m.recipient.clone(),
            m.status.clone(),
            m.delivery_status.clone().unwrap_or_default(),
            m.credits.to_string(),
            m.attempts.to_string(),
            error,
            m.created_at.to_rfc3339(),
            ts(&m.sent_at),
            ts(&m.delivered_at),
        ];
        let line: Vec<String> = fields.iter().map(|f| csv_field(f)).collect();
        csv.push_str(&line.join(","));
        csv.push('\n');
    }

    Ok((
        [
            (header::CONTENT_TYPE, "text/csv; charset=utf-8"),
            (
                header::CONTENT_DISPOSITION,
                "attachment; filename=\"messages.csv\"",
            ),
        ],
        csv,
    )
        .into_response())
}

/// One CSV cell, safe for Excel.
///
/// SECURITY ("CSV injection"): a cell starting with = + - @ is run as a
/// FORMULA by Excel. A phone number field can't, but an error text from a
/// provider could. Such cells get a leading apostrophe so they show as text.
pub fn csv_field(value: &str) -> String {
    let mut v = value.to_string();
    if v.starts_with(['=', '+', '-', '@', '\t', '\r']) && !looks_like_phone(&v) {
        v.insert(0, '\'');
    }
    if v.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", v.replace('"', "\"\""))
    } else {
        v
    }
}

/// "+254712345678" starts with + but is a phone number, not a formula.
fn looks_like_phone(v: &str) -> bool {
    v.len() > 1 && v.starts_with('+') && v[1..].chars().all(|c| c.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::csv_field;

    #[test]
    fn csv_cells_are_escaped_and_formula_safe() {
        assert_eq!(csv_field("plain"), "plain");
        assert_eq!(csv_field("a,b"), "\"a,b\"");
        assert_eq!(csv_field("say \"hi\""), "\"say \"\"hi\"\"\"");
        assert_eq!(csv_field("+254712345678"), "+254712345678");
        assert_eq!(
            csv_field("=HYPERLINK(\"http://evil\")"),
            "\"'=HYPERLINK(\"\"http://evil\"\")\""
        );
        assert_eq!(csv_field("@SUM(A1)"), "'@SUM(A1)");
        assert_eq!(csv_field("-1+2"), "'-1+2");
    }
}
