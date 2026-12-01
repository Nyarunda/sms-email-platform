//! Staff endpoints for managing COMPANIES (clients): create, view, suspend,
//! record top-ups, and manage company users on their behalf (support).
//!
//! Every handler states its permission in its signature, e.g.
//! `Staff<staff_perm::RecordTopUps>`. Handlers that take a client id also call
//! `ensure_client_access`, which limits account managers to their own companies.

use crate::timestamp::Timestamp;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

use super::users::{insert_client_user, list_users_of, UserView};
use crate::audit;
use crate::auth::Staff;
use crate::credits;
use crate::error::{is_unique_violation, AppError};
use crate::models::Channel;
use crate::passwords::{generate_temporary_password, hash_password};
use crate::permissions::{staff_perm, ClientRole};
use crate::validation::{normalize_email, normalize_phone};
use crate::AppState;

// ---------------------------------------------------------------------------
// POST /admin/clients — create a company AND its first (owner) user
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateClientRequest {
    name: String,
    contact_email: String,
    sender_id: Option<String>,
    owner_name: String,
    owner_email: String,
}

pub async fn create_client(
    State(state): State<AppState>,
    staff: Staff<staff_perm::CreateClients>,
    Json(input): Json<CreateClientRequest>,
) -> Result<(StatusCode, Json<Value>), AppError> {
    let name = input.name.trim().to_string();
    if name.is_empty() || name.chars().count() > 200 {
        return Err(AppError::BadRequest("name must be 1-200 characters".into()));
    }
    let contact_email = normalize_email(&input.contact_email)
        .ok_or_else(|| AppError::BadRequest("contact_email is not a valid email address".into()))?;
    let owner_email = normalize_email(&input.owner_email)
        .ok_or_else(|| AppError::BadRequest("owner_email is not a valid email address".into()))?;
    let owner_name = input.owner_name.trim().to_string();
    if owner_name.is_empty() || owner_name.chars().count() > 100 {
        return Err(AppError::BadRequest(
            "owner_name must be 1-100 characters".into(),
        ));
    }
    let sender_id = input
        .sender_id
        .as_deref()
        .map(validate_sender_id)
        .transpose()?;

    // Hash BEFORE opening the transaction: hashing is slow and we don't want
    // to hold database locks while it runs.
    let temporary_password = generate_temporary_password();
    let password_hash = hash_password(temporary_password.clone()).await?;

    let mut tx = state.db.begin().await?;

    // New companies start with 0 credits; alert levels start at 'critical' so
    // they don't get a "balance low!" email the moment they're created.
    let client_id: Uuid = sqlx::query_scalar(
        "INSERT INTO clients (name, contact_email, sender_id, sms_alert_level, email_alert_level)
         VALUES ($1, $2, $3, 'critical', 'critical') RETURNING id",
    )
    .bind(&name)
    .bind(&contact_email)
    .bind(&sender_id)
    .fetch_one(&mut *tx)
    .await?;

    let owner_id: Uuid = sqlx::query_scalar(
        "INSERT INTO client_users (client_id, email, name, password_hash, role, must_change_password, email_verified_at)
         VALUES ($1, $2, $3, $4, 'owner', TRUE, now()) RETURNING id",
    )
    .bind(client_id)
    .bind(&owner_email)
    .bind(&owner_name)
    .bind(password_hash)
    .fetch_one(&mut *tx)
    .await
    .map_err(|err| {
        if is_unique_violation(&err) {
            AppError::Conflict("a user with owner_email already exists".into())
        } else {
            err.into()
        }
    })?;

    audit::record(
        &mut *tx,
        staff.audit_actor(),
        Some(client_id),
        "client.create",
        json!({ "name": name, "owner_email": owner_email }),
    )
    .await?;
    tx.commit().await?;

    Ok((
        StatusCode::CREATED,
        Json(json!({
            "id": client_id,
            "name": name,
            "owner": { "id": owner_id, "email": owner_email, "temporary_password": temporary_password },
            "warning": "Share the temporary password securely. It is shown only once."
        })),
    ))
}

/// SMS sender names: up to 11 letters/digits (a network rule in most countries).
fn validate_sender_id(raw: &str) -> Result<String, AppError> {
    let s = raw.trim();
    if s.is_empty() || s.len() > 11 || !s.chars().all(|c| c.is_ascii_alphanumeric()) {
        return Err(AppError::BadRequest(
            "sender_id must be 1-11 letters or digits, no spaces".into(),
        ));
    }
    Ok(s.to_string())
}

// ---------------------------------------------------------------------------
// GET /admin/clients, GET /admin/clients/{id}
// ---------------------------------------------------------------------------

#[derive(Serialize, sqlx::FromRow)]
pub struct ClientSummary {
    id: Uuid,
    name: String,
    contact_email: String,
    sender_id: Option<String>,
    is_active: bool,
    sms_credits: i64,
    email_credits: i64,
    created_at: Timestamp,
    account_number: String,
    whatsapp_credits: i64,
    billing_mode: String,
}

const CLIENT_COLUMNS: &str =
    "c.id, c.name, c.contact_email, c.sender_id, c.is_active, c.sms_credits, c.email_credits, c.created_at,
     c.account_number, c.whatsapp_credits, c.billing_mode";

pub async fn list_clients(
    State(state): State<AppState>,
    staff: Staff<staff_perm::ViewClients>,
) -> Result<Json<Vec<ClientSummary>>, AppError> {
    // Owners/sub-admins see all ($1 = true). Account managers see only
    // companies assigned to them — the filter is in SQL, so nothing else is
    // ever loaded.
    let sql = format!(
        "SELECT {CLIENT_COLUMNS} FROM clients c
         WHERE $1 OR EXISTS (SELECT 1 FROM account_manager_clients a WHERE a.client_id = c.id AND a.staff_id = $2)
         ORDER BY c.created_at DESC"
    );
    let clients = sqlx::query_as::<_, ClientSummary>(&sql)
        .bind(staff.role.sees_all_clients())
        .bind(staff.id)
        .fetch_all(&state.db)
        .await?;
    Ok(Json(clients))
}

/// Everything staff need on one company's page.
#[derive(Serialize, sqlx::FromRow)]
pub struct ClientDetail {
    #[sqlx(flatten)]
    #[serde(flatten)]
    summary: ClientSummary,
    /// Messages per second for fair queueing; null = the platform default.
    send_rate_per_second: Option<i32>,
    sms_credit_limit: i64,
    email_credit_limit: i64,
    payment_terms_days: i32,
    /// Negotiated prices in cents per credit; null = the price list applies.
    sms_price_cents: Option<i32>,
    email_price_cents: Option<i32>,
    /// Sends to more people than this wait for approval; null = never.
    approval_threshold: Option<i32>,
}

#[derive(Serialize, sqlx::FromRow)]
struct UsageRow {
    channel: String,
    messages: i64,
    failed: i64,
}

#[derive(Serialize, sqlx::FromRow)]
struct TransactionRow {
    id: i64,
    channel: String,
    kind: String,
    amount: i64,
    balance_after: i64,
    reference: Option<String>,
    amount_paid_cents: Option<i64>,
    created_at: Timestamp,
}

pub async fn get_client(
    State(state): State<AppState>,
    staff: Staff<staff_perm::ViewClients>,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, AppError> {
    staff.ensure_client_access(&state.db, id).await?;
    let sql = format!(
        "SELECT {CLIENT_COLUMNS}, c.send_rate_per_second, c.sms_credit_limit, c.email_credit_limit,
                c.payment_terms_days, c.sms_price_cents, c.email_price_cents, c.approval_threshold
         FROM clients c WHERE c.id = $1"
    );
    let client = sqlx::query_as::<_, ClientDetail>(&sql)
        .bind(id)
        .fetch_optional(&state.db)
        .await?
        .ok_or_else(|| AppError::NotFound("client not found".into()))?;

    // The last 30 days, by channel (uses the client/created_at index).
    let usage: Vec<UsageRow> = sqlx::query_as(
        "SELECT channel, COUNT(*) AS messages,
                COUNT(*) FILTER (WHERE status = 'failed') AS failed
         FROM messages WHERE client_id = $1 AND created_at > now() - interval '30 days'
         GROUP BY channel ORDER BY channel",
    )
    .bind(id)
    .fetch_all(&state.db)
    .await?;
    let paid_cents: i64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(amount_paid_cents), 0)::bigint FROM credit_transactions
         WHERE client_id = $1 AND kind = 'topup' AND created_at > now() - interval '30 days'",
    )
    .bind(id)
    .fetch_one(&state.db)
    .await?;
    let transactions: Vec<TransactionRow> = sqlx::query_as(
        "SELECT id, channel, kind, amount, balance_after, reference, amount_paid_cents, created_at
         FROM credit_transactions WHERE client_id = $1 ORDER BY created_at DESC, id DESC LIMIT 25",
    )
    .bind(id)
    .fetch_all(&state.db)
    .await?;

    let mut body = serde_json::to_value(client).map_err(|e| AppError::Internal(e.to_string()))?;
    body["usage_30d"] = json!(usage);
    body["paid_30d_cents"] = json!(paid_cents);
    body["recent_transactions"] = json!(transactions);
    Ok(Json(body))
}

// ---------------------------------------------------------------------------
// PATCH /admin/clients/{id} — suspend/reactivate, change sender ID
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateClientRequest {
    is_active: Option<bool>,
    sender_id: Option<String>,
    /// How fast this company's batches are spread out, in messages per
    /// second (fair queueing; see messages.rs). Unset = CLIENT_SEND_RATE.
    send_rate_per_second: Option<i32>,
}

const MAX_SEND_RATE: i32 = 100_000;

pub async fn update_client(
    State(state): State<AppState>,
    staff: Staff<staff_perm::UpdateClients>,
    Path(id): Path<Uuid>,
    Json(input): Json<UpdateClientRequest>,
) -> Result<Json<Value>, AppError> {
    staff.ensure_client_access(&state.db, id).await?;
    let sender_id = input
        .sender_id
        .as_deref()
        .map(validate_sender_id)
        .transpose()?;
    if let Some(rate) = input.send_rate_per_second {
        if !(1..=MAX_SEND_RATE).contains(&rate) {
            return Err(AppError::BadRequest(format!(
                "send_rate_per_second must be between 1 and {MAX_SEND_RATE}"
            )));
        }
    }

    let mut tx = state.db.begin().await?;
    let result = sqlx::query(
        "UPDATE clients
         SET is_active = COALESCE($2, is_active), sender_id = COALESCE($3, sender_id),
             send_rate_per_second = COALESCE($4, send_rate_per_second)
         WHERE id = $1",
    )
    .bind(id)
    .bind(input.is_active)
    .bind(&sender_id)
    .bind(input.send_rate_per_second)
    .execute(&mut *tx)
    .await?;
    if result.rows_affected() == 0 {
        return Err(AppError::NotFound("client not found".into()));
    }
    let action = match input.is_active {
        Some(false) => "client.suspend",
        Some(true) => "client.reactivate",
        None => "client.update",
    };
    audit::record(
        &mut *tx,
        staff.audit_actor(),
        Some(id),
        action,
        json!({ "is_active": input.is_active, "sender_id": sender_id, "send_rate_per_second": input.send_rate_per_second }),
    )
    .await?;
    tx.commit().await?;

    // Forget cached logins for this company so the change applies right away here.
    state
        .security
        .client_cache
        .remove_where(|p| p.client_id == id);
    Ok(Json(json!({ "updated": true })))
}

// ---------------------------------------------------------------------------
// POST /admin/clients/{id}/topups — record a purchase of credits
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TopUpRequest {
    channel: Channel,
    credits: i64,
    amount_paid_cents: i64, // money in cents: never use floating point for money
    payment_reference: String,
}

pub async fn top_up(
    State(state): State<AppState>,
    staff: Staff<staff_perm::RecordTopUps>,
    Path(id): Path<Uuid>,
    Json(input): Json<TopUpRequest>,
) -> Result<(StatusCode, Json<Value>), AppError> {
    staff.ensure_client_access(&state.db, id).await?;
    let new_balance = credits::top_up(
        &state.db,
        id,
        input.channel,
        input.credits,
        input.amount_paid_cents,
        &input.payment_reference,
        staff.audit_actor(),
    )
    .await?;

    Ok((
        StatusCode::CREATED,
        Json(json!({
            "client_id": id,
            "channel": input.channel,
            "credits_added": input.credits,
            "new_balance": new_balance,
        })),
    ))
}

// ---------------------------------------------------------------------------
// Company users, managed by staff (support)
// ---------------------------------------------------------------------------

pub async fn list_client_users(
    State(state): State<AppState>,
    staff: Staff<staff_perm::ViewClients>,
    Path(id): Path<Uuid>,
) -> Result<Json<Vec<UserView>>, AppError> {
    staff.ensure_client_access(&state.db, id).await?;
    Ok(Json(list_users_of(&state.db, id).await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateClientUserRequest {
    email: String,
    name: String,
    role: ClientRole,
}

pub async fn create_client_user(
    State(state): State<AppState>,
    staff: Staff<staff_perm::ManageClientUsers>,
    Path(id): Path<Uuid>,
    Json(input): Json<CreateClientUserRequest>,
) -> Result<(StatusCode, Json<Value>), AppError> {
    staff.ensure_client_access(&state.db, id).await?;
    let exists: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM clients WHERE id = $1)")
        .bind(id)
        .fetch_one(&state.db)
        .await?;
    if !exists {
        return Err(AppError::NotFound("client not found".into()));
    }
    // Staff may create any role, including a replacement owner.
    let created = insert_client_user(
        &state.db,
        id,
        &input.email,
        &input.name,
        input.role,
        staff.audit_actor(),
    )
    .await?;
    Ok((StatusCode::CREATED, Json(created)))
}

// ---------------------------------------------------------------------------
// GET /admin/messages?recipient= — support search across companies
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MessageSearch {
    /// A phone number (any common format) or an email address.
    recipient: String,
    limit: Option<i64>,
}

#[derive(Serialize, sqlx::FromRow)]
pub struct FoundMessage {
    id: i64,
    batch_id: Option<Uuid>,
    client_id: Uuid,
    client_name: String,
    channel: String,
    recipient: String,
    status: String,
    delivery_status: Option<String>,
    delivery_detail: Option<String>,
    last_error: Option<String>,
    credits: i64,
    created_at: Timestamp,
    sent_at: Option<Timestamp>,
}

/// "A customer says they never got our SMS": every message to that number or
/// address, newest first, from every company the staff member can see.
pub async fn search_messages(
    State(state): State<AppState>,
    staff: Staff<staff_perm::ViewClients>,
    Query(q): Query<MessageSearch>,
) -> Result<Json<Value>, AppError> {
    let raw = q.recipient.trim();
    let recipient = if raw.contains('@') {
        normalize_email(raw)
    } else {
        normalize_phone(raw)
    }
    .ok_or_else(|| {
        AppError::BadRequest("enter a phone number (e.g. 0712345678) or an email address".into())
    })?;
    let rows = sqlx::query_as::<_, FoundMessage>(
        "SELECT m.id, m.batch_id, m.client_id, c.name AS client_name, m.channel, m.recipient,
                m.status, m.delivery_status, m.delivery_detail, m.last_error, m.credits,
                m.created_at, m.sent_at
         FROM messages m JOIN clients c ON c.id = m.client_id
         WHERE m.recipient = $1
           AND ($2 OR EXISTS (SELECT 1 FROM account_manager_clients a
                              WHERE a.client_id = m.client_id AND a.staff_id = $3))
         ORDER BY m.created_at DESC LIMIT $4",
    )
    .bind(&recipient)
    .bind(staff.role.sees_all_clients())
    .bind(staff.id)
    .bind(q.limit.unwrap_or(50).clamp(1, 200))
    .fetch_all(&state.db)
    .await?;
    Ok(Json(json!({ "recipient": recipient, "messages": rows })))
}
