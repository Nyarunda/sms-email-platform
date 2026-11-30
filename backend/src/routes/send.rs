//! One endpoint for every kind of send, plus scheduled sends.
//!
//!   POST   /v1/send                    send now, later, or on repeat
//!   GET    /v1/schedules               list scheduled sends
//!   GET    /v1/schedules/{id}          one, including what it sends
//!   POST   /v1/schedules/{id}/pause
//!   POST   /v1/schedules/{id}/resume
//!   DELETE /v1/schedules/{id}          cancel
//!
//! Example: every Monday 8 a.m. Nairobi time, remind a group about fees:
//!   { "channel": "sms", "group_ids": ["..."], "template_id": "...",
//!     "send_at": "2026-12-07T08:00:00+03:00", "repeat": "weekly" }
//!
//! A schedule is fully checked when it's created (recipients, template,
//! placeholders), but credits are only taken when each run sends.

use std::collections::HashMap;

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

use super::messages::send_permission;
use super::ListParams;
use crate::audit;
use crate::auth::{ClientActor, ClientPrincipal, ClientSession, Member};
use crate::error::AppError;
use crate::models::Channel;
use crate::permissions::perm;
use crate::sending::{self, SendSpec};
use crate::timestamp::Timestamp;
use crate::AppState;

/// A company can have this many active or paused schedules.
const MAX_SCHEDULES: i64 = 100;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SendRequest {
    channel: Channel,
    #[serde(default)]
    to: Vec<String>,
    #[serde(default)]
    group_ids: Vec<Uuid>,
    template_id: Option<Uuid>,
    message: Option<String>,
    subject: Option<String>,
    html: Option<String>,
    #[serde(default)]
    variables: HashMap<String, String>,
    /// When to send, e.g. "2026-12-07T08:00:00+03:00". Leave out to send now.
    send_at: Option<String>,
    /// "daily" or "weekly" to repeat at the same time; default "none".
    repeat: Option<String>,
    /// A label for the schedule, e.g. "Monday fee reminder".
    name: Option<String>,
    /// SMS: one of your active sender IDs. Leave out for your default.
    from: Option<String>,
}

pub async fn send(
    State(state): State<AppState>,
    ClientSession(client): ClientSession,
    headers: HeaderMap,
    Json(req): Json<SendRequest>,
) -> Result<(StatusCode, Json<Value>), AppError> {
    client.require(send_permission(req.channel))?;

    let repeat = req.repeat.as_deref().unwrap_or("none");
    if !matches!(repeat, "none" | "daily" | "weekly") {
        return Err(AppError::BadRequest(
            "repeat must be none, daily or weekly".into(),
        ));
    }
    let spec = SendSpec {
        channel: req.channel,
        to: req.to,
        group_ids: req.group_ids,
        template_id: req.template_id,
        message: req.message,
        subject: req.subject.map(|s| s.trim().to_string()),
        html: req.html,
        variables: req.variables,
        from: req.from,
    };
    // Checks everything and prices every message. Nothing is charged here.
    let mut batch = sending::resolve(&state, client.client_id, &spec).await?;

    if req.send_at.is_none() && repeat == "none" {
        batch.hold = super::approvals::hold_for(&state, &client, batch.messages.len()).await?;
        let key = super::idempotency_key(&headers)?;
        let response = sending::queue_batch(&state, client.client_id, key, batch).await?;
        return Ok((StatusCode::ACCEPTED, Json(response)));
    }

    // ---- Schedule it ----
    let now = Timestamp::now();
    let next_run = match req.send_at.as_deref() {
        None => now,
        Some(text) => Timestamp::parse_rfc3339(text).ok_or_else(|| {
            AppError::BadRequest(
                "send_at must be a date and time with a time zone, like 2026-12-07T08:00:00+03:00"
                    .into(),
            )
        })?,
    };
    if next_run.0 > now.0 + time::Duration::days(366) {
        return Err(AppError::BadRequest(
            "send_at can be at most a year ahead".into(),
        ));
    }
    if next_run.0 < now.0 - time::Duration::minutes(5) {
        return Err(AppError::BadRequest("send_at is in the past".into()));
    }
    let name = req.name.unwrap_or_default().trim().to_string();
    if name.chars().count() > 100 || name.chars().any(|c| c.is_control()) {
        return Err(AppError::BadRequest(
            "name must be up to 100 characters".into(),
        ));
    }

    let open: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM scheduled_sends WHERE client_id = $1 AND status IN ('active', 'paused')",
    )
    .bind(client.client_id)
    .fetch_one(&state.db)
    .await?;
    if open >= MAX_SCHEDULES {
        return Err(AppError::BadRequest(format!(
            "you already have {MAX_SCHEDULES} scheduled sends; cancel some first"
        )));
    }

    let (by_user, by_key) = match &client.actor {
        ClientActor::User { id, .. } => (Some(*id), None),
        ClientActor::ApiKey { id, .. } => (None, Some(*id)),
    };
    let spec_json = serde_json::to_value(&spec).map_err(|e| AppError::Internal(e.to_string()))?;
    let mut tx = state.db.begin().await?;
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO scheduled_sends
            (client_id, name, channel, spec, repeat, next_run_at, created_by_user, created_by_key)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8) RETURNING id",
    )
    .bind(client.client_id)
    .bind(&name)
    .bind(spec.channel.as_str())
    .bind(&spec_json)
    .bind(repeat)
    .bind(next_run)
    .bind(by_user)
    .bind(by_key)
    .fetch_one(&mut *tx)
    .await?;
    audit::record(
        &mut *tx,
        client.audit_actor(),
        Some(client.client_id),
        "schedule.created",
        json!({ "schedule_id": id, "repeat": repeat, "next_run_at": next_run }),
    )
    .await?;
    tx.commit().await?;

    let estimated: i64 = batch.messages.iter().map(|m| m.credits).sum();
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "schedule_id": id,
            "status": "active",
            "repeat": repeat,
            "next_run_at": next_run,
            "recipients_now": batch.messages.len(),
            "estimated_credits_per_run": estimated,
            "note": "Credits are taken when each run sends. Groups are re-read every run.",
        })),
    ))
}

// ---------------------------------------------------------------------------
// Managing schedules
// ---------------------------------------------------------------------------

#[derive(Serialize, sqlx::FromRow)]
pub struct ScheduleView {
    id: Uuid,
    name: String,
    channel: String,
    repeat: String,
    status: String,
    next_run_at: Timestamp,
    run_count: i32,
    last_run_at: Option<Timestamp>,
    last_batch_id: Option<Uuid>,
    last_error: Option<String>,
    created_at: Timestamp,
}

const SCHEDULE_COLUMNS: &str = "id, name, channel, repeat, status, next_run_at, run_count, \
     last_run_at, last_batch_id, last_error, created_at";

pub async fn list_schedules(
    client: Member<perm::BatchesRead>,
    State(state): State<AppState>,
    Query(params): Query<ListParams>,
) -> Result<Json<Vec<ScheduleView>>, AppError> {
    let rows = sqlx::query_as::<_, ScheduleView>(&format!(
        "SELECT {SCHEDULE_COLUMNS} FROM scheduled_sends WHERE client_id = $1
         ORDER BY (status IN ('active', 'paused')) DESC, next_run_at LIMIT $2"
    ))
    .bind(client.client_id)
    .bind(params.limit())
    .fetch_all(&state.db)
    .await?;
    Ok(Json(rows))
}

pub async fn get_schedule(
    client: Member<perm::BatchesRead>,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, AppError> {
    let row = sqlx::query_as::<_, ScheduleView>(&format!(
        "SELECT {SCHEDULE_COLUMNS} FROM scheduled_sends WHERE id = $1 AND client_id = $2"
    ))
    .bind(id)
    .bind(client.client_id)
    .fetch_optional(&state.db)
    .await?
    .ok_or_else(|| AppError::NotFound("schedule not found".into()))?;
    let spec: Value = sqlx::query_scalar("SELECT spec FROM scheduled_sends WHERE id = $1")
        .bind(id)
        .fetch_one(&state.db)
        .await?;
    let mut body = serde_json::to_value(row).map_err(|e| AppError::Internal(e.to_string()))?;
    body["spec"] = spec;
    Ok(Json(body))
}

/// Loads a schedule's channel and checks the caller may send on it.
async fn schedule_for_change(
    state: &AppState,
    client: &ClientPrincipal,
    id: Uuid,
) -> Result<(), AppError> {
    let channel: Option<String> =
        sqlx::query_scalar("SELECT channel FROM scheduled_sends WHERE id = $1 AND client_id = $2")
            .bind(id)
            .bind(client.client_id)
            .fetch_optional(&state.db)
            .await?;
    let channel = channel
        .as_deref()
        .and_then(Channel::parse)
        .ok_or_else(|| AppError::NotFound("schedule not found".into()))?;
    client.require(send_permission(channel))
}

async fn change_status(
    state: &AppState,
    client: &ClientPrincipal,
    id: Uuid,
    from: &[&str],
    to: &str,
) -> Result<Json<Value>, AppError> {
    schedule_for_change(state, client, id).await?;
    let from: Vec<String> = from.iter().map(|s| s.to_string()).collect();
    let changed = sqlx::query(
        "UPDATE scheduled_sends SET status = $3, last_error = NULL
         WHERE id = $1 AND client_id = $2 AND status = ANY($4)",
    )
    .bind(id)
    .bind(client.client_id)
    .bind(to)
    .bind(&from)
    .execute(&state.db)
    .await?;
    if changed.rows_affected() == 0 {
        return Err(AppError::Conflict(format!(
            "this schedule can't be changed to {to} from its current status"
        )));
    }
    audit::record(
        &state.db,
        client.audit_actor(),
        Some(client.client_id),
        &format!("schedule.{to}"),
        json!({ "schedule_id": id }),
    )
    .await?;
    Ok(Json(json!({ "schedule_id": id, "status": to })))
}

pub async fn pause_schedule(
    State(state): State<AppState>,
    ClientSession(client): ClientSession,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, AppError> {
    change_status(&state, &client, id, &["active"], "paused").await
}

pub async fn resume_schedule(
    State(state): State<AppState>,
    ClientSession(client): ClientSession,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, AppError> {
    change_status(&state, &client, id, &["paused"], "active").await
}

pub async fn cancel_schedule(
    State(state): State<AppState>,
    ClientSession(client): ClientSession,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, AppError> {
    change_status(&state, &client, id, &["active", "paused"], "cancelled").await
}
