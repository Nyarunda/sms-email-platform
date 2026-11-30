//! Premium-rate SMS: messages the PERSON pays for, with a revenue share for
//! the company (see migrations/0017_premium_sms.sql).
//!
//! Staff (prices and shares are agreed with the networks):
//!   GET|POST /admin/premium-services, PATCH /admin/premium-services/{id}
//!   GET /admin/premium-revenue?month=2026-11
//! Company:
//!   GET  /v1/premium/services                      its services and subscriber counts
//!   GET  /v1/premium/services/{id}/subscribers
//!   POST /v1/premium/services/{id}/send            subscription: text every subscriber
//!   POST /v1/premium/reply                         on-demand: answer one inbound text
//!   GET  /v1/premium/revenue?month=2026-11
//! Africa's Talking:
//!   POST /webhooks/africastalking-subscription/{secret}   (sign-ups and cancellations)
//!
//! The company pays no credits for these: the network charges the person,
//! and only DELIVERED messages count as revenue.

use std::collections::HashMap;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::{Form, Json};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use time::{Date, Month};
use uuid::Uuid;

use crate::audit;
use crate::auth::{Member, Staff};
use crate::error::{is_unique_violation, AppError};
use crate::models::Channel;
use crate::permissions::{perm, staff_perm};
use crate::sending::{self, NewBatch, NewMessage, PremiumBatch};
use crate::timestamp::Timestamp;
use crate::validation::normalize_phone;
use crate::AppState;

const MAX_TEXT: usize = 459;

#[derive(Serialize, sqlx::FromRow)]
pub struct ServiceView {
    id: Uuid,
    client_id: Uuid,
    name: String,
    number: String,
    keyword: String,
    kind: String,
    price_cents: i32,
    company_share_bp: i32,
    is_active: bool,
    active_subscribers: i64,
    created_at: Timestamp,
}

const SERVICE_SELECT: &str = "SELECT s.id, s.client_id, s.name, s.number, s.keyword, s.kind,
        s.price_cents, s.company_share_bp, s.is_active, s.created_at,
        (SELECT COUNT(*) FROM premium_subscribers p
         WHERE p.service_id = s.id AND p.status = 'active') AS active_subscribers
     FROM premium_services s";

fn check_text(text: &str) -> Result<String, AppError> {
    let text = text.trim();
    if text.is_empty() || text.chars().count() > MAX_TEXT || text.contains('\0') {
        return Err(AppError::BadRequest(format!(
            "message must be 1-{MAX_TEXT} characters"
        )));
    }
    Ok(text.to_string())
}

/// "2026-11" -> (first day of that month, first day of the next).
fn month_range(month: Option<&str>) -> Result<(Date, Date), AppError> {
    let bad = || AppError::BadRequest("month must look like 2026-11".into());
    let start = match month {
        None => {
            let today = time::OffsetDateTime::now_utc().date();
            Date::from_calendar_date(today.year(), today.month(), 1).map_err(|_| bad())?
        }
        Some(text) => {
            let (year, month) = text.split_once('-').ok_or_else(bad)?;
            let year: i32 = year.parse().map_err(|_| bad())?;
            let month: u8 = month.parse().map_err(|_| bad())?;
            let month = Month::try_from(month).map_err(|_| bad())?;
            Date::from_calendar_date(year, month, 1).map_err(|_| bad())?
        }
    };
    let next = match start.month() {
        Month::December => Date::from_calendar_date(start.year() + 1, Month::January, 1),
        m => Date::from_calendar_date(start.year(), m.next(), 1),
    }
    .map_err(|_| bad())?;
    Ok((start, next))
}

// ---------------------------------------------------------------------------
// Staff
// ---------------------------------------------------------------------------

pub async fn admin_list(
    _staff: Staff<staff_perm::ManagePricing>,
    State(state): State<AppState>,
) -> Result<Json<Vec<ServiceView>>, AppError> {
    let sql = format!("{SERVICE_SELECT} ORDER BY s.number, s.keyword");
    Ok(Json(
        sqlx::query_as::<_, ServiceView>(&sql)
            .fetch_all(&state.db)
            .await?,
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewService {
    client_id: Uuid,
    name: String,
    /// The premium shortcode, e.g. "22555".
    number: String,
    keyword: String,
    /// on_demand | subscription
    kind: String,
    price_cents: i32,
    /// The company's share in basis points (5000 = 50%).
    company_share_bp: i32,
}

pub async fn admin_create(
    staff: Staff<staff_perm::ManagePricing>,
    State(state): State<AppState>,
    Json(req): Json<NewService>,
) -> Result<(StatusCode, Json<ServiceView>), AppError> {
    let name = req.name.trim().to_string();
    if name.is_empty() || name.chars().count() > 100 {
        return Err(AppError::BadRequest("name must be 1-100 characters".into()));
    }
    let number = super::two_way::normalize_number(&req.number)
        .filter(|n| n.chars().all(|c| c.is_ascii_digit()))
        .ok_or_else(|| AppError::BadRequest("number must be a shortcode like 22555".into()))?;
    let keyword = req.keyword.trim().to_ascii_uppercase();
    if !(2..=20).contains(&keyword.len()) || !keyword.chars().all(|c| c.is_ascii_alphanumeric()) {
        return Err(AppError::BadRequest(
            "keyword must be 2-20 letters or digits".into(),
        ));
    }
    if !matches!(req.kind.as_str(), "on_demand" | "subscription") {
        return Err(AppError::BadRequest(
            "kind must be on_demand or subscription".into(),
        ));
    }
    if !(1..=100_000).contains(&req.price_cents) {
        return Err(AppError::BadRequest("price_cents must be 1-100000".into()));
    }
    if !(0..=10_000).contains(&req.company_share_bp) {
        return Err(AppError::BadRequest(
            "company_share_bp must be 0-10000".into(),
        ));
    }
    let mut tx = state.db.begin().await?;
    // The shortcode must be one of ours (added as shared if new).
    sqlx::query(
        "INSERT INTO inbound_numbers (number, kind) VALUES ($1, 'shortcode') ON CONFLICT (number) DO NOTHING",
    )
    .bind(&number)
    .execute(&mut *tx)
    .await?;
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO premium_services (client_id, name, number, keyword, kind, price_cents, company_share_bp)
         VALUES ($1, $2, $3, $4, $5, $6, $7) RETURNING id",
    )
    .bind(req.client_id)
    .bind(&name)
    .bind(&number)
    .bind(&keyword)
    .bind(&req.kind)
    .bind(req.price_cents)
    .bind(req.company_share_bp)
    .fetch_one(&mut *tx)
    .await
    .map_err(|err| match &err {
        sqlx::Error::Database(db) if db.is_foreign_key_violation() => {
            AppError::NotFound("client not found".into())
        }
        _ if is_unique_violation(&err) => {
            AppError::Conflict(format!("{keyword} on {number} is already a premium service"))
        }
        _ => err.into(),
    })?;
    audit::record(
        &mut *tx,
        staff.audit_actor(),
        Some(req.client_id),
        "premium_service.create",
        json!({ "service_id": id, "number": number, "keyword": keyword, "kind": req.kind,
                "price_cents": req.price_cents, "company_share_bp": req.company_share_bp }),
    )
    .await?;
    tx.commit().await?;
    let sql = format!("{SERVICE_SELECT} WHERE s.id = $1");
    let row = sqlx::query_as::<_, ServiceView>(&sql)
        .bind(id)
        .fetch_one(&state.db)
        .await?;
    Ok((StatusCode::CREATED, Json(row)))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateService {
    price_cents: Option<i32>,
    company_share_bp: Option<i32>,
    is_active: Option<bool>,
}

/// New prices apply to messages sent from now on (batches keep theirs).
pub async fn admin_update(
    staff: Staff<staff_perm::ManagePricing>,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(req): Json<UpdateService>,
) -> Result<Json<ServiceView>, AppError> {
    if req.price_cents.is_some_and(|p| !(1..=100_000).contains(&p)) {
        return Err(AppError::BadRequest("price_cents must be 1-100000".into()));
    }
    if req
        .company_share_bp
        .is_some_and(|s| !(0..=10_000).contains(&s))
    {
        return Err(AppError::BadRequest(
            "company_share_bp must be 0-10000".into(),
        ));
    }
    let client_id: Option<Uuid> = sqlx::query_scalar(
        "UPDATE premium_services
         SET price_cents = COALESCE($2, price_cents),
             company_share_bp = COALESCE($3, company_share_bp),
             is_active = COALESCE($4, is_active)
         WHERE id = $1 RETURNING client_id",
    )
    .bind(id)
    .bind(req.price_cents)
    .bind(req.company_share_bp)
    .bind(req.is_active)
    .fetch_optional(&state.db)
    .await?;
    let client_id = client_id.ok_or_else(|| AppError::NotFound("service not found".into()))?;
    audit::record(
        &state.db,
        staff.audit_actor(),
        Some(client_id),
        "premium_service.update",
        json!({ "service_id": id, "price_cents": req.price_cents,
                "company_share_bp": req.company_share_bp, "is_active": req.is_active }),
    )
    .await?;
    let sql = format!("{SERVICE_SELECT} WHERE s.id = $1");
    Ok(Json(
        sqlx::query_as::<_, ServiceView>(&sql)
            .bind(id)
            .fetch_one(&state.db)
            .await?,
    ))
}

#[derive(Deserialize)]
pub struct MonthQuery {
    month: Option<String>,
}

#[derive(Serialize, sqlx::FromRow)]
pub struct RevenueRow {
    service_id: Uuid,
    client_id: Uuid,
    name: String,
    keyword: String,
    sent: i64,
    delivered: i64,
    /// What people paid for delivered messages, in cents.
    gross_cents: i64,
    company_share_cents: i64,
}

async fn revenue(
    state: &AppState,
    client_id: Option<Uuid>,
    month: Option<&str>,
) -> Result<Value, AppError> {
    let (start, end) = month_range(month)?;
    let rows = sqlx::query_as::<_, RevenueRow>(
        "SELECT s.id AS service_id, s.client_id, s.name, s.keyword,
                COUNT(m.id) FILTER (WHERE m.status = 'sent') AS sent,
                COUNT(m.id) FILTER (WHERE m.delivery_status = 'delivered') AS delivered,
                COALESCE(SUM(b.premium_price_cents) FILTER (WHERE m.delivery_status = 'delivered'), 0)::bigint
                    AS gross_cents,
                COALESCE(SUM(b.premium_price_cents::bigint * b.premium_share_bp / 10000)
                         FILTER (WHERE m.delivery_status = 'delivered'), 0)::bigint AS company_share_cents
         FROM premium_services s
         JOIN batches b ON b.premium_service_id = s.id
                       AND b.created_at >= $1::date AND b.created_at < $2::date
         JOIN messages m ON m.batch_id = b.id
         WHERE ($3::uuid IS NULL OR s.client_id = $3)
         GROUP BY s.id ORDER BY s.name",
    )
    .bind(start.to_string())
    .bind(end.to_string())
    .bind(client_id)
    .fetch_all(&state.db)
    .await?;
    let gross: i64 = rows.iter().map(|r| r.gross_cents).sum();
    let share: i64 = rows.iter().map(|r| r.company_share_cents).sum();
    Ok(json!({
        "from": start.to_string(),
        "to": end.to_string(),
        "gross_cents": gross,
        "company_share_cents": share,
        "services": rows,
    }))
}

pub async fn admin_revenue(
    _staff: Staff<staff_perm::ManagePricing>,
    State(state): State<AppState>,
    Query(q): Query<MonthQuery>,
) -> Result<Json<Value>, AppError> {
    Ok(Json(revenue(&state, None, q.month.as_deref()).await?))
}

// ---------------------------------------------------------------------------
// Company
// ---------------------------------------------------------------------------

pub async fn list(
    client: Member<perm::AccountRead>,
    State(state): State<AppState>,
) -> Result<Json<Vec<ServiceView>>, AppError> {
    let sql = format!("{SERVICE_SELECT} WHERE s.client_id = $1 ORDER BY s.name");
    Ok(Json(
        sqlx::query_as::<_, ServiceView>(&sql)
            .bind(client.client_id)
            .fetch_all(&state.db)
            .await?,
    ))
}

pub async fn company_revenue(
    client: Member<perm::TransactionsRead>,
    State(state): State<AppState>,
    Query(q): Query<MonthQuery>,
) -> Result<Json<Value>, AppError> {
    Ok(Json(
        revenue(&state, Some(client.client_id), q.month.as_deref()).await?,
    ))
}

/// (number, keyword, kind, price, share, active) of one of this company's services.
type ServiceRow = (String, String, String, i32, i32, bool);

async fn own_service(state: &AppState, client_id: Uuid, id: Uuid) -> Result<ServiceRow, AppError> {
    sqlx::query_as(
        "SELECT number, keyword, kind, price_cents, company_share_bp, is_active
         FROM premium_services WHERE id = $1 AND client_id = $2",
    )
    .bind(id)
    .bind(client_id)
    .fetch_optional(&state.db)
    .await?
    .ok_or_else(|| AppError::NotFound("service not found".into()))
}

#[derive(Serialize, sqlx::FromRow)]
pub struct SubscriberView {
    phone: String,
    status: String,
    subscribed_at: Timestamp,
    cancelled_at: Option<Timestamp>,
}

pub(crate) async fn subscribers(
    client: Member<perm::BatchesRead>,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Query(params): Query<super::ListParams>,
) -> Result<Json<Vec<SubscriberView>>, AppError> {
    own_service(&state, client.client_id, id).await?;
    Ok(Json(
        sqlx::query_as::<_, SubscriberView>(
            "SELECT phone, status, subscribed_at, cancelled_at FROM premium_subscribers
             WHERE service_id = $1 ORDER BY subscribed_at DESC LIMIT $2",
        )
        .bind(id)
        .bind(params.limit())
        .fetch_all(&state.db)
        .await?,
    ))
}

fn premium_batch(
    id: Uuid,
    number: String,
    text: String,
    keyword: String,
    price_cents: i32,
    share_bp: i32,
    messages: Vec<NewMessage>,
) -> NewBatch {
    NewBatch {
        channel: Channel::Sms,
        // Premium messages always come FROM the premium shortcode.
        sender_id: Some(number),
        from_address: None,
        urgent: false,
        wa_template_id: None,
        wa_params: None,
        subject: None,
        body: text,
        body_html: None,
        messages,
        hold: None,
        premium: Some(PremiumBatch {
            service_id: id,
            keyword,
            price_cents,
            share_bp,
        }),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Broadcast {
    message: String,
}

/// Subscription services: one message to every active subscriber, each
/// charged the service price by their network.
pub async fn send_to_subscribers(
    client: Member<perm::SmsSend>,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(req): Json<Broadcast>,
) -> Result<(StatusCode, Json<Value>), AppError> {
    let text = check_text(&req.message)?;
    let (number, keyword, kind, price, share, active) =
        own_service(&state, client.client_id, id).await?;
    if kind != "subscription" {
        return Err(AppError::BadRequest(
            "on-demand services answer texts with POST /v1/premium/reply".into(),
        ));
    }
    if !active {
        return Err(AppError::Conflict("this service is switched off".into()));
    }
    let phones: Vec<String> = sqlx::query_scalar(
        "SELECT phone FROM premium_subscribers WHERE service_id = $1 AND status = 'active'",
    )
    .bind(id)
    .fetch_all(&state.db)
    .await?;
    if phones.is_empty() {
        return Err(AppError::BadRequest(
            "this service has no subscribers yet".into(),
        ));
    }
    let messages = phones
        .into_iter()
        .map(|p| NewMessage::plain(p, 0))
        .collect();
    let batch = premium_batch(id, number, text, keyword, price, share, messages);
    let response = sending::queue_batch(&state, client.client_id, None, batch).await?;
    Ok((StatusCode::ACCEPTED, Json(response)))
}

/// (from_number, link_id, premium_service_id, premium_replied_at)
type InboundRow = (String, Option<String>, Option<Uuid>, Option<Timestamp>);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reply {
    /// From GET /v1/inbound.
    inbound_id: i64,
    message: String,
}

/// On-demand services: answer one inbound text. The network charges the
/// person for this reply; one reply per inbound text.
pub async fn reply(
    client: Member<perm::SmsSend>,
    State(state): State<AppState>,
    Json(req): Json<Reply>,
) -> Result<(StatusCode, Json<Value>), AppError> {
    let text = check_text(&req.message)?;
    let mut tx = state.db.begin().await?;
    let row: Option<InboundRow> = sqlx::query_as(
        "SELECT from_number, link_id, premium_service_id, premium_replied_at
         FROM inbound_messages WHERE id = $1 AND client_id = $2 FOR UPDATE",
    )
    .bind(req.inbound_id)
    .bind(client.client_id)
    .fetch_optional(&mut *tx)
    .await?;
    let (phone, link_id, service_id, replied) =
        row.ok_or_else(|| AppError::NotFound("inbound message not found".into()))?;
    let service_id = service_id
        .ok_or_else(|| AppError::BadRequest("that text wasn't sent to a premium service".into()))?;
    if replied.is_some() {
        return Err(AppError::Conflict("you already answered that text".into()));
    }
    let link_id = link_id
        .ok_or_else(|| AppError::BadRequest("the network sent no linkId for that text".into()))?;
    let (number, keyword, kind, price, share, active) =
        own_service(&state, client.client_id, service_id).await?;
    if kind != "on_demand" || !active {
        return Err(AppError::Conflict(
            "that service doesn't take replies now".into(),
        ));
    }
    sqlx::query("UPDATE inbound_messages SET premium_replied_at = now() WHERE id = $1")
        .bind(req.inbound_id)
        .execute(&mut *tx)
        .await?;
    let mut message = NewMessage::plain(phone, 0);
    message.premium_link_id = Some(link_id);
    let batch = premium_batch(
        service_id,
        number,
        text,
        keyword,
        price,
        share,
        vec![message],
    );
    let response = sending::queue_batch(&state, client.client_id, None, batch).await?;
    tx.commit().await?;
    Ok((StatusCode::ACCEPTED, Json(response)))
}

// ---------------------------------------------------------------------------
// Africa's Talking: subscription changes
// ---------------------------------------------------------------------------

/// Form fields: phoneNumber, shortCode, keyword, updateType (addition | deletion).
pub async fn africastalking_subscription(
    State(state): State<AppState>,
    Path(secret): Path<String>,
    Form(fields): Form<HashMap<String, String>>,
) -> Result<Json<Value>, AppError> {
    super::delivery::check_secret(&state, &secret)?;
    let get = |name: &str| fields.get(name).map(|v| v.trim()).unwrap_or("");
    let phone = normalize_phone(get("phoneNumber"))
        .ok_or_else(|| AppError::BadRequest("phoneNumber is missing or invalid".into()))?;
    let number = super::two_way::normalize_number(get("shortCode"))
        .ok_or_else(|| AppError::BadRequest("shortCode is missing".into()))?;
    let keyword = get("keyword").to_ascii_uppercase();
    let service: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM premium_services WHERE number = $1 AND keyword = $2 AND kind = 'subscription'",
    )
    .bind(&number)
    .bind(&keyword)
    .fetch_optional(&state.db)
    .await?;
    let Some(service_id) = service else {
        // Not ours: acknowledge so the network stops retrying.
        return Ok(Json(json!({ "received": true, "matched": false })));
    };
    let status = match get("updateType") {
        "addition" => "active",
        "deletion" => "cancelled",
        _ => {
            return Err(AppError::BadRequest(
                "updateType must be addition or deletion".into(),
            ))
        }
    };
    sqlx::query(
        "INSERT INTO premium_subscribers (service_id, phone, status, cancelled_at)
         VALUES ($1, $2, $3, CASE WHEN $3 = 'cancelled' THEN now() END)
         ON CONFLICT (service_id, phone) DO UPDATE SET
             status = EXCLUDED.status,
             subscribed_at = CASE WHEN EXCLUDED.status = 'active' AND premium_subscribers.status <> 'active'
                                  THEN now() ELSE premium_subscribers.subscribed_at END,
             cancelled_at = EXCLUDED.cancelled_at",
    )
    .bind(service_id)
    .bind(&phone)
    .bind(status)
    .execute(&state.db)
    .await?;
    Ok(Json(
        json!({ "received": true, "matched": true, "status": status }),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn months() {
        let (a, b) = month_range(Some("2026-12")).unwrap();
        assert_eq!(
            (a.to_string(), b.to_string()),
            ("2026-12-01".into(), "2027-01-01".into())
        );
        assert!(month_range(Some("2026-13")).is_err());
        assert!(month_range(Some("nope")).is_err());
        assert!(month_range(None).is_ok());
    }
}
