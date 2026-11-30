//! Account management for clients (authenticated with their API key).

use crate::timestamp::Timestamp;
use axum::extract::{Query, State};
use axum::Json;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::ListParams;
use crate::auth::Member;
use crate::error::AppError;
use crate::permissions::perm;
use crate::AppState;

// ---------------------------------------------------------------------------
// GET /v1/account — balances and settings
// ---------------------------------------------------------------------------

#[derive(Serialize, sqlx::FromRow)]
pub struct AccountView {
    id: Uuid,
    name: String,
    contact_email: String,
    sender_id: Option<String>,
    /// For M-Pesa Paybill payments: this for SMS credits, plus "E" for email.
    account_number: String,
    /// "prepaid" or "postpaid". Postpaid balances may go down to minus the limit.
    billing_mode: String,
    sms_credit_limit: i64,
    email_credit_limit: i64,
    sms_credits: i64,
    email_credits: i64,
    whatsapp_credits: i64,
    sms_warning_at: i64,
    sms_critical_at: i64,
    email_warning_at: i64,
    email_critical_at: i64,
    created_at: Timestamp,
}

pub async fn get_account(
    client: Member<perm::AccountRead>,
    State(state): State<AppState>,
) -> Result<Json<AccountView>, AppError> {
    let account = fetch_account(&state, client.client_id).await?;
    Ok(Json(account))
}

async fn fetch_account(state: &AppState, client_id: Uuid) -> Result<AccountView, AppError> {
    let account = sqlx::query_as::<_, AccountView>(
        "SELECT id, name, contact_email, sender_id, account_number, billing_mode,
                sms_credit_limit, email_credit_limit, sms_credits, email_credits, whatsapp_credits,
                sms_warning_at, sms_critical_at, email_warning_at, email_critical_at, created_at
         FROM clients WHERE id = $1",
    )
    .bind(client_id)
    .fetch_one(&state.db)
    .await?;
    Ok(account)
}

// ---------------------------------------------------------------------------
// PUT /v1/account/alerts — change when low-balance alerts are sent
// ---------------------------------------------------------------------------

/// Every field is optional: send only what you want to change.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)] // reject unexpected fields instead of silently ignoring them
pub struct AlertSettings {
    sms_warning_at: Option<i64>,
    sms_critical_at: Option<i64>,
    email_warning_at: Option<i64>,
    email_critical_at: Option<i64>,
}

pub async fn update_alert_settings(
    client: Member<perm::AccountSettingsUpdate>,
    State(state): State<AppState>,
    Json(input): Json<AlertSettings>,
) -> Result<Json<AccountView>, AppError> {
    let current = fetch_account(&state, client.client_id).await?;

    // Merge: new value if given, otherwise keep the current one.
    let sms_warning = input.sms_warning_at.unwrap_or(current.sms_warning_at);
    let sms_critical = input.sms_critical_at.unwrap_or(current.sms_critical_at);
    let email_warning = input.email_warning_at.unwrap_or(current.email_warning_at);
    let email_critical = input.email_critical_at.unwrap_or(current.email_critical_at);

    for (label, warning, critical) in [
        ("sms", sms_warning, sms_critical),
        ("email", email_warning, email_critical),
    ] {
        if critical < 0 || warning < 0 {
            return Err(AppError::BadRequest(format!(
                "{label} alert levels cannot be negative"
            )));
        }
        if critical >= warning {
            return Err(AppError::BadRequest(format!(
                "{label}_critical_at ({critical}) must be lower than {label}_warning_at ({warning})"
            )));
        }
    }

    sqlx::query(
        "UPDATE clients
         SET sms_warning_at = $2, sms_critical_at = $3, email_warning_at = $4, email_critical_at = $5
         WHERE id = $1",
    )
    .bind(client.client_id)
    .bind(sms_warning)
    .bind(sms_critical)
    .bind(email_warning)
    .bind(email_critical)
    .execute(&state.db)
    .await?;

    Ok(Json(fetch_account(&state, client.client_id).await?))
}

// ---------------------------------------------------------------------------
// GET /v1/account/transactions?limit=50 — the "bank statement"
// GET /v1/account/notifications?limit=50 — low-balance alerts etc.
// ---------------------------------------------------------------------------

#[derive(Serialize, sqlx::FromRow)]
pub struct TransactionView {
    id: i64,
    channel: String,
    kind: String,
    amount: i64,
    balance_after: i64,
    reference: Option<String>,
    amount_paid_cents: Option<i64>,
    created_at: Timestamp,
}

pub async fn list_transactions(
    client: Member<perm::TransactionsRead>,
    State(state): State<AppState>,
    Query(params): Query<ListParams>,
) -> Result<Json<Vec<TransactionView>>, AppError> {
    let rows = sqlx::query_as::<_, TransactionView>(
        "SELECT id, channel, kind, amount, balance_after, reference, amount_paid_cents, created_at
         FROM credit_transactions WHERE client_id = $1
         ORDER BY created_at DESC, id DESC LIMIT $2",
    )
    .bind(client.client_id)
    .bind(params.limit())
    .fetch_all(&state.db)
    .await?;
    Ok(Json(rows))
}

#[derive(Serialize, sqlx::FromRow)]
pub struct NotificationView {
    id: i64,
    kind: String,
    message: String,
    created_at: Timestamp,
}

pub async fn list_notifications(
    client: Member<perm::NotificationsRead>,
    State(state): State<AppState>,
    Query(params): Query<ListParams>,
) -> Result<Json<Vec<NotificationView>>, AppError> {
    let rows = sqlx::query_as::<_, NotificationView>(
        "SELECT id, kind, message, created_at FROM notifications
         WHERE client_id = $1 ORDER BY created_at DESC, id DESC LIMIT $2",
    )
    .bind(client.client_id)
    .bind(params.limit())
    .fetch_all(&state.db)
    .await?;
    Ok(Json(rows))
}
