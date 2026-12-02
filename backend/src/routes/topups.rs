//! Buying credits with M-Pesa.
//!
//!   POST /v1/topups/mpesa              start a payment (PIN prompt on the phone)
//!   GET  /v1/topups/mpesa              recent payments
//!   GET  /v1/topups/mpesa/{id}         one payment's status (front-ends poll this)
//!   POST /webhooks/mpesa/{secret}      Safaricom tells us the result
//!   GET  /admin/payments/review        staff: payments nobody could settle automatically
//!   POST /admin/payments/{id}/resolve  staff: resolve one in review (or propose "paid")
//!   POST /admin/payments/{id}/approve  staff: a SECOND person approves a "paid" proposal
//!
//! THE GOLDEN RULES OF THIS FILE
//!   1. A callback is only a hint. What we DO is decided by asking Safaricom
//!      directly (STK Query), so a forged callback can neither add credits
//!      nor cancel a real payment.
//!   2. "We don't know" is never treated as "it failed". A customer may have
//!      paid. Unknown outcomes stay open, then go to staff for review.
//!   3. Credits for one payment are added exactly once, guaranteed by the
//!      database (`WHERE status = ...` updates and a unique ledger reference).

use std::time::Duration;

use crate::timestamp::Timestamp;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::watch;
use uuid::Uuid;

use super::ListParams;
use crate::audit::{self, Actor};
use crate::auth::{constant_time_eq, Member, Staff};
use crate::credits;
use crate::error::{is_unique_violation, AppError};
use crate::models::Channel;
use crate::mpesa::{normalize_kenyan_phone, parse_callback, StkCallback, StkStatus};
use crate::permissions::{perm, staff_perm};
use crate::security::ClientIp;
use crate::worker::sleep_or_stop;
use crate::AppState;

/// Largest number of credits in one purchase (stops typos like 10,000,000,000).
const MAX_CREDITS_PER_TOPUP: i64 = 10_000_000;
/// A second PIN prompt to the same number for the same amount within this
/// time is refused: it's almost always a double-click, and customers who get
/// two prompts sometimes pay both.
const DUPLICATE_PROMPT_WINDOW_SECONDS: i32 = 60;

/// What a purchase costs, in whole shillings, rounded UP (M-Pesa has no cents).
pub fn price_kes(price_cents_per_credit: i64, credits: i64) -> i64 {
    crate::pricing::amount_kes(price_cents_per_credit, credits)
}

// ---------------------------------------------------------------------------
// POST /v1/topups/mpesa
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StartTopUpRequest {
    channel: Channel,
    credits: i64,
    /// The Safaricom number that will pay, e.g. 0712345678.
    phone: String,
}

pub async fn start_mpesa_topup(
    State(state): State<AppState>,
    member: Member<perm::TopUpsCreate>,
    headers: HeaderMap,
    Json(req): Json<StartTopUpRequest>,
) -> Result<(StatusCode, Json<Value>), AppError> {
    if !state.mpesa.is_enabled() {
        return Err(AppError::BadRequest(
            "M-Pesa top-ups are not available right now".into(),
        ));
    }
    let idempotency_key = super::idempotency_key(&headers)?;

    // Same Idempotency-Key as before? Return that payment; send no new prompt.
    if let Some(key) = &idempotency_key {
        let existing: Option<(Uuid, String, i64)> = sqlx::query_as(
            "SELECT id, status, amount_kes FROM mpesa_payments WHERE client_id = $1 AND idempotency_key = $2",
        )
        .bind(member.client_id)
        .bind(key)
        .fetch_optional(&state.db)
        .await?;
        if let Some((payment_id, status, amount_kes)) = existing {
            return Ok((
                StatusCode::OK,
                Json(
                    json!({ "payment_id": payment_id, "status": status, "amount_kes": amount_kes, "duplicate": true }),
                ),
            ));
        }
    }

    if req.credits <= 0 || req.credits > MAX_CREDITS_PER_TOPUP {
        return Err(AppError::BadRequest(format!(
            "credits must be between 1 and {MAX_CREDITS_PER_TOPUP}"
        )));
    }
    let phone = normalize_kenyan_phone(&req.phone).ok_or_else(|| {
        AppError::BadRequest("phone must be a Safaricom number, like 0712345678".into())
    })?;

    let config = &state.config;
    // Negotiated price, else the volume tier for this many credits, else the default.
    let quote = crate::pricing::quote(
        &state.db,
        config,
        member.client_id,
        req.channel,
        req.credits,
    )
    .await?;
    let amount_kes = quote.amount_kes;
    if amount_kes < config.min_topup_kes || amount_kes > config.max_topup_kes {
        return Err(AppError::BadRequest(format!(
            "a top-up must cost between KES {} and KES {} (this one is KES {amount_kes})",
            config.min_topup_kes, config.max_topup_kes
        )));
    }

    // Double-click guard + record the payment, as ONE atomic step.
    //
    // Why a lock? Two clicks arriving at the same instant would both run the
    // "is there a recent prompt?" check, both see "no", and both insert —
    // two PIN prompts. A transaction-scoped ADVISORY LOCK on
    // (company, phone, amount) makes the second request wait until the first
    // has committed its row; then its check sees that row and refuses.
    // The lock is released automatically at COMMIT/ROLLBACK.
    let mut tx = state.db.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("mpesa:{}:{phone}:{amount_kes}", member.client_id))
        .execute(&mut *tx)
        .await?;
    let recent: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM mpesa_payments
                        WHERE client_id = $1 AND phone = $2 AND amount_kes = $3 AND status = 'pending'
                          AND created_at > now() - make_interval(secs => $4))",
    )
    .bind(member.client_id)
    .bind(&phone)
    .bind(amount_kes)
    .bind(DUPLICATE_PROMPT_WINDOW_SECONDS as f64)
    .fetch_one(&mut *tx)
    .await?;
    if recent {
        return Err(AppError::Conflict(
            "a payment prompt for this amount was just sent to this number — complete it, or wait a minute".into(),
        ));
    }

    // 1. Record the payment BEFORE asking Safaricom, so nothing can be paid
    //    without us knowing about it.
    let payment_id: Uuid = sqlx::query_scalar(
        "INSERT INTO mpesa_payments (client_id, initiated_by, channel, credits, amount_kes, phone, idempotency_key)
         VALUES ($1, $2, $3, $4, $5, $6, $7) RETURNING id",
    )
    .bind(member.client_id)
    .bind(member.user().map(|(id, _)| id))
    .bind(req.channel.as_str())
    .bind(req.credits)
    .bind(amount_kes)
    .bind(&phone)
    .bind(&idempotency_key)
    .fetch_one(&mut *tx)
    .await
    .map_err(|err| {
        if is_unique_violation(&err) {
            AppError::Conflict("a request with this Idempotency-Key is already being processed".into())
        } else {
            err.into()
        }
    })?;
    // Commit BEFORE calling Safaricom: never hold a lock or a transaction
    // open across a slow network call.
    tx.commit().await?;

    // 2. Ask Safaricom to show the PIN prompt.
    let description = match req.channel {
        Channel::Sms => "SMS credits",
        Channel::Email => "Email credits",
        Channel::Whatsapp => "WhatsApp credits",
    };
    let message = match state.mpesa.stk_push(&phone, amount_kes, description).await {
        Ok(accepted) => {
            sqlx::query("UPDATE mpesa_payments SET merchant_request_id = $2, checkout_request_id = $3 WHERE id = $1")
                .bind(payment_id)
                .bind(&accepted.merchant_request_id)
                .bind(&accepted.checkout_request_id)
                .execute(&state.db)
                .await?;
            "Enter your M-Pesa PIN on your phone to finish. Credits are added as soon as M-Pesa confirms."
        }
        Err(err) if err.uncertain => {
            // The prompt may have gone out. Keep the payment open: if its
            // callback arrives we match it; otherwise staff review it after 24 hours.
            tracing::warn!("STK push for payment {payment_id} outcome unknown: {err}");
            sqlx::query("UPDATE mpesa_payments SET result_code = 'push_uncertain', result_desc = $2 WHERE id = $1")
                .bind(payment_id)
                .bind(err.message.chars().take(300).collect::<String>())
                .execute(&state.db)
                .await?;
            "We couldn't confirm the payment prompt was sent. If it appeared and you paid, your credits will be added automatically. If it didn't appear, wait a minute and try again."
        }
        Err(err) => {
            tracing::warn!("STK push for payment {payment_id} refused: {err}");
            mark_failed(&state, payment_id, "push_failed", &err.message).await?;
            // Safaricom's exact error stays in our logs, not in the reply.
            return Err(AppError::BadRequest(
                "M-Pesa couldn't start the payment. Check the number and try again.".into(),
            ));
        }
    };

    audit::record(
        &state.db,
        member.audit_actor(),
        Some(member.client_id),
        "topup.mpesa_started",
        json!({ "payment_id": payment_id, "channel": req.channel.as_str(), "credits": req.credits, "amount_kes": amount_kes }),
    )
    .await?;

    Ok((
        StatusCode::ACCEPTED,
        Json(json!({
            "payment_id": payment_id,
            "status": "pending",
            "channel": req.channel,
            "credits": req.credits,
            "amount_kes": amount_kes,
            "message": message,
        })),
    ))
}

// ---------------------------------------------------------------------------
// GET /v1/topups/mpesa and /v1/topups/mpesa/{id}
// ---------------------------------------------------------------------------

#[derive(Serialize, sqlx::FromRow)]
pub struct PaymentView {
    id: Uuid,
    channel: String,
    credits: i64,
    amount_kes: i64,
    phone: String,
    status: String,
    result_desc: Option<String>,
    receipt_number: Option<String>,
    created_at: Timestamp,
    completed_at: Option<Timestamp>,
}

const PAYMENT_COLUMNS: &str =
    "id, channel, credits, amount_kes, phone, status, result_desc, receipt_number, created_at, completed_at";

pub(crate) async fn list_mpesa_topups(
    State(state): State<AppState>,
    member: Member<perm::TopUpsCreate>,
    Query(params): Query<ListParams>,
) -> Result<Json<Vec<PaymentView>>, AppError> {
    let sql = format!(
        "SELECT {PAYMENT_COLUMNS} FROM mpesa_payments WHERE client_id = $1 ORDER BY created_at DESC LIMIT $2"
    );
    let rows = sqlx::query_as::<_, PaymentView>(&sql)
        .bind(member.client_id)
        .bind(params.limit())
        .fetch_all(&state.db)
        .await?;
    Ok(Json(rows))
}

pub async fn get_mpesa_topup(
    State(state): State<AppState>,
    member: Member<perm::TopUpsCreate>,
    Path(id): Path<Uuid>,
) -> Result<Json<PaymentView>, AppError> {
    let sql =
        format!("SELECT {PAYMENT_COLUMNS} FROM mpesa_payments WHERE id = $1 AND client_id = $2");
    let row = sqlx::query_as::<_, PaymentView>(&sql)
        .bind(id)
        .bind(member.client_id)
        .fetch_optional(&state.db)
        .await?
        .ok_or_else(|| AppError::NotFound("payment not found".into()))?;
    Ok(Json(row))
}

// ---------------------------------------------------------------------------
// POST /webhooks/mpesa/{secret} — Safaricom's callback
// ---------------------------------------------------------------------------

pub async fn mpesa_callback(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    Path(secret): Path<String>,
    body: Bytes,
) -> Result<Json<Value>, AppError> {
    let limiter = &state.security.failed_auth_limiter;
    if !limiter.has_tokens(&ip) {
        return Err(AppError::TooManyRequests);
    }
    let expected = state.config.mpesa_callback_secret.as_bytes();
    if expected.is_empty() || !constant_time_eq(secret.as_bytes(), expected) {
        limiter.check(&ip);
        tracing::warn!("M-Pesa callback with a wrong secret from {ip}");
        // Same answer as any unknown URL: don't confirm the endpoint exists.
        return Err(AppError::NotFound("not found".into()));
    }

    // Whatever happens next, Safaricom gets "Accepted"; our decision doesn't
    // depend on this request anyway.
    let accepted = Json(json!({ "ResultCode": 0, "ResultDesc": "Accepted" }));

    let raw: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let Some(callback) = parse_callback(&raw) else {
        log_callback(&state, None, None, "unreadable", &raw).await;
        return Ok(accepted);
    };

    let outcome = match handle_callback(&state, &callback).await {
        Ok((payment_id, outcome)) => {
            log_callback(
                &state,
                Some(&callback.checkout_request_id),
                payment_id,
                outcome,
                &raw,
            )
            .await;
            return Ok(accepted);
        }
        Err(err) => {
            // The reconciler will try again shortly.
            tracing::error!(
                "M-Pesa callback {} not processed: {err:?}",
                callback.checkout_request_id
            );
            "error"
        }
    };
    log_callback(
        &state,
        Some(&callback.checkout_request_id),
        None,
        outcome,
        &raw,
    )
    .await;
    Ok(accepted)
}

/// Works out what a callback refers to and acts on it.
/// Returns the matched payment (if any) and a short outcome for the log.
async fn handle_callback(
    state: &AppState,
    cb: &StkCallback,
) -> Result<(Option<Uuid>, &'static str), AppError> {
    let payment: Option<(Uuid, i64, String)> = sqlx::query_as(
        "SELECT id, amount_kes, status FROM mpesa_payments WHERE checkout_request_id = $1",
    )
    .bind(&cb.checkout_request_id)
    .fetch_optional(&state.db)
    .await?;

    let Some((payment_id, amount_kes, status)) = payment else {
        // We never got this id back from Safaricom: probably a PIN prompt whose
        // reply was lost. Try to find the payment it belongs to.
        return match_lost_prompt(state, cb).await;
    };

    // The receipt number is only trusted if the callback's amount matches ours.
    let receipt = if cb.amount == Some(amount_kes) {
        cb.receipt_number.clone()
    } else {
        None
    };

    match status.as_str() {
        "pending" => {
            let result = check_and_settle(
                state,
                payment_id,
                &cb.checkout_request_id,
                receipt.as_deref(),
            )
            .await?;
            Ok((Some(payment_id), result))
        }
        "succeeded" => {
            // A late callback can still fill in a receipt number we didn't have.
            if let Some(receipt) = receipt {
                let _ = sqlx::query(
                    "UPDATE mpesa_payments SET receipt_number = $2 WHERE id = $1 AND receipt_number IS NULL",
                )
                .bind(payment_id)
                .bind(receipt)
                .execute(&state.db)
                .await; // a clash with another row's receipt is ignored: it's display-only
            }
            Ok((Some(payment_id), "duplicate"))
        }
        _ => Ok((Some(payment_id), "already_closed")),
    }
}

/// A callback for an id we don't know. If Safaricom confirms that payment
/// succeeded, attach it to OUR open payment whose prompt may have been lost:
/// same phone, same amount, prompt outcome unknown, started in the last 30 min.
async fn match_lost_prompt(
    state: &AppState,
    cb: &StkCallback,
) -> Result<(Option<Uuid>, &'static str), AppError> {
    let (Some(phone), Some(amount)) = (cb.phone.as_deref(), cb.amount) else {
        return Ok((None, "unmatched"));
    };
    let status = state
        .mpesa
        .stk_query(&cb.checkout_request_id)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    if status != StkStatus::Succeeded {
        return Ok((None, "unmatched"));
    }

    // Credits are only attached AUTOMATICALLY when exactly ONE open payment
    // fits. Phone + amount is not an identity: two companies (or two of one
    // company's top-ups) can share a phone number and an amount. Guessing
    // "the oldest one" could credit the wrong customer, so ambiguity goes to
    // a person instead.
    let mut tx = state.db.begin().await?;
    let candidates: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM mpesa_payments
         WHERE checkout_request_id IS NULL AND status = 'pending'
           AND result_code = 'push_uncertain'
           AND phone = $1 AND amount_kes = $2
           AND created_at > now() - interval '30 minutes'
         ORDER BY created_at
         FOR UPDATE",
    )
    .bind(phone)
    .bind(amount)
    .fetch_all(&mut *tx)
    .await?;

    match candidates.as_slice() {
        [payment_id] => {
            let payment_id = *payment_id;
            sqlx::query("UPDATE mpesa_payments SET checkout_request_id = $2 WHERE id = $1")
                .bind(payment_id)
                .bind(&cb.checkout_request_id)
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
            settle_success(
                state,
                payment_id,
                cb.receipt_number.as_deref(),
                Actor::System,
                None,
                None,
            )
            .await?;
            Ok((Some(payment_id), "settled_lost_prompt"))
        }
        [] => {
            tx.rollback().await?;
            // Money moved but we can't tell for what: the callback log keeps
            // the details for staff to investigate.
            tracing::error!(
                "M-Pesa payment {} succeeded but matches no open top-up",
                cb.checkout_request_id
            );
            Ok((None, "paid_unmatched"))
        }
        several => {
            // Several fit. Send ALL of them to staff review, with the
            // Safaricom id in the note so staff can find the money.
            let reason = format!(
                "A payment succeeded (M-Pesa id {}) that fits {} open top-ups with the same phone and amount; check the M-Pesa statement to decide which one it was",
                cb.checkout_request_id,
                several.len()
            );
            sqlx::query(
                "UPDATE mpesa_payments SET status = 'needs_review', result_desc = $2
                 WHERE id = ANY($1) AND status = 'pending'",
            )
            .bind(several)
            .bind(reason.chars().take(300).collect::<String>())
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            tracing::error!(
                "M-Pesa payment {} is ambiguous: {} candidate top-ups sent to review",
                cb.checkout_request_id,
                several.len()
            );
            Ok((None, "paid_ambiguous"))
        }
    }
}

async fn log_callback(
    state: &AppState,
    checkout: Option<&str>,
    payment_id: Option<Uuid>,
    outcome: &str,
    body: &Value,
) {
    let result = sqlx::query(
        "INSERT INTO mpesa_callback_log (checkout_request_id, matched_payment_id, outcome, body) VALUES ($1, $2, $3, $4)",
    )
    .bind(checkout)
    .bind(payment_id)
    .bind(outcome)
    .bind(body)
    .execute(&state.db)
    .await;
    if let Err(err) = result {
        tracing::warn!("couldn't log M-Pesa callback: {err}");
    }
}

// ---------------------------------------------------------------------------
// Settlement — shared by the callback, the reconciler and staff
// ---------------------------------------------------------------------------

/// Asks Safaricom for the payment's real status and acts on it.
/// Works for `pending` AND `needs_review` payments: if Safaricom gives a
/// final answer late, that answer wins over waiting for a person.
async fn check_and_settle(
    state: &AppState,
    payment_id: Uuid,
    checkout_request_id: &str,
    receipt: Option<&str>,
) -> Result<&'static str, AppError> {
    let status = state
        .mpesa
        .stk_query(checkout_request_id)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    Ok(match &status {
        StkStatus::Succeeded => {
            settle_success(state, payment_id, receipt, Actor::System, None, None).await?;
            "settled"
        }
        StkStatus::Failed { code, description } => {
            mark_failed(state, payment_id, code, description).await?;
            "failed"
        }
        StkStatus::Pending => "pending",
    })
}

/// Marks the payment paid AND adds the credits, in one transaction.
/// `WHERE status IN (...)` makes it safe to call twice: the second call
/// finds nothing to update and adds nothing.
///
/// `expected_proposal` is used by the second person in a two-person
/// approval: the payment is only settled if the proposal they looked at is
/// STILL the one on the row (same proposer, same receipt). If someone changed
/// the proposal in between, nothing happens.
async fn settle_success(
    state: &AppState,
    payment_id: Uuid,
    receipt: Option<&str>,
    actor: Actor,
    resolution: Option<(Uuid, &str)>,
    expected_proposal: Option<(Uuid, &str)>,
) -> Result<bool, AppError> {
    let mut tx = state.db.begin().await?;
    let row: Option<(Uuid, String, i64, i64, String)> = sqlx::query_as(
        "UPDATE mpesa_payments
         SET status = 'succeeded', result_code = '0', result_desc = 'Paid',
             receipt_number = COALESCE($2, receipt_number), completed_at = now(),
             resolved_by = $3, resolution_note = $4
         WHERE id = $1 AND status IN ('pending', 'needs_review')
           AND ($5::uuid IS NULL OR (review_proposed_by = $5 AND review_proposed_receipt = $6))
         RETURNING client_id, channel, credits, amount_kes, COALESCE(checkout_request_id, id::text)",
    )
    .bind(payment_id)
    .bind(receipt)
    .bind(resolution.map(|(staff, _)| staff))
    .bind(resolution.map(|(_, note)| note))
    .bind(expected_proposal.map(|(by, _)| by))
    .bind(expected_proposal.map(|(_, receipt)| receipt))
    .fetch_optional(&mut *tx)
    .await
    .map_err(|err| {
        if is_unique_violation(&err) {
            AppError::Conflict("that receipt number is already recorded on another payment".into())
        } else {
            err.into()
        }
    })?;
    let Some((client_id, channel, credits, amount_kes, reference)) = row else {
        return Ok(false); // already settled or closed (or the proposal changed)
    };
    let channel = Channel::parse(&channel)
        .ok_or_else(|| AppError::Internal(format!("bad channel {channel}")))?;

    // The payment's id is the ledger reference: unique, so it can only be credited once.
    credits::top_up_in_tx(
        &mut tx,
        client_id,
        channel,
        credits,
        amount_kes * 100,
        &format!("mpesa:{reference}"),
        actor,
    )
    .await?;
    sqlx::query("INSERT INTO notifications (client_id, kind, message) VALUES ($1, 'payment', $2)")
        .bind(client_id)
        .bind(format!(
            "Payment received: KES {amount_kes} by M-Pesa{}. {credits} {} credits were added.",
            receipt
                .map(|r| format!(" (receipt {r})"))
                .unwrap_or_default(),
            match channel {
                Channel::Sms => "SMS",
                Channel::Email => "email",
                Channel::Whatsapp => "WhatsApp",
            },
        ))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    tracing::info!(
        "M-Pesa payment {payment_id} settled: {credits} {} credits",
        channel.as_str()
    );
    Ok(true)
}

/// Closes a payment as failed. Only for outcomes KNOWN to be final (a
/// Safaricom answer from FINAL_FAILURE_CODES), so it may also close a
/// payment that was waiting for review.
async fn mark_failed(
    state: &AppState,
    payment_id: Uuid,
    code: &str,
    description: &str,
) -> Result<(), AppError> {
    sqlx::query(
        "UPDATE mpesa_payments SET status = 'failed', result_code = $2, result_desc = $3, completed_at = now()
         WHERE id = $1 AND status IN ('pending', 'needs_review')",
    )
    .bind(payment_id)
    .bind(code)
    .bind(description.chars().take(300).collect::<String>())
    .execute(&state.db)
    .await?;
    Ok(())
}

async fn mark_needs_review(
    state: &AppState,
    payment_id: Uuid,
    reason: &str,
) -> Result<(), AppError> {
    let updated = sqlx::query(
        "UPDATE mpesa_payments SET status = 'needs_review', result_desc = $2 WHERE id = $1 AND status = 'pending'",
    )
    .bind(payment_id)
    .bind(reason)
    .execute(&state.db)
    .await?;
    if updated.rows_affected() == 1 {
        tracing::warn!("M-Pesa payment {payment_id} needs staff review: {reason}");
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Reconciler: callbacks sometimes never arrive. Every 30 seconds, ask
// Safaricom about payments still open after 90 seconds.
// ---------------------------------------------------------------------------

pub async fn run_reconciler(state: AppState, mut stop: watch::Receiver<bool>) {
    if !state.mpesa.is_enabled() {
        return;
    }
    tracing::info!("M-Pesa reconciler started");
    let mut passes: u64 = 0;
    loop {
        if *stop.borrow() {
            break;
        }
        if let Err(err) = reconcile_once(&state).await {
            tracing::error!("M-Pesa reconciliation failed: {err:?}");
        }
        // About once an hour (120 passes x 30 s), blank out old callback bodies.
        if passes % 120 == 0 {
            match redact_old_callbacks(&state).await {
                Ok(0) => {}
                Ok(n) => tracing::info!("redacted {n} old M-Pesa callback bodies"),
                Err(err) => tracing::error!("callback retention failed: {err:?}"),
            }
        }
        passes += 1;
        sleep_or_stop(&mut stop, Duration::from_secs(30)).await;
    }
}

/// One pass. Public so the tests can run it. Returns how many were checked.
pub async fn reconcile_once(state: &AppState) -> Result<usize, AppError> {
    // Open payments with no Safaricom id that are a day old: nobody can tell
    // automatically whether the customer paid. Staff decide.
    let lost: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM mpesa_payments
         WHERE status = 'pending' AND checkout_request_id IS NULL AND created_at < now() - interval '24 hours'",
    )
    .fetch_all(&state.db)
    .await?;
    for payment_id in lost {
        mark_needs_review(
            state,
            payment_id,
            "Prompt outcome unknown and no callback within 24 hours",
        )
        .await?;
    }

    let due: Vec<(Uuid, String, bool)> = sqlx::query_as(
        "SELECT id, checkout_request_id, created_at < now() - interval '24 hours' AS expired
         FROM mpesa_payments
         WHERE status = 'pending' AND checkout_request_id IS NOT NULL
           AND created_at < now() - interval '90 seconds'
         ORDER BY created_at LIMIT 100",
    )
    .fetch_all(&state.db)
    .await?;

    for (payment_id, checkout_request_id, expired) in &due {
        match check_and_settle(state, *payment_id, checkout_request_id, None).await {
            // Still unknown after a day: not failed — reviewed by a person.
            Ok("pending") | Err(_) if *expired => {
                mark_needs_review(
                    state,
                    *payment_id,
                    "M-Pesa gave no final answer within 24 hours",
                )
                .await?;
            }
            Ok(_) => {}
            Err(err) => tracing::warn!("couldn't check payment {payment_id}: {err:?}"),
        }
    }

    // Payments waiting for staff are STILL asked about for 7 days: Safaricom
    // sometimes answers late, and its answer is better than a person's guess.
    // The least-recently-created first, a few per pass, so this never crowds
    // out the fresh payments above.
    let in_review: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT id, checkout_request_id FROM mpesa_payments
         WHERE status = 'needs_review' AND checkout_request_id IS NOT NULL
           AND created_at > now() - interval '7 days'
         ORDER BY created_at LIMIT 50",
    )
    .fetch_all(&state.db)
    .await?;
    for (payment_id, checkout_request_id) in &in_review {
        if let Err(err) = check_and_settle(state, *payment_id, checkout_request_id, None).await {
            tracing::warn!("couldn't re-check payment {payment_id} in review: {err:?}");
        }
    }
    Ok(due.len() + in_review.len())
}

/// Callback bodies contain the customer's phone number and name. After
/// CALLBACK_LOG_RETENTION_DAYS they are replaced by a placeholder; the row
/// (time, Safaricom id, outcome, matched payment) stays for the audit trail.
/// Public so the tests can run it. Returns how many bodies were redacted.
pub async fn redact_old_callbacks(state: &AppState) -> Result<u64, AppError> {
    let result = sqlx::query(
        "UPDATE mpesa_callback_log SET body = '{\"redacted\": true}'::jsonb, redacted = TRUE
         WHERE NOT redacted AND received_at < now() - make_interval(days => $1)",
    )
    .bind(state.config.callback_log_retention_days as i32)
    .execute(&state.db)
    .await?;
    Ok(result.rows_affected())
}

// ---------------------------------------------------------------------------
// Staff review
//
// Only payments in `needs_review` can be resolved by hand. A `pending`
// payment is still being worked out automatically; a person settling it
// would race the callback and the reconciler.
//
// TWO-PERSON RULE (REQUIRE_TWO_PERSON_APPROVAL=true, the default): marking a
// payment "paid" adds credits — money — on a person's word alone. So one
// staff member PROPOSES (with the receipt number from the M-Pesa statement)
// and a DIFFERENT staff member APPROVES. This is the "maker-checker" control
// used by banks and ERP systems: one person alone can't create credit.
// Marking "failed" adds nothing, so one person may do it.
// ---------------------------------------------------------------------------

#[derive(Serialize, sqlx::FromRow)]
pub struct ReviewView {
    id: Uuid,
    client_id: Uuid,
    channel: String,
    credits: i64,
    amount_kes: i64,
    phone: String,
    checkout_request_id: Option<String>,
    result_code: Option<String>,
    result_desc: Option<String>,
    created_at: Timestamp,
    review_proposed_by: Option<Uuid>,
    review_proposed_receipt: Option<String>,
    review_proposed_note: Option<String>,
    review_proposed_at: Option<Timestamp>,
}

pub(crate) async fn list_payments_for_review(
    State(state): State<AppState>,
    _staff: Staff<staff_perm::RecordTopUps>,
    Query(params): Query<ListParams>,
) -> Result<Json<Vec<ReviewView>>, AppError> {
    let rows = sqlx::query_as::<_, ReviewView>(
        "SELECT id, client_id, channel, credits, amount_kes, phone, checkout_request_id, result_code, result_desc,
                created_at, review_proposed_by, review_proposed_receipt, review_proposed_note, review_proposed_at
         FROM mpesa_payments WHERE status = 'needs_review' ORDER BY created_at LIMIT $1",
    )
    .bind(params.limit())
    .fetch_all(&state.db)
    .await?;
    Ok(Json(rows))
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReviewOutcome {
    Paid,
    Failed,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResolveRequest {
    outcome: ReviewOutcome,
    /// Required for "paid": the M-Pesa receipt found in the M-Pesa statement.
    receipt_number: Option<String>,
    /// Why — kept on the payment and in the audit log.
    note: String,
}

fn valid_note(note: &str) -> Result<&str, AppError> {
    let note = note.trim();
    if note.is_empty() || note.chars().count() > 500 {
        return Err(AppError::BadRequest(
            "note must be 1-500 characters: say what you checked".into(),
        ));
    }
    Ok(note)
}

fn valid_receipt(receipt: Option<&str>) -> Result<&str, AppError> {
    receipt
        .map(str::trim)
        .filter(|r| !r.is_empty() && r.len() <= 20 && r.chars().all(|c| c.is_ascii_alphanumeric()))
        .ok_or_else(|| {
            AppError::BadRequest(
                "a valid receipt_number from the M-Pesa statement is required".into(),
            )
        })
}

/// Loads a payment that is waiting for review; 404 if missing, 409 if it is
/// not (or no longer) in review.
async fn payment_in_review(state: &AppState, payment_id: Uuid) -> Result<Uuid, AppError> {
    let row: Option<(Uuid, String)> =
        sqlx::query_as("SELECT client_id, status FROM mpesa_payments WHERE id = $1")
            .bind(payment_id)
            .fetch_optional(&state.db)
            .await?;
    match row {
        None => Err(AppError::NotFound("payment not found".into())),
        Some((client_id, status)) if status == "needs_review" => Ok(client_id),
        Some(_) => Err(AppError::Conflict(
            "only payments waiting for review can be resolved by hand".into(),
        )),
    }
}

pub async fn resolve_payment(
    State(state): State<AppState>,
    staff: Staff<staff_perm::RecordTopUps>,
    Path(payment_id): Path<Uuid>,
    Json(req): Json<ResolveRequest>,
) -> Result<(StatusCode, Json<Value>), AppError> {
    let note = valid_note(&req.note)?;
    let client_id = payment_in_review(&state, payment_id).await?;

    match req.outcome {
        ReviewOutcome::Paid => {
            let receipt = valid_receipt(req.receipt_number.as_deref())?;
            let receipt_taken: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM mpesa_payments WHERE receipt_number = $1)",
            )
            .bind(receipt)
            .fetch_one(&state.db)
            .await?;
            if receipt_taken {
                return Err(AppError::Conflict(
                    "that receipt number is already recorded on another payment".into(),
                ));
            }

            if state.config.require_two_person_approval {
                // Step 1 of 2: record the proposal. No credits yet.
                let updated = sqlx::query(
                    "UPDATE mpesa_payments
                     SET review_proposed_by = $2, review_proposed_receipt = $3,
                         review_proposed_note = $4, review_proposed_at = now()
                     WHERE id = $1 AND status = 'needs_review'",
                )
                .bind(payment_id)
                .bind(staff.id)
                .bind(receipt)
                .bind(note)
                .execute(&state.db)
                .await?;
                if updated.rows_affected() != 1 {
                    return Err(AppError::Conflict(
                        "this payment was resolved meanwhile".into(),
                    ));
                }
                audit::record(
                    &state.db,
                    staff.audit_actor(),
                    Some(client_id),
                    "topup.mpesa_review_proposed",
                    json!({ "payment_id": payment_id, "receipt_number": receipt, "note": note }),
                )
                .await?;
                return Ok((
                    StatusCode::ACCEPTED,
                    Json(json!({
                        "resolved": false,
                        "awaiting_approval": true,
                        "message": "Proposed. A different staff member must approve it at POST /admin/payments/{id}/approve.",
                    })),
                ));
            }

            if !settle_success(
                &state,
                payment_id,
                Some(receipt),
                staff.audit_actor(),
                Some((staff.id, note)),
                None,
            )
            .await?
            {
                return Err(AppError::Conflict(
                    "this payment was resolved meanwhile".into(),
                ));
            }
        }
        ReviewOutcome::Failed => {
            let updated = sqlx::query(
                "UPDATE mpesa_payments
                 SET status = 'failed', result_code = 'staff_review', result_desc = 'Closed by staff after review',
                     completed_at = now(), resolved_by = $2, resolution_note = $3
                 WHERE id = $1 AND status = 'needs_review'",
            )
            .bind(payment_id)
            .bind(staff.id)
            .bind(note)
            .execute(&state.db)
            .await?;
            if updated.rows_affected() != 1 {
                return Err(AppError::Conflict(
                    "this payment was resolved meanwhile".into(),
                ));
            }
        }
    }

    audit::record(
        &state.db,
        staff.audit_actor(),
        Some(client_id),
        "topup.mpesa_resolved",
        json!({
            "payment_id": payment_id,
            "outcome": match req.outcome { ReviewOutcome::Paid => "paid", ReviewOutcome::Failed => "failed" },
            "receipt_number": req.receipt_number,
            "note": note,
        }),
    )
    .await?;
    Ok((StatusCode::OK, Json(json!({ "resolved": true }))))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApproveRequest {
    note: String,
}

/// Step 2 of 2: a DIFFERENT staff member approves a "paid" proposal.
pub async fn approve_payment(
    State(state): State<AppState>,
    staff: Staff<staff_perm::RecordTopUps>,
    Path(payment_id): Path<Uuid>,
    Json(req): Json<ApproveRequest>,
) -> Result<Json<Value>, AppError> {
    let note = valid_note(&req.note)?;
    let client_id = payment_in_review(&state, payment_id).await?;

    let proposal: (Option<Uuid>, Option<String>) = sqlx::query_as(
        "SELECT review_proposed_by, review_proposed_receipt FROM mpesa_payments WHERE id = $1",
    )
    .bind(payment_id)
    .fetch_one(&state.db)
    .await?;
    let (Some(proposed_by), Some(receipt)) = proposal else {
        return Err(AppError::Conflict(
            "nobody has proposed marking this payment paid yet".into(),
        ));
    };
    if proposed_by == staff.id {
        return Err(AppError::Forbidden(
            "a different staff member must approve your proposal".into(),
        ));
    }

    let combined_note = format!("approved: {note}");
    let settled = settle_success(
        &state,
        payment_id,
        Some(receipt.as_str()),
        staff.audit_actor(),
        Some((staff.id, combined_note.as_str())),
        Some((proposed_by, receipt.as_str())),
    )
    .await?;
    if !settled {
        return Err(AppError::Conflict(
            "the payment or its proposal changed meanwhile — reload and check again".into(),
        ));
    }
    audit::record(
        &state.db,
        staff.audit_actor(),
        Some(client_id),
        "topup.mpesa_review_approved",
        json!({ "payment_id": payment_id, "proposed_by": proposed_by, "receipt_number": receipt, "note": note }),
    )
    .await?;
    Ok(Json(json!({ "resolved": true })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prices_round_up_to_whole_shillings() {
        assert_eq!(price_kes(80, 1000), 800); // 1,000 SMS at KES 0.80
        assert_eq!(price_kes(80, 1), 1); // 0.80 -> 1
        assert_eq!(price_kes(5, 1000), 50); // 1,000 emails at KES 0.05
        assert_eq!(price_kes(5, 1001), 51);
    }
}
