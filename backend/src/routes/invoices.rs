//! Postpaid billing: credit limits and monthly invoices.
//!
//! A POSTPAID company may send until its balance reaches minus its credit
//! limit. On the 1st of each month (Kenyan time) it gets an invoice for the
//! credits it used last month (sent minus refunded), priced like a purchase
//! of that many credits (negotiated price, else tier, else default). When
//! staff record the payment, the credits it used are added back, so its
//! balance returns towards zero and the ledger shows the money received.
//!
//! Company: GET  /v1/invoices, GET /v1/invoices/{id}
//! Staff:   PUT  /admin/clients/{id}/billing       prepaid/postpaid, limits, terms
//!          GET  /admin/invoices?status=issued
//!          POST /admin/invoices/{id}/mark-paid    { "reference", "note" }
//!          POST /admin/invoices/{id}/void         { "note" }

use axum::extract::{Path, Query, State};
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use time::Date;
use uuid::Uuid;

use crate::audit::{self, Actor};
use crate::auth::{Member, Staff};
use crate::credits;
use crate::error::AppError;
use crate::models::Channel;
use crate::permissions::{perm, staff_perm};
use crate::pricing;
use crate::timestamp::Timestamp;
use crate::AppState;

const MAX_CREDIT_LIMIT: i64 = 100_000_000;

#[derive(Serialize, sqlx::FromRow)]
pub struct InvoiceView {
    id: Uuid,
    number: String,
    client_id: Uuid,
    /// "2026-10-01": the first day billed (Kenyan time).
    period_start: String,
    /// The day after the last day billed.
    period_end: String,
    sms_credits: i64,
    sms_price_cents: i32,
    email_credits: i64,
    email_price_cents: i32,
    amount_kes: i64,
    status: String,
    issued_at: Timestamp,
    due_at: Timestamp,
    paid_at: Option<Timestamp>,
    payment_reference: Option<String>,
    overdue: bool,
}

const INVOICE_COLUMNS: &str = "id, number, client_id, period_start::text AS period_start,
     period_end::text AS period_end, sms_credits, sms_price_cents,
     email_credits, email_price_cents, amount_kes, status, issued_at, due_at, paid_at, payment_reference,
     (status = 'issued' AND due_at < now()) AS overdue";

// ---------------------------------------------------------------------------
// Company side
// ---------------------------------------------------------------------------

pub async fn list_invoices(
    client: Member<perm::TransactionsRead>,
    State(state): State<AppState>,
) -> Result<Json<Vec<InvoiceView>>, AppError> {
    let sql = format!(
        "SELECT {INVOICE_COLUMNS} FROM invoices WHERE client_id = $1 AND status <> 'void'
         ORDER BY period_start DESC LIMIT 36"
    );
    let rows = sqlx::query_as::<_, InvoiceView>(&sql)
        .bind(client.client_id)
        .fetch_all(&state.db)
        .await?;
    Ok(Json(rows))
}

pub async fn get_invoice(
    client: Member<perm::TransactionsRead>,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<InvoiceView>, AppError> {
    let sql = format!("SELECT {INVOICE_COLUMNS} FROM invoices WHERE id = $1 AND client_id = $2");
    let row = sqlx::query_as::<_, InvoiceView>(&sql)
        .bind(id)
        .bind(client.client_id)
        .fetch_optional(&state.db)
        .await?
        .ok_or_else(|| AppError::NotFound("invoice not found".into()))?;
    Ok(Json(row))
}

// ---------------------------------------------------------------------------
// Staff: billing settings
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BillingSettings {
    /// "prepaid" or "postpaid".
    mode: String,
    #[serde(default)]
    sms_credit_limit: i64,
    #[serde(default)]
    email_credit_limit: i64,
    payment_terms_days: Option<i32>,
}

pub async fn set_billing(
    staff: Staff<staff_perm::ManagePricing>,
    State(state): State<AppState>,
    Path(client_id): Path<Uuid>,
    Json(req): Json<BillingSettings>,
) -> Result<Json<Value>, AppError> {
    let (sms_limit, email_limit) = match req.mode.as_str() {
        // Prepaid means no credit at all.
        "prepaid" => (0, 0),
        "postpaid" => (req.sms_credit_limit, req.email_credit_limit),
        _ => {
            return Err(AppError::BadRequest(
                "mode must be prepaid or postpaid".into(),
            ))
        }
    };
    if !(0..=MAX_CREDIT_LIMIT).contains(&sms_limit)
        || !(0..=MAX_CREDIT_LIMIT).contains(&email_limit)
    {
        return Err(AppError::BadRequest(format!(
            "credit limits must be 0 to {MAX_CREDIT_LIMIT} credits"
        )));
    }
    let terms = req.payment_terms_days.unwrap_or(14);
    if !(0..=90).contains(&terms) {
        return Err(AppError::BadRequest(
            "payment_terms_days must be 0 to 90".into(),
        ));
    }

    let mut tx = state.db.begin().await?;
    let updated = sqlx::query(
        "UPDATE clients SET billing_mode = $2, sms_credit_limit = $3, email_credit_limit = $4,
                payment_terms_days = $5
         WHERE id = $1",
    )
    .bind(client_id)
    .bind(&req.mode)
    .bind(sms_limit)
    .bind(email_limit)
    .bind(terms)
    .execute(&mut *tx)
    .await
    .map_err(|err| match &err {
        // The balance check: they've already used more credit than the new limit allows.
        sqlx::Error::Database(db) if db.constraint().is_some_and(|c| c.ends_with("_credits_check")) => {
            AppError::Conflict(
                "this company has already used more credit than that; collect payment (or raise the limit) first".into(),
            )
        }
        _ => err.into(),
    })?;
    if updated.rows_affected() == 0 {
        return Err(AppError::NotFound("client not found".into()));
    }
    audit::record(
        &mut *tx,
        staff.audit_actor(),
        Some(client_id),
        "billing.settings",
        json!({ "mode": req.mode, "sms_credit_limit": sms_limit, "email_credit_limit": email_limit,
                "payment_terms_days": terms }),
    )
    .await?;
    tx.commit().await?;
    Ok(Json(json!({
        "mode": req.mode, "sms_credit_limit": sms_limit, "email_credit_limit": email_limit,
        "payment_terms_days": terms,
    })))
}

// ---------------------------------------------------------------------------
// The monthly run (called every minute from the alerts loop; cheap when
// there's nothing to do)
// ---------------------------------------------------------------------------

/// Issues last month's invoices that don't exist yet, and reminds companies
/// once about overdue ones. Public so the tests can run it.
/// Returns (invoices issued, overdue reminders).
pub async fn run_billing(state: &AppState) -> Result<(usize, usize), AppError> {
    // Last month in Kenyan time, as dates and as exact moments.
    let (start, end, start_ts, end_ts): (Date, Date, Timestamp, Timestamp) = sqlx::query_as(
        "WITH b AS (SELECT date_trunc('month', now() AT TIME ZONE 'Africa/Nairobi') AS this_month)
         SELECT (this_month - interval '1 month')::date, this_month::date,
                (this_month - interval '1 month') AT TIME ZONE 'Africa/Nairobi',
                this_month AT TIME ZONE 'Africa/Nairobi'
         FROM b",
    )
    .fetch_one(&state.db)
    .await?;

    // Postpaid companies with no invoice for last month yet.
    let due: Vec<(Uuid, i32)> = sqlx::query_as(
        "SELECT c.id, c.payment_terms_days FROM clients c
         WHERE c.billing_mode = 'postpaid'
           AND NOT EXISTS (SELECT 1 FROM invoices i WHERE i.client_id = c.id AND i.period_start = $1)",
    )
    .bind(start)
    .fetch_all(&state.db)
    .await?;

    let mut issued = 0;
    for (client_id, terms) in due {
        if issue_invoice(state, client_id, terms, (start, end), (start_ts, end_ts)).await? {
            issued += 1;
        }
    }

    // Overdue reminders, once per invoice.
    let overdue: Vec<(Uuid, String, i64)> = sqlx::query_as(
        "UPDATE invoices SET overdue_notified_at = now()
         WHERE status = 'issued' AND due_at < now() AND overdue_notified_at IS NULL
         RETURNING client_id, number, amount_kes",
    )
    .fetch_all(&state.db)
    .await?;
    for (client_id, number, amount) in &overdue {
        sqlx::query(
            "INSERT INTO notifications (client_id, kind, message) VALUES ($1, 'invoice', $2)",
        )
        .bind(client_id)
        .bind(format!(
            "Invoice {number} (KES {amount}) is overdue. Please pay it to keep sending."
        ))
        .execute(&state.db)
        .await?;
    }
    Ok((issued, overdue.len()))
}

/// Usage = credits sent minus credits refunded in the period.
async fn usage(
    state: &AppState,
    client_id: Uuid,
    channel: Channel,
    (start_ts, end_ts): (Timestamp, Timestamp),
) -> Result<i64, AppError> {
    let net: i64 = sqlx::query_scalar(
        "SELECT COALESCE(-SUM(amount), 0)::bigint FROM credit_transactions
         WHERE client_id = $1 AND channel = $2 AND kind IN ('debit', 'refund')
           AND created_at >= $3 AND created_at < $4",
    )
    .bind(client_id)
    .bind(channel.as_str())
    .bind(start_ts)
    .bind(end_ts)
    .fetch_one(&state.db)
    .await?;
    Ok(net.max(0))
}

async fn issue_invoice(
    state: &AppState,
    client_id: Uuid,
    terms_days: i32,
    (start, end): (Date, Date),
    period: (Timestamp, Timestamp),
) -> Result<bool, AppError> {
    let sms = usage(state, client_id, Channel::Sms, period).await?;
    let email = usage(state, client_id, Channel::Email, period).await?;
    // Nothing used: no invoice (and nothing to chase).
    if sms == 0 && email == 0 {
        return Ok(false);
    }
    let sms_quote = pricing::quote(
        &state.db,
        &state.config,
        client_id,
        Channel::Sms,
        sms.max(1),
    )
    .await?;
    let email_quote = pricing::quote(
        &state.db,
        &state.config,
        client_id,
        Channel::Email,
        email.max(1),
    )
    .await?;
    let amount = pricing::amount_kes(sms_quote.price_cents_per_credit, sms)
        + pricing::amount_kes(email_quote.price_cents_per_credit, email);

    let inserted: Option<(Uuid, String)> = sqlx::query_as(
        "INSERT INTO invoices (client_id, period_start, period_end, sms_credits, sms_price_cents,
                               email_credits, email_price_cents, amount_kes, due_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, now() + make_interval(days => $9))
         ON CONFLICT (client_id, period_start) DO NOTHING
         RETURNING id, number",
    )
    .bind(client_id)
    .bind(start)
    .bind(end)
    .bind(sms)
    .bind(sms_quote.price_cents_per_credit as i32)
    .bind(email)
    .bind(email_quote.price_cents_per_credit as i32)
    .bind(amount)
    .bind(terms_days)
    .fetch_optional(&state.db)
    .await?;
    let Some((invoice_id, number)) = inserted else {
        return Ok(false); // another server issued it a moment ago
    };
    sqlx::query("INSERT INTO notifications (client_id, kind, message) VALUES ($1, 'invoice', $2)")
        .bind(client_id)
        .bind(format!(
            "Invoice {number} for {start}: {sms} SMS and {email} email credits, KES {amount}, due in {terms_days} days."
        ))
        .execute(&state.db)
        .await?;
    audit::record(
        &state.db,
        Actor::System,
        Some(client_id),
        "invoice.issued",
        json!({ "invoice_id": invoice_id, "number": number, "amount_kes": amount }),
    )
    .await?;
    Ok(true)
}

// ---------------------------------------------------------------------------
// Staff: invoices
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InvoiceFilter {
    status: Option<String>,
}

pub async fn admin_list_invoices(
    _staff: Staff<staff_perm::RecordTopUps>,
    State(state): State<AppState>,
    Query(filter): Query<InvoiceFilter>,
) -> Result<Json<Vec<InvoiceView>>, AppError> {
    let sql = format!(
        "SELECT {INVOICE_COLUMNS} FROM invoices WHERE status = $1 ORDER BY due_at LIMIT 200"
    );
    let rows = sqlx::query_as::<_, InvoiceView>(&sql)
        .bind(filter.status.as_deref().unwrap_or("issued"))
        .fetch_all(&state.db)
        .await?;
    Ok(Json(rows))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MarkPaid {
    /// The bank or M-Pesa reference of the payment.
    reference: String,
    note: Option<String>,
}

pub async fn mark_paid(
    staff: Staff<staff_perm::RecordTopUps>,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(req): Json<MarkPaid>,
) -> Result<Json<Value>, AppError> {
    let reference = req.reference.trim();
    if reference.is_empty() || reference.len() > 100 {
        return Err(AppError::BadRequest(
            "reference must be 1-100 characters".into(),
        ));
    }
    let mut tx = state.db.begin().await?;
    let invoice: Option<(Uuid, String, i64, i64, i64, i32, i32)> = sqlx::query_as(
        "UPDATE invoices SET status = 'paid', paid_at = now(), payment_reference = $2, closed_by = $3, note = $4
         WHERE id = $1 AND status = 'issued'
         RETURNING client_id, number, amount_kes, sms_credits, email_credits, sms_price_cents, email_price_cents",
    )
    .bind(id)
    .bind(reference)
    .bind(staff.id)
    .bind(req.note.as_deref())
    .fetch_optional(&mut *tx)
    .await?;
    let Some((client_id, number, amount, sms, email, sms_price, email_price)) = invoice else {
        return Err(AppError::Conflict(
            "only an issued invoice can be marked paid".into(),
        ));
    };
    // Put back the credits the invoice covered; the ledger records the money.
    // References are unique per invoice and channel, so this happens once.
    for (channel, credits, price) in [
        (Channel::Sms, sms, sms_price),
        (Channel::Email, email, email_price),
    ] {
        if credits > 0 {
            credits::top_up_in_tx(
                &mut tx,
                client_id,
                channel,
                credits,
                pricing::amount_kes(i64::from(price), credits) * 100,
                &format!("invoice:{number}:{}", channel.as_str()),
                staff.audit_actor(),
            )
            .await?;
        }
    }
    audit::record(
        &mut *tx,
        staff.audit_actor(),
        Some(client_id),
        "invoice.paid",
        json!({ "invoice_id": id, "number": number, "amount_kes": amount, "reference": reference }),
    )
    .await?;
    tx.commit().await?;
    Ok(Json(json!({ "paid": true, "number": number })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Void {
    note: String,
}

pub async fn void_invoice(
    staff: Staff<staff_perm::ManagePricing>,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(req): Json<Void>,
) -> Result<Json<Value>, AppError> {
    let note = req.note.trim();
    if note.is_empty() || note.chars().count() > 500 {
        return Err(AppError::BadRequest(
            "note must be 1-500 characters: say why".into(),
        ));
    }
    let voided: Option<(Uuid, String)> = sqlx::query_as(
        "UPDATE invoices SET status = 'void', closed_by = $2, note = $3
         WHERE id = $1 AND status = 'issued' RETURNING client_id, number",
    )
    .bind(id)
    .bind(staff.id)
    .bind(note)
    .fetch_optional(&state.db)
    .await?;
    let Some((client_id, number)) = voided else {
        return Err(AppError::Conflict(
            "only an issued invoice can be voided".into(),
        ));
    };
    audit::record(
        &state.db,
        staff.audit_actor(),
        Some(client_id),
        "invoice.void",
        json!({ "invoice_id": id, "number": number, "note": note }),
    )
    .await?;
    Ok(Json(json!({ "void": true })))
}
