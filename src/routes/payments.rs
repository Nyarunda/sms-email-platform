//! Paybill and card/bank payments.
//!
//! PAYBILL (M-Pesa C2B). The customer pays our Paybill number from the M-Pesa
//! menu and types their company's account number: `ST10001` buys SMS
//! credits, `ST10001E` buys email credits. Safaricom then calls us:
//!   * VALIDATION (if enabled for the shortcode): may we accept this account
//!     number? Unknown numbers are refused, so the customer's money isn't taken.
//!   * CONFIRMATION: the payment happened. We add credits at the company's
//!     price; an unknown account number waits for staff ("unmatched").
//!
//! Each M-Pesa transaction id is recorded once, so a repeated confirmation
//! never adds credits twice.
//!
//! CARD AND BANK. `POST /v1/topups/card` places an order with the payment
//! provider and returns its payment page. The provider notifies us (IPN);
//! like M-Pesa callbacks, that's only a hint: we ask the provider for the
//! order's real status before adding credits. A reconciler re-checks open
//! orders every 30 seconds in case a notification never arrives.
//!
//! Company:  GET  /v1/topups/paybill            account numbers and recent payments
//!           POST /v1/topups/card               start a card/bank payment
//!           GET  /v1/topups/card/{id}
//! Webhooks: POST /webhooks/mpesa-c2b/{secret}/validation
//!           POST /webhooks/mpesa-c2b/{secret}/confirmation
//!           GET|POST /webhooks/pesapal/{account_id}/{secret}
//! Staff:    GET  /admin/paybill?status=unmatched
//!           POST /admin/paybill/{id}/assign    match to a company (two people)
//!           POST /admin/paybill/{id}/approve
//!           POST /admin/paybill/{id}/returned  the money was refunded by hand
//!           POST /admin/paybill/register-urls  tell Safaricom our URLs (owner)
//!           GET  /admin/card-payments?status=needs_review

use std::time::Duration;

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::watch;
use uuid::Uuid;

use crate::audit::{self, Actor};
use crate::auth::{constant_time_eq, Member, Staff};
use crate::credits;
use crate::error::{is_unique_violation, AppError};
use crate::models::Channel;
use crate::mpesa::{parse_c2b, C2bPayment};
use crate::payments::{CardGateway, OrderStatus};
use crate::permissions::{perm, staff_perm};
use crate::pricing;
use crate::routing::decrypt_secret;
use crate::security::ClientIp;
use crate::timestamp::Timestamp;
use crate::worker::sleep_or_stop;
use crate::AppState;

const MAX_CREDITS: i64 = 10_000_000;
/// Card orders never paid within this time are closed as expired.
const CARD_ORDER_LIFETIME_HOURS: i32 = 24;

// ---------------------------------------------------------------------------
// Shared checks
// ---------------------------------------------------------------------------

/// The M-Pesa callback secret and (if configured) Safaricom's IP addresses.
/// Wrong secret looks like any unknown URL (404).
fn check_mpesa_caller(state: &AppState, ip: &str, secret: &str) -> Result<(), AppError> {
    let limiter = &state.security.failed_auth_limiter;
    if !limiter.has_tokens(ip) {
        return Err(AppError::TooManyRequests);
    }
    let expected = state.config.mpesa_callback_secret.as_bytes();
    let ip_ok = state.config.mpesa_callback_allowed_ips.is_empty()
        || state
            .config
            .mpesa_callback_allowed_ips
            .iter()
            .any(|a| a == ip);
    if expected.is_empty() || !constant_time_eq(secret.as_bytes(), expected) || !ip_ok {
        limiter.check(ip);
        tracing::warn!("refused M-Pesa callback from {ip}");
        return Err(AppError::NotFound("not found".into()));
    }
    Ok(())
}

/// "ST10001" -> (ST10001, SMS); "ST10001E" -> (ST10001, email).
/// Case and spaces don't matter: customers type these on a phone keypad.
pub fn parse_account_reference(bill_ref: &str) -> (String, Channel) {
    let cleaned: String = bill_ref
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .collect::<String>()
        .to_ascii_uppercase();
    match cleaned.strip_suffix('E') {
        Some(account) if account.ends_with(|c: char| c.is_ascii_digit()) => {
            (account.to_string(), Channel::Email)
        }
        _ => (cleaned, Channel::Sms),
    }
}

async fn company_by_account(state: &AppState, account: &str) -> Result<Option<Uuid>, AppError> {
    Ok(
        sqlx::query_scalar("SELECT id FROM clients WHERE upper(account_number) = $1")
            .bind(account)
            .fetch_optional(&state.db)
            .await?,
    )
}

async fn notify(state: &AppState, client_id: Uuid, message: &str) {
    let result = sqlx::query(
        "INSERT INTO notifications (client_id, kind, message) VALUES ($1, 'payment', $2)",
    )
    .bind(client_id)
    .bind(message)
    .execute(&state.db)
    .await;
    if let Err(err) = result {
        tracing::warn!("couldn't save payment notification: {err}");
    }
}

// ---------------------------------------------------------------------------
// Paybill: company view
// ---------------------------------------------------------------------------

#[derive(Serialize, sqlx::FromRow)]
pub struct PaybillView {
    id: Uuid,
    trans_id: String,
    amount_kes: i64,
    bill_ref: String,
    status: String,
    channel: Option<String>,
    credits: Option<i64>,
    received_at: Timestamp,
}

pub async fn paybill_details(
    member: Member<perm::TopUpsCreate>,
    State(state): State<AppState>,
) -> Result<Json<Value>, AppError> {
    let account: String = sqlx::query_scalar("SELECT account_number FROM clients WHERE id = $1")
        .bind(member.client_id)
        .fetch_one(&state.db)
        .await?;
    let recent: Vec<PaybillView> = sqlx::query_as(
        "SELECT id, trans_id, amount_kes, bill_ref, status, channel, credits, received_at
         FROM paybill_payments WHERE client_id = $1 ORDER BY received_at DESC LIMIT 50",
    )
    .bind(member.client_id)
    .fetch_all(&state.db)
    .await?;
    Ok(Json(json!({
        "paybill": state.mpesa.shortcode(),
        "account_numbers": { "sms": account, "email": format!("{account}E") },
        "how_to_pay": "M-Pesa > Lipa na M-Pesa > Pay Bill: enter the Paybill number, then the account number for the credits you want.",
        "recent": recent,
    })))
}

// ---------------------------------------------------------------------------
// Paybill: Safaricom's calls
// ---------------------------------------------------------------------------

pub async fn c2b_validation(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    Path(secret): Path<String>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, AppError> {
    check_mpesa_caller(&state, &ip, &secret)?;
    let accept = json!({ "ResultCode": "0", "ResultDesc": "Accepted" });
    let Some(payment) = parse_c2b(&body) else {
        return Ok(Json(accept)); // can't tell: let the confirmation decide
    };
    let (account, _) = parse_account_reference(&payment.bill_ref);
    if company_by_account(&state, &account).await?.is_some() {
        Ok(Json(accept))
    } else {
        // C2B00012 = "Invalid Account Number": Safaricom cancels the payment.
        Ok(Json(
            json!({ "ResultCode": "C2B00012", "ResultDesc": "Rejected" }),
        ))
    }
}

pub async fn c2b_confirmation(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    Path(secret): Path<String>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, AppError> {
    check_mpesa_caller(&state, &ip, &secret)?;
    // Safaricom only needs to hear "received"; our bookkeeping is our business.
    let ok = Json(json!({ "ResultCode": 0, "ResultDesc": "Success" }));
    let Some(payment) = parse_c2b(&body) else {
        tracing::error!("unreadable Paybill confirmation");
        return Ok(ok);
    };
    match record_paybill(&state, &payment).await {
        Ok(outcome) => tracing::info!("Paybill payment {}: {outcome}", payment.trans_id),
        // Safaricom retries confirmations it gets no answer for; we answered,
        // so log loudly for staff (the payment details are in the error).
        Err(err) => tracing::error!("Paybill payment {} not recorded: {err:?}", payment.trans_id),
    }
    Ok(ok)
}

/// Records one Paybill payment and, if it matches a company, adds credits.
/// Public so the tests can call it. Returns what happened.
pub async fn record_paybill(
    state: &AppState,
    payment: &C2bPayment,
) -> Result<&'static str, AppError> {
    let (account, channel) = parse_account_reference(&payment.bill_ref);
    let client_id = company_by_account(state, &account).await?;
    let too_large = payment.amount_kes > state.config.max_topup_kes;
    if payment.amount_kes <= 0 {
        return Ok("ignored (no amount)");
    }

    let mut tx = state.db.begin().await?;
    let id: Option<Uuid> = sqlx::query_scalar(
        "INSERT INTO paybill_payments
             (trans_id, trans_time, amount_kes, bill_ref, short_code, msisdn, payer_name, status)
         VALUES ($1, $2, $3, $4, $5, $6, $7, 'unmatched')
         ON CONFLICT (trans_id) DO NOTHING
         RETURNING id",
    )
    .bind(&payment.trans_id)
    .bind(&payment.trans_time)
    .bind(payment.amount_kes)
    .bind(&payment.bill_ref)
    .bind(&payment.short_code)
    .bind(&payment.msisdn)
    .bind(&payment.payer_name)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(id) = id else {
        return Ok("duplicate (already recorded)");
    };
    let Some(client_id) = client_id.filter(|_| !too_large) else {
        tx.commit().await?;
        tracing::warn!(
            "Paybill payment {} for account '{}' waits for staff",
            payment.trans_id,
            payment.bill_ref
        );
        return Ok("unmatched: waiting for staff");
    };
    let credited = credit_paybill(
        state,
        &mut tx,
        id,
        client_id,
        channel,
        payment,
        Actor::System,
        None,
    )
    .await?;
    tx.commit().await?;
    notify(
        state,
        client_id,
        &format!(
            "Paybill payment {} of KES {} added {credited} {} credits.",
            payment.trans_id,
            payment.amount_kes,
            channel.as_str()
        ),
    )
    .await;
    Ok("credited")
}

/// Marks a Paybill payment credited and adds the credits, inside `tx`.
#[allow(clippy::too_many_arguments)]
async fn credit_paybill(
    state: &AppState,
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    payment_id: Uuid,
    client_id: Uuid,
    channel: Channel,
    payment: &C2bPayment,
    actor: Actor,
    resolution: Option<(Uuid, &str)>,
) -> Result<i64, AppError> {
    let (credits, price, _) = pricing::credits_for_amount(
        &state.db,
        &state.config,
        client_id,
        channel,
        payment.amount_kes,
    )
    .await?;
    if credits <= 0 {
        return Err(AppError::BadRequest(format!(
            "KES {} buys no {} credits at this company's price",
            payment.amount_kes,
            channel.as_str()
        )));
    }
    let updated = sqlx::query(
        "UPDATE paybill_payments
         SET status = 'credited', client_id = $2, channel = $3, credits = $4, price_cents = $5,
             credited_at = now(), resolved_by = $6, resolution_note = $7
         WHERE id = $1 AND status = 'unmatched'",
    )
    .bind(payment_id)
    .bind(client_id)
    .bind(channel.as_str())
    .bind(credits)
    .bind(price as i32)
    .bind(resolution.map(|(staff, _)| staff))
    .bind(resolution.map(|(_, note)| note))
    .execute(&mut **tx)
    .await?;
    if updated.rows_affected() != 1 {
        return Err(AppError::Conflict(
            "this payment was already handled".into(),
        ));
    }
    // The M-Pesa transaction id is the ledger reference: unique, so once only.
    credits::top_up_in_tx(
        tx,
        client_id,
        channel,
        credits,
        payment.amount_kes * 100,
        &format!("paybill:{}", payment.trans_id),
        actor,
    )
    .await?;
    Ok(credits)
}

// ---------------------------------------------------------------------------
// Paybill: staff
// ---------------------------------------------------------------------------

#[derive(Serialize, sqlx::FromRow)]
pub struct PaybillStaffView {
    id: Uuid,
    trans_id: String,
    trans_time: Option<String>,
    amount_kes: i64,
    bill_ref: String,
    msisdn: Option<String>,
    payer_name: Option<String>,
    status: String,
    client_id: Option<Uuid>,
    channel: Option<String>,
    credits: Option<i64>,
    proposed_by: Option<Uuid>,
    proposed_client_id: Option<Uuid>,
    proposed_channel: Option<String>,
    proposed_note: Option<String>,
    resolution_note: Option<String>,
    received_at: Timestamp,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StatusFilter {
    status: Option<String>,
}

pub async fn list_paybill(
    _staff: Staff<staff_perm::RecordTopUps>,
    State(state): State<AppState>,
    Query(filter): Query<StatusFilter>,
) -> Result<Json<Vec<PaybillStaffView>>, AppError> {
    let rows = sqlx::query_as::<_, PaybillStaffView>(
        "SELECT id, trans_id, trans_time, amount_kes, bill_ref, msisdn, payer_name, status, client_id,
                channel, credits, proposed_by, proposed_client_id, proposed_channel, proposed_note,
                resolution_note, received_at
         FROM paybill_payments WHERE status = $1 ORDER BY received_at DESC LIMIT 200",
    )
    .bind(filter.status.as_deref().unwrap_or("unmatched"))
    .fetch_all(&state.db)
    .await?;
    Ok(Json(rows))
}

fn note_of(note: &str) -> Result<&str, AppError> {
    let note = note.trim();
    if note.is_empty() || note.chars().count() > 500 {
        return Err(AppError::BadRequest(
            "note must be 1-500 characters: say what you checked".into(),
        ));
    }
    Ok(note)
}

#[derive(sqlx::FromRow)]
struct StoredC2b {
    trans_id: String,
    trans_time: Option<String>,
    amount_kes: i64,
    bill_ref: String,
    short_code: Option<String>,
    msisdn: Option<String>,
    payer_name: Option<String>,
    status: String,
}

async fn load_c2b(state: &AppState, id: Uuid) -> Result<(C2bPayment, String), AppError> {
    let row: Option<StoredC2b> = sqlx::query_as(
        "SELECT trans_id, trans_time, amount_kes, bill_ref, short_code, msisdn, payer_name, status
         FROM paybill_payments WHERE id = $1",
    )
    .bind(id)
    .fetch_optional(&state.db)
    .await?;
    let row = row.ok_or_else(|| AppError::NotFound("payment not found".into()))?;
    Ok((
        C2bPayment {
            trans_id: row.trans_id,
            trans_time: row.trans_time,
            amount_kes: row.amount_kes,
            bill_ref: row.bill_ref,
            short_code: row.short_code,
            msisdn: row.msisdn,
            payer_name: row.payer_name,
        },
        row.status,
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Assign {
    client_id: Uuid,
    channel: Channel,
    note: String,
}

/// Match an unmatched payment to a company. With the two-person rule on
/// (REQUIRE_TWO_PERSON_APPROVAL), this only PROPOSES; a different staff
/// member approves.
pub async fn assign_paybill(
    staff: Staff<staff_perm::RecordTopUps>,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(req): Json<Assign>,
) -> Result<(StatusCode, Json<Value>), AppError> {
    let note = note_of(&req.note)?;
    if req.channel == Channel::Whatsapp {
        return Err(AppError::BadRequest(
            "Paybill payments buy sms or email credits; use card or M-Pesa prompts for WhatsApp"
                .into(),
        ));
    }
    let (payment, status) = load_c2b(&state, id).await?;
    if status != "unmatched" {
        return Err(AppError::Conflict(
            "this payment was already handled".into(),
        ));
    }
    let exists: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM clients WHERE id = $1)")
        .bind(req.client_id)
        .fetch_one(&state.db)
        .await?;
    if !exists {
        return Err(AppError::NotFound("client not found".into()));
    }

    if state.config.require_two_person_approval {
        sqlx::query(
            "UPDATE paybill_payments
             SET proposed_by = $2, proposed_client_id = $3, proposed_channel = $4, proposed_note = $5
             WHERE id = $1 AND status = 'unmatched'",
        )
        .bind(id)
        .bind(staff.id)
        .bind(req.client_id)
        .bind(req.channel.as_str())
        .bind(note)
        .execute(&state.db)
        .await?;
        audit::record(
            &state.db,
            staff.audit_actor(),
            Some(req.client_id),
            "paybill.assign_proposed",
            json!({ "payment_id": id, "trans_id": payment.trans_id, "channel": req.channel, "note": note }),
        )
        .await?;
        return Ok((
            StatusCode::ACCEPTED,
            Json(json!({ "credited": false, "awaiting_approval": true })),
        ));
    }

    let mut tx = state.db.begin().await?;
    let credits = credit_paybill(
        &state,
        &mut tx,
        id,
        req.client_id,
        req.channel,
        &payment,
        staff.audit_actor(),
        Some((staff.id, note)),
    )
    .await?;
    tx.commit().await?;
    audit::record(
        &state.db,
        staff.audit_actor(),
        Some(req.client_id),
        "paybill.assigned",
        json!({ "payment_id": id, "trans_id": payment.trans_id, "credits": credits, "note": note }),
    )
    .await?;
    Ok((
        StatusCode::OK,
        Json(json!({ "credited": true, "credits": credits })),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NoteOnly {
    note: String,
}

pub async fn approve_paybill(
    staff: Staff<staff_perm::RecordTopUps>,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(req): Json<NoteOnly>,
) -> Result<Json<Value>, AppError> {
    let note = note_of(&req.note)?;
    let (payment, status) = load_c2b(&state, id).await?;
    if status != "unmatched" {
        return Err(AppError::Conflict(
            "this payment was already handled".into(),
        ));
    }
    let proposal: (Option<Uuid>, Option<Uuid>, Option<String>) = sqlx::query_as(
        "SELECT proposed_by, proposed_client_id, proposed_channel FROM paybill_payments WHERE id = $1",
    )
    .bind(id)
    .fetch_one(&state.db)
    .await?;
    let (Some(proposed_by), Some(client_id), Some(channel)) = proposal else {
        return Err(AppError::Conflict(
            "nobody has proposed a company for this payment yet".into(),
        ));
    };
    if proposed_by == staff.id {
        return Err(AppError::Forbidden(
            "a different staff member must approve your proposal".into(),
        ));
    }
    let channel =
        Channel::parse(&channel).ok_or_else(|| AppError::Internal("bad channel".into()))?;
    let combined = format!("approved: {note}");
    let mut tx = state.db.begin().await?;
    let credits = credit_paybill(
        &state,
        &mut tx,
        id,
        client_id,
        channel,
        &payment,
        staff.audit_actor(),
        Some((staff.id, &combined)),
    )
    .await?;
    tx.commit().await?;
    audit::record(
        &state.db,
        staff.audit_actor(),
        Some(client_id),
        "paybill.assign_approved",
        json!({ "payment_id": id, "trans_id": payment.trans_id, "proposed_by": proposed_by,
                "credits": credits, "note": note }),
    )
    .await?;
    Ok(Json(json!({ "credited": true, "credits": credits })))
}

/// The money was sent back to the customer outside the system.
pub async fn mark_paybill_returned(
    staff: Staff<staff_perm::RecordTopUps>,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(req): Json<NoteOnly>,
) -> Result<Json<Value>, AppError> {
    let note = note_of(&req.note)?;
    let updated = sqlx::query(
        "UPDATE paybill_payments SET status = 'returned', resolved_by = $2, resolution_note = $3
         WHERE id = $1 AND status = 'unmatched'",
    )
    .bind(id)
    .bind(staff.id)
    .bind(note)
    .execute(&state.db)
    .await?;
    if updated.rows_affected() != 1 {
        return Err(AppError::Conflict(
            "only unmatched payments can be marked returned".into(),
        ));
    }
    audit::record(
        &state.db,
        staff.audit_actor(),
        None,
        "paybill.returned",
        json!({ "payment_id": id, "note": note }),
    )
    .await?;
    Ok(Json(json!({ "returned": true })))
}

pub async fn register_c2b_urls(
    staff: Staff<staff_perm::ManageProviders>,
    State(state): State<AppState>,
) -> Result<Json<Value>, AppError> {
    let base = state.config.public_base_url.trim_end_matches('/');
    let secret = &state.config.mpesa_callback_secret;
    if base.is_empty() || secret.is_empty() {
        return Err(AppError::BadRequest(
            "set PUBLIC_BASE_URL and MPESA_CALLBACK_SECRET first".into(),
        ));
    }
    let validation = format!("{base}/webhooks/mpesa-c2b/{secret}/validation");
    let confirmation = format!("{base}/webhooks/mpesa-c2b/{secret}/confirmation");
    let reply = state
        .mpesa
        .register_c2b_urls(&validation, &confirmation)
        .await
        .map_err(|err| AppError::BadRequest(err.message))?;
    audit::record(
        &state.db,
        staff.audit_actor(),
        None,
        "paybill.register_urls",
        json!({ "shortcode": state.mpesa.shortcode() }),
    )
    .await?;
    Ok(Json(json!({ "registered": true, "safaricom_says": reply })))
}

// ---------------------------------------------------------------------------
// Card / bank payments
// ---------------------------------------------------------------------------

/// Loads a payment provider account and builds its gateway.
async fn gateway_for(state: &AppState, account_id: Uuid) -> Result<(CardGateway, Value), AppError> {
    let row: Option<(String, Value, Option<String>)> = sqlx::query_as(
        "SELECT kind, settings, secret_encrypted FROM provider_accounts
         WHERE id = $1 AND channel = 'payments'",
    )
    .bind(account_id)
    .fetch_optional(&state.db)
    .await?;
    let (kind, settings, secret_encrypted) =
        row.ok_or_else(|| AppError::Internal(format!("payment account {account_id} is gone")))?;
    if crate::routing::is_test_kind(&kind) && !state.providers.allows_test_kinds() {
        return Err(AppError::Internal(format!(
            "{kind} payments are off in production"
        )));
    }
    let secret = decrypt_secret(&state.secrets, account_id, secret_encrypted.as_deref())
        .map_err(AppError::Internal)?;
    let gateway =
        CardGateway::from_account(&kind, &settings, &secret).map_err(AppError::Internal)?;
    Ok((gateway, secret))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StartCard {
    channel: Channel,
    credits: i64,
    /// Shown on the payment page and used for the receipt.
    email: Option<String>,
    phone: Option<String>,
}

#[derive(Serialize, sqlx::FromRow)]
pub struct CardView {
    id: Uuid,
    channel: String,
    credits: i64,
    amount_kes: i64,
    status: String,
    redirect_url: Option<String>,
    payment_method: Option<String>,
    confirmation_code: Option<String>,
    created_at: Timestamp,
    completed_at: Option<Timestamp>,
}

const CARD_COLUMNS: &str = "id, channel, credits, amount_kes, status, redirect_url, payment_method, confirmation_code, created_at, completed_at";

pub async fn start_card_payment(
    member: Member<perm::TopUpsCreate>,
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<StartCard>,
) -> Result<(StatusCode, Json<Value>), AppError> {
    let key = super::idempotency_key(&headers)?;
    if let Some(key) = &key {
        let sql = format!("SELECT {CARD_COLUMNS} FROM card_payments WHERE client_id = $1 AND idempotency_key = $2");
        if let Some(existing) = sqlx::query_as::<_, CardView>(&sql)
            .bind(member.client_id)
            .bind(key)
            .fetch_optional(&state.db)
            .await?
        {
            return Ok((
                StatusCode::OK,
                Json(json!({ "payment": existing, "duplicate": true })),
            ));
        }
    }
    if !(1..=MAX_CREDITS).contains(&req.credits) {
        return Err(AppError::BadRequest(format!(
            "credits must be 1 to {MAX_CREDITS}"
        )));
    }
    let email = valid_or_absent(
        req.email.as_deref(),
        crate::validation::normalize_email,
        "email",
    )?;
    let phone = valid_or_absent(
        req.phone.as_deref(),
        crate::validation::normalize_phone,
        "phone",
    )?;

    let Some(account_id) = super::providers::first_payment_account(&state).await? else {
        return Err(AppError::BadRequest(
            "card payments are not available right now".into(),
        ));
    };
    let quote = pricing::quote(
        &state.db,
        &state.config,
        member.client_id,
        req.channel,
        req.credits,
    )
    .await?;
    let (min, max) = (state.config.min_topup_kes, state.config.max_topup_kes);
    if quote.amount_kes < min || quote.amount_kes > max {
        return Err(AppError::BadRequest(format!(
            "a top-up must cost between KES {min} and KES {max} (this one is KES {})",
            quote.amount_kes
        )));
    }
    let (gateway, _) = gateway_for(&state, account_id).await?;

    // Record the payment BEFORE contacting the provider.
    let payment_id: Uuid = sqlx::query_scalar(
        "INSERT INTO card_payments
             (client_id, initiated_by, provider_account_id, channel, credits, amount_kes, idempotency_key)
         VALUES ($1, $2, $3, $4, $5, $6, $7) RETURNING id",
    )
    .bind(member.client_id)
    .bind(member.user().map(|(id, _)| id))
    .bind(account_id)
    .bind(req.channel.as_str())
    .bind(req.credits)
    .bind(quote.amount_kes)
    .bind(&key)
    .fetch_one(&state.db)
    .await
    .map_err(|err| {
        if is_unique_violation(&err) {
            AppError::Conflict("a request with this Idempotency-Key is already being processed".into())
        } else {
            err.into()
        }
    })?;

    let return_url = format!(
        "{}/payment-complete?payment_id={payment_id}",
        state.config.public_base_url.trim_end_matches('/')
    );
    let description = format!(
        "{} {} credits",
        req.credits,
        req.channel.as_str().to_uppercase()
    );
    let order = match gateway
        .submit_order(
            &payment_id.to_string(),
            quote.amount_kes,
            &description,
            &return_url,
            email.as_deref(),
            phone.as_deref(),
        )
        .await
    {
        Ok(order) => order,
        Err(err) => {
            // The order wasn't placed, so no money can move: close it.
            tracing::warn!("card order {payment_id} refused: {err}");
            sqlx::query(
                "UPDATE card_payments SET status = 'failed', result_desc = $2, completed_at = now() WHERE id = $1",
            )
            .bind(payment_id)
            .bind(err.0.chars().take(300).collect::<String>())
            .execute(&state.db)
            .await?;
            return Err(AppError::BadRequest(
                "the payment provider couldn't start this payment; try again shortly".into(),
            ));
        }
    };
    sqlx::query("UPDATE card_payments SET order_tracking_id = $2, redirect_url = $3 WHERE id = $1")
        .bind(payment_id)
        .bind(&order.tracking_id)
        .bind(&order.redirect_url)
        .execute(&state.db)
        .await?;
    audit::record(
        &state.db,
        member.audit_actor(),
        Some(member.client_id),
        "topup.card_started",
        json!({ "payment_id": payment_id, "channel": req.channel, "credits": req.credits,
                "amount_kes": quote.amount_kes }),
    )
    .await?;
    Ok((
        StatusCode::ACCEPTED,
        Json(json!({
            "payment_id": payment_id,
            "status": "pending",
            "amount_kes": quote.amount_kes,
            "redirect_url": order.redirect_url,
            "message": "Open redirect_url to pay by card, bank or mobile money. Credits are added as soon as the payment is confirmed.",
        })),
    ))
}

/// Absent stays absent; present but invalid is an error.
fn valid_or_absent(
    value: Option<&str>,
    normalise: fn(&str) -> Option<String>,
    what: &str,
) -> Result<Option<String>, AppError> {
    match value {
        None => Ok(None),
        Some(raw) => normalise(raw)
            .map(Some)
            .ok_or_else(|| AppError::BadRequest(format!("{what} is not valid"))),
    }
}

pub async fn get_card_payment(
    member: Member<perm::TopUpsCreate>,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<CardView>, AppError> {
    let sql = format!("SELECT {CARD_COLUMNS} FROM card_payments WHERE id = $1 AND client_id = $2");
    let row = sqlx::query_as::<_, CardView>(&sql)
        .bind(id)
        .bind(member.client_id)
        .fetch_optional(&state.db)
        .await?
        .ok_or_else(|| AppError::NotFound("payment not found".into()))?;
    Ok(Json(row))
}

#[derive(Deserialize)]
pub struct IpnParams {
    #[serde(rename = "OrderTrackingId")]
    order_tracking_id: Option<String>,
    #[serde(rename = "OrderMerchantReference")]
    merchant_reference: Option<String>,
    #[serde(rename = "OrderNotificationType")]
    notification_type: Option<String>,
}

/// The payment provider's notification. GET (query string) or POST (JSON).
pub async fn pesapal_ipn(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    Path((account_id, secret)): Path<(Uuid, String)>,
    Query(params): Query<IpnParams>,
    body: axum::body::Bytes,
) -> Result<Json<Value>, AppError> {
    let limiter = &state.security.failed_auth_limiter;
    if !limiter.has_tokens(&ip) {
        return Err(AppError::TooManyRequests);
    }
    // The URL's secret must match the one generated for this account.
    let stored: Option<Option<String>> = sqlx::query_scalar(
        "SELECT secret_encrypted FROM provider_accounts WHERE id = $1 AND channel = 'payments'",
    )
    .bind(account_id)
    .fetch_optional(&state.db)
    .await?;
    let expected = stored
        .and_then(|s| decrypt_secret(&state.secrets, account_id, s.as_deref()).ok())
        .and_then(|s| {
            s.get("ipn_secret")
                .and_then(Value::as_str)
                .map(String::from)
        });
    if !expected.is_some_and(|e| constant_time_eq(e.as_bytes(), secret.as_bytes())) {
        limiter.check(&ip);
        return Err(AppError::NotFound("not found".into()));
    }

    // POSTed notifications carry the same fields as JSON.
    let posted: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let field = |query: &Option<String>, name: &str| {
        query
            .clone()
            .or_else(|| posted[name].as_str().map(String::from))
            .unwrap_or_default()
    };
    let tracking_id = field(&params.order_tracking_id, "OrderTrackingId");
    let reference = field(&params.merchant_reference, "OrderMerchantReference");
    let kind = field(&params.notification_type, "OrderNotificationType");

    let payment_id: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM card_payments WHERE order_tracking_id = $1 AND provider_account_id = $2",
    )
    .bind(&tracking_id)
    .bind(account_id)
    .fetch_optional(&state.db)
    .await?;
    match payment_id {
        Some(payment_id) => {
            if let Err(err) = check_card_payment(&state, payment_id).await {
                // The reconciler will try again.
                tracing::error!("card payment {payment_id} not checked: {err:?}");
            }
        }
        None => tracing::warn!("payment notification for unknown order {tracking_id}"),
    }
    // The provider wants its own fields echoed back with status 200.
    Ok(Json(json!({
        "orderNotificationType": kind,
        "orderTrackingId": tracking_id,
        "orderMerchantReference": reference,
        "status": 200,
    })))
}

#[derive(sqlx::FromRow)]
struct CardRow {
    client_id: Uuid,
    provider_account_id: Uuid,
    channel: String,
    credits: i64,
    amount_kes: i64,
    status: String,
    order_tracking_id: Option<String>,
    too_old: bool,
}

/// Asks the provider for an order's real status and acts on it.
/// Public so the tests can call it. Returns what happened.
pub async fn check_card_payment(
    state: &AppState,
    payment_id: Uuid,
) -> Result<&'static str, AppError> {
    let row: Option<CardRow> = sqlx::query_as(
        "SELECT client_id, provider_account_id, channel, credits, amount_kes, status, order_tracking_id,
                created_at < now() - make_interval(hours => $2) AS too_old
         FROM card_payments WHERE id = $1",
    )
    .bind(payment_id)
    .bind(CARD_ORDER_LIFETIME_HOURS)
    .fetch_optional(&state.db)
    .await?;
    let Some(CardRow {
        client_id,
        provider_account_id: account_id,
        channel,
        credits,
        amount_kes,
        status,
        order_tracking_id: tracking_id,
        too_old,
    }) = row
    else {
        return Err(AppError::NotFound("payment not found".into()));
    };
    let Some(tracking_id) = tracking_id else {
        return Ok("no order yet");
    };
    if !matches!(status.as_str(), "pending" | "succeeded") {
        return Ok("already closed");
    }
    let channel =
        Channel::parse(&channel).ok_or_else(|| AppError::Internal("bad channel".into()))?;
    let (gateway, _) = gateway_for(state, account_id).await?;
    let answer = gateway
        .status(&tracking_id, amount_kes)
        .await
        .map_err(|e| AppError::Internal(e.0))?;

    match (status.as_str(), answer) {
        (
            "pending",
            OrderStatus::Completed {
                amount_kes: paid,
                method,
                confirmation_code,
            },
        ) if paid == amount_kes => {
            let mut tx = state.db.begin().await?;
            let updated = sqlx::query(
                "UPDATE card_payments SET status = 'succeeded', payment_method = $2, confirmation_code = $3,
                        result_desc = 'Paid', completed_at = now()
                 WHERE id = $1 AND status = 'pending'",
            )
            .bind(payment_id)
            .bind(&method)
            .bind(&confirmation_code)
            .execute(&mut *tx)
            .await?;
            if updated.rows_affected() != 1 {
                return Ok("already settled");
            }
            credits::top_up_in_tx(
                &mut tx,
                client_id,
                channel,
                credits,
                amount_kes * 100,
                &format!("card:{payment_id}"),
                Actor::System,
            )
            .await?;
            tx.commit().await?;
            notify(
                state,
                client_id,
                &format!(
                    "Card payment of KES {amount_kes} added {credits} {} credits.",
                    channel.as_str()
                ),
            )
            .await;
            Ok("settled")
        }
        (
            "pending",
            OrderStatus::Completed {
                amount_kes: paid, ..
            },
        ) => {
            // Money moved, but not the amount we asked for: a person decides.
            sqlx::query(
                "UPDATE card_payments SET status = 'needs_review', result_desc = $2 WHERE id = $1 AND status = 'pending'",
            )
            .bind(payment_id)
            .bind(format!("paid KES {paid}, expected KES {amount_kes}"))
            .execute(&state.db)
            .await?;
            tracing::error!(
                "card payment {payment_id}: paid KES {paid}, expected KES {amount_kes}"
            );
            Ok("needs review")
        }
        ("pending", OrderStatus::Failed { description }) => {
            sqlx::query(
                "UPDATE card_payments SET status = 'failed', result_desc = $2, completed_at = now()
                 WHERE id = $1 AND status = 'pending'",
            )
            .bind(payment_id)
            .bind(description.chars().take(300).collect::<String>())
            .execute(&state.db)
            .await?;
            Ok("failed")
        }
        ("pending", OrderStatus::Reversed) => {
            sqlx::query(
                "UPDATE card_payments SET status = 'failed', result_desc = 'Reversed by the provider', completed_at = now()
                 WHERE id = $1 AND status = 'pending'",
            )
            .bind(payment_id)
            .execute(&state.db)
            .await?;
            Ok("failed (reversed)")
        }
        ("pending", OrderStatus::Pending) if too_old => {
            sqlx::query(
                "UPDATE card_payments SET status = 'expired', result_desc = 'Not paid within 24 hours', completed_at = now()
                 WHERE id = $1 AND status = 'pending'",
            )
            .bind(payment_id)
            .execute(&state.db)
            .await?;
            Ok("expired")
        }
        ("succeeded", OrderStatus::Reversed) => {
            // Credited earlier, now reversed (e.g. a chargeback). Flag it for
            // staff; they decide whether to take the credits back.
            sqlx::query(
                "UPDATE card_payments SET status = 'reversed', result_desc = 'Reversed after credits were added'
                 WHERE id = $1 AND status = 'succeeded'",
            )
            .bind(payment_id)
            .execute(&state.db)
            .await?;
            audit::record(
                &state.db,
                Actor::System,
                Some(client_id),
                "topup.card_reversed",
                json!({ "payment_id": payment_id, "credits": credits, "amount_kes": amount_kes }),
            )
            .await?;
            tracing::error!(
                "card payment {payment_id} was reversed after crediting {credits} credits"
            );
            Ok("reversed")
        }
        _ => Ok("no change"),
    }
}

#[derive(Serialize, sqlx::FromRow)]
pub struct CardStaffView {
    id: Uuid,
    client_id: Uuid,
    channel: String,
    credits: i64,
    amount_kes: i64,
    status: String,
    result_desc: Option<String>,
    created_at: Timestamp,
}

pub async fn list_card_payments(
    _staff: Staff<staff_perm::RecordTopUps>,
    State(state): State<AppState>,
    Query(filter): Query<StatusFilter>,
) -> Result<Json<Value>, AppError> {
    let rows = sqlx::query_as::<_, CardStaffView>(
        "SELECT id, client_id, channel, credits, amount_kes, status, result_desc, created_at
         FROM card_payments WHERE status = $1 ORDER BY created_at DESC LIMIT 200",
    )
    .bind(filter.status.as_deref().unwrap_or("needs_review"))
    .fetch_all(&state.db)
    .await?;
    Ok(Json(
        serde_json::to_value(rows).map_err(|e| AppError::Internal(e.to_string()))?,
    ))
}

// ---------------------------------------------------------------------------
// Reconciler for card payments
// ---------------------------------------------------------------------------

pub async fn run_reconciler(state: AppState, mut stop: watch::Receiver<bool>) {
    loop {
        if *stop.borrow() {
            break;
        }
        if let Err(err) = reconcile_card_payments(&state).await {
            tracing::error!("card payment reconciliation failed: {err:?}");
        }
        sleep_or_stop(&mut stop, Duration::from_secs(30)).await;
    }
}

/// One pass over open card orders older than a minute. Public for the tests.
pub async fn reconcile_card_payments(state: &AppState) -> Result<usize, AppError> {
    let due: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM card_payments
         WHERE status = 'pending' AND order_tracking_id IS NOT NULL
           AND created_at < now() - interval '60 seconds'
         ORDER BY created_at LIMIT 100",
    )
    .fetch_all(&state.db)
    .await?;
    for id in &due {
        if let Err(err) = check_card_payment(state, *id).await {
            tracing::warn!("couldn't check card payment {id}: {err:?}");
        }
    }
    Ok(due.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_references() {
        assert_eq!(
            parse_account_reference("ST10001"),
            ("ST10001".into(), Channel::Sms)
        );
        assert_eq!(
            parse_account_reference(" st 10001 e "),
            ("ST10001".into(), Channel::Email)
        );
        assert_eq!(
            parse_account_reference("ST-10001E"),
            ("ST10001".into(), Channel::Email)
        );
        // An E that isn't a suffix after digits stays part of the reference.
        assert_eq!(parse_account_reference("STE"), ("STE".into(), Channel::Sms));
    }
}
