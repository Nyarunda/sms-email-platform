//! Campaign approval: a second person checks big sends before they go out.
//!
//! A company turns it on with a threshold:
//!   PUT /v1/account/approval-rule {"threshold": 1000}     (null = off)
//! From then on, a send to at least that many recipients from anyone who
//! can't approve (senders, developers, API keys) is charged and queued but
//! HELD: its messages are never due until someone with `campaigns:approve`
//! (owners and admins) approves it. Approvers' own sends go straight out.
//!
//!   GET  /v1/approvals                    sends waiting for approval
//!   POST /v1/batches/{id}/approve         release it (not your own send)
//!   POST /v1/batches/{id}/reject          {"reason": "..."} cancel and refund
//!
//! Held sends nobody decides on within 7 days are rejected automatically.
//! The submitter can still cancel a held send (POST /v1/batches/{id}/cancel).

use axum::extract::{Path, State};
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::audit::{self, Actor};
use crate::auth::{ClientActor, ClientPrincipal, Member};
use crate::credits;
use crate::error::AppError;
use crate::models::Channel;
use crate::permissions::{perm, ClientPermission, ClientRole};
use crate::sending::Hold;
use crate::timestamp::Timestamp;
use crate::AppState;

const EXPIRE_AFTER_DAYS: i32 = 7;

/// Should this send wait for approval? `recipients` before any are skipped.
pub async fn hold_for(
    state: &AppState,
    caller: &ClientPrincipal,
    recipients: usize,
) -> Result<Option<Hold>, AppError> {
    if caller.has(ClientPermission::CampaignsApprove) {
        return Ok(None);
    }
    if !over_threshold(state, caller.client_id, recipients).await? {
        return Ok(None);
    }
    Ok(Some(match &caller.actor {
        ClientActor::User { id, .. } => Hold {
            user_id: Some(*id),
            key_id: None,
        },
        ClientActor::ApiKey { id, .. } => Hold {
            user_id: None,
            key_id: Some(*id),
        },
    }))
}

/// The same rule for a scheduled send, judged by who scheduled it.
pub async fn hold_for_schedule(
    state: &AppState,
    client_id: Uuid,
    user_id: Option<Uuid>,
    key_id: Option<Uuid>,
    recipients: usize,
) -> Result<Option<Hold>, AppError> {
    if let Some(user_id) = user_id {
        let role: Option<String> = sqlx::query_scalar(
            "SELECT role FROM client_users WHERE id = $1 AND client_id = $2 AND is_active",
        )
        .bind(user_id)
        .bind(client_id)
        .fetch_optional(&state.db)
        .await?;
        let can_approve = role
            .as_deref()
            .and_then(ClientRole::parse)
            .is_some_and(|r| r.allows(ClientPermission::CampaignsApprove));
        if can_approve {
            return Ok(None);
        }
    }
    if !over_threshold(state, client_id, recipients).await? {
        return Ok(None);
    }
    Ok(Some(Hold { user_id, key_id }))
}

async fn over_threshold(
    state: &AppState,
    client_id: Uuid,
    recipients: usize,
) -> Result<bool, AppError> {
    let threshold: Option<i32> =
        sqlx::query_scalar("SELECT approval_threshold FROM clients WHERE id = $1")
            .bind(client_id)
            .fetch_one(&state.db)
            .await?;
    Ok(threshold.is_some_and(|t| recipients >= t.max(1) as usize))
}

// ---------------------------------------------------------------------------
// The rule
// ---------------------------------------------------------------------------

pub async fn get_rule(
    client: Member<perm::AccountRead>,
    State(state): State<AppState>,
) -> Result<Json<Value>, AppError> {
    let threshold: Option<i32> =
        sqlx::query_scalar("SELECT approval_threshold FROM clients WHERE id = $1")
            .bind(client.client_id)
            .fetch_one(&state.db)
            .await?;
    Ok(Json(json!({ "threshold": threshold })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    /// Sends to at least this many recipients need approval; null = off.
    threshold: Option<i32>,
}

pub async fn set_rule(
    client: Member<perm::CampaignsApprove>,
    State(state): State<AppState>,
    Json(req): Json<Rule>,
) -> Result<Json<Value>, AppError> {
    if req
        .threshold
        .is_some_and(|t| !(1..=10_000_000).contains(&t))
    {
        return Err(AppError::BadRequest(
            "threshold must be 1-10000000, or null for off".into(),
        ));
    }
    sqlx::query("UPDATE clients SET approval_threshold = $2 WHERE id = $1")
        .bind(client.client_id)
        .bind(req.threshold)
        .execute(&state.db)
        .await?;
    audit::record(
        &state.db,
        client.audit_actor(),
        Some(client.client_id),
        "approval_rule.set",
        json!({ "threshold": req.threshold }),
    )
    .await?;
    Ok(Json(json!({ "threshold": req.threshold })))
}

// ---------------------------------------------------------------------------
// Waiting sends
// ---------------------------------------------------------------------------

#[derive(Serialize, sqlx::FromRow)]
pub struct PendingView {
    batch_id: Uuid,
    channel: String,
    sender_id: Option<String>,
    from_address: Option<String>,
    subject: Option<String>,
    body: String,
    total_messages: i32,
    credits_charged: i64,
    submitted_by_user: Option<Uuid>,
    submitted_by_email: Option<String>,
    submitted_by_key: Option<Uuid>,
    created_at: Timestamp,
}

pub async fn list_pending(
    client: Member<perm::BatchesRead>,
    State(state): State<AppState>,
) -> Result<Json<Vec<PendingView>>, AppError> {
    let rows = sqlx::query_as::<_, PendingView>(
        "SELECT b.id AS batch_id, b.channel, b.sender_id, b.from_address, b.subject,
                left(b.body, 1000) AS body, b.total_messages, b.credits_charged,
                b.submitted_by_user, u.email AS submitted_by_email, b.submitted_by_key, b.created_at
         FROM batches b LEFT JOIN client_users u ON u.id = b.submitted_by_user
         WHERE b.client_id = $1 AND b.approval_status = 'pending'
         ORDER BY b.created_at",
    )
    .bind(client.client_id)
    .fetch_all(&state.db)
    .await?;
    Ok(Json(rows))
}

/// Locks a pending batch. Returns (channel, submitting user).
async fn lock_pending(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    client_id: Uuid,
    batch_id: Uuid,
) -> Result<(Channel, Option<Uuid>), AppError> {
    let row: Option<(String, String, Option<Uuid>)> = sqlx::query_as(
        "SELECT channel, approval_status, submitted_by_user FROM batches
         WHERE id = $1 AND client_id = $2 FOR UPDATE",
    )
    .bind(batch_id)
    .bind(client_id)
    .fetch_optional(&mut **tx)
    .await?;
    let (channel, status, submitter) =
        row.ok_or_else(|| AppError::NotFound("batch not found".into()))?;
    if status != "pending" {
        return Err(AppError::Conflict(format!(
            "this batch isn't waiting for approval (it is {status})"
        )));
    }
    let channel = Channel::parse(&channel)
        .ok_or_else(|| AppError::Internal(format!("bad channel {channel}")))?;
    Ok((channel, submitter))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Decision {
    reason: Option<String>,
}

pub async fn approve(
    client: Member<perm::CampaignsApprove>,
    State(state): State<AppState>,
    Path(batch_id): Path<Uuid>,
) -> Result<Json<Value>, AppError> {
    let approver = client.user().map(|(id, _)| id);
    let mut tx = state.db.begin().await?;
    let (_, submitter) = lock_pending(&mut tx, client.client_id, batch_id).await?;
    if submitter.is_some() && submitter == approver {
        return Err(AppError::Forbidden(
            "someone else must approve your own send".into(),
        ));
    }
    // Book the messages into the company's fair queue now (see
    // sending::queue_batch for how the cursor works).
    let waiting: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM messages WHERE batch_id = $1 AND status = 'queued'",
    )
    .bind(batch_id)
    .fetch_one(&mut *tx)
    .await?;
    let (start, rate): (Timestamp, f64) = sqlx::query_as(
        "UPDATE clients
         SET queue_cursor = GREATEST(queue_cursor, now())
                            + make_interval(secs => $2::float8 / COALESCE(send_rate_per_second, $3))
         WHERE id = $1
         RETURNING queue_cursor - make_interval(secs => $2::float8 / COALESCE(send_rate_per_second, $3)),
                   COALESCE(send_rate_per_second, $3)::float8",
    )
    .bind(client.client_id)
    .bind(waiting as f64)
    .bind(state.config.client_send_rate as i32)
    .fetch_one(&mut *tx)
    .await?;
    sqlx::query(
        "UPDATE messages m SET next_attempt_at = $2::timestamptz + make_interval(secs => (r.n - 1) / $3::float8)
         FROM (SELECT id, row_number() OVER (ORDER BY id) AS n
               FROM messages WHERE batch_id = $1 AND status = 'queued') r
         WHERE m.id = r.id",
    )
    .bind(batch_id)
    .bind(start)
    .bind(rate)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "UPDATE batches SET approval_status = 'approved', reviewed_by_user = $2, reviewed_at = now()
         WHERE id = $1",
    )
    .bind(batch_id)
    .bind(approver)
    .execute(&mut *tx)
    .await?;
    audit::record(
        &mut *tx,
        client.audit_actor(),
        Some(client.client_id),
        "batch.approved",
        json!({ "batch_id": batch_id, "messages": waiting }),
    )
    .await?;
    tx.commit().await?;
    Ok(Json(
        json!({ "batch_id": batch_id, "approval_status": "approved", "messages": waiting }),
    ))
}

pub async fn reject(
    client: Member<perm::CampaignsApprove>,
    State(state): State<AppState>,
    Path(batch_id): Path<Uuid>,
    Json(req): Json<Decision>,
) -> Result<Json<Value>, AppError> {
    let reason = req
        .reason
        .map(|r| r.trim().chars().take(500).collect::<String>())
        .filter(|r| !r.is_empty())
        .ok_or_else(|| AppError::BadRequest("say why in \"reason\" (the sender sees it)".into()))?;
    let mut tx = state.db.begin().await?;
    let (channel, _) = lock_pending(&mut tx, client.client_id, batch_id).await?;
    let refunded = refuse(
        &mut tx,
        client.client_id,
        batch_id,
        channel,
        client.user().map(|(id, _)| id),
        &reason,
    )
    .await?;
    audit::record(
        &mut *tx,
        client.audit_actor(),
        Some(client.client_id),
        "batch.rejected",
        json!({ "batch_id": batch_id, "reason": reason, "credits_refunded": refunded }),
    )
    .await?;
    tx.commit().await?;
    Ok(Json(json!({
        "batch_id": batch_id,
        "approval_status": "rejected",
        "credits_refunded": refunded,
    })))
}

/// Cancels a held batch's messages, refunds them and records the decision.
async fn refuse(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    client_id: Uuid,
    batch_id: Uuid,
    channel: Channel,
    reviewer: Option<Uuid>,
    reason: &str,
) -> Result<i64, AppError> {
    let credits_back: Vec<i64> = sqlx::query_scalar(
        "UPDATE messages SET status = 'cancelled', last_error = $2
         WHERE batch_id = $1 AND status = 'queued'
         RETURNING credits",
    )
    .bind(batch_id)
    .bind(format!("not approved: {reason}"))
    .fetch_all(&mut **tx)
    .await?;
    let refund: i64 = credits_back.iter().sum();
    if refund > 0 {
        credits::refund(tx, client_id, channel, refund, &batch_id.to_string()).await?;
    }
    sqlx::query(
        "UPDATE batches SET approval_status = 'rejected', reviewed_by_user = $2,
                            reviewed_at = now(), review_note = $3
         WHERE id = $1",
    )
    .bind(batch_id)
    .bind(reviewer)
    .bind(reason)
    .execute(&mut **tx)
    .await?;
    Ok(refund)
}

/// Rejects held sends nobody decided on in time. Run by the background loop.
pub async fn expire_pending(state: &AppState) -> Result<usize, AppError> {
    let stale: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT id, client_id FROM batches
         WHERE approval_status = 'pending' AND created_at < now() - make_interval(days => $1)
         LIMIT 100",
    )
    .bind(EXPIRE_AFTER_DAYS)
    .fetch_all(&state.db)
    .await?;
    let mut expired = 0;
    for (batch_id, client_id) in stale {
        let mut tx = state.db.begin().await?;
        let Ok((channel, _)) = lock_pending(&mut tx, client_id, batch_id).await else {
            continue; // decided meanwhile
        };
        let reason = format!("nobody approved it within {EXPIRE_AFTER_DAYS} days");
        let refunded = refuse(&mut tx, client_id, batch_id, channel, None, &reason).await?;
        audit::record(
            &mut *tx,
            Actor::System,
            Some(client_id),
            "batch.approval_expired",
            json!({ "batch_id": batch_id, "credits_refunded": refunded }),
        )
        .await?;
        tx.commit().await?;
        expired += 1;
    }
    Ok(expired)
}
