//! Dashboards.
//!
//!   GET /v1/stats/summary       a company's sending, delivery and spend
//!   GET /v1/stats/daily         the same, one row per day (for charts)
//!   GET /admin/stats/overview   the whole platform, for owners/sub-admins
//!
//! All numbers are computed from the same tables the money and messages
//! live in, so the dashboard can never disagree with the statement.

use axum::extract::{Query, State};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Map, Value};
use uuid::Uuid;

use crate::auth::{Member, Staff};
use crate::error::AppError;
use crate::models::Channel;
use crate::permissions::{perm, staff_perm};
use crate::AppState;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StatsParams {
    /// How many days back (default 30, max 366).
    days: Option<i32>,
    /// Only one channel (daily stats).
    channel: Option<Channel>,
    /// Which calendar days to use, e.g. "Africa/Nairobi" (the default).
    tz: Option<String>,
}

impl StatsParams {
    fn days(&self) -> Result<i32, AppError> {
        let days = self.days.unwrap_or(30);
        if !(1..=366).contains(&days) {
            return Err(AppError::BadRequest("days must be 1-366".into()));
        }
        Ok(days)
    }

    /// The time zone whose calendar days count. Checked by asking Postgres
    /// to use it: instant, unlike searching pg_timezone_names (which reads
    /// every zone file, ~2 s). The name is always bound, never formatted in.
    async fn time_zone(&self, state: &AppState) -> Result<String, AppError> {
        const DEFAULT: &str = "Africa/Nairobi";
        let tz = self.tz.clone().unwrap_or_else(|| DEFAULT.to_string());
        if tz == DEFAULT {
            return Ok(tz);
        }
        if tz.len() > 64 {
            return Err(AppError::BadRequest("time zone name is too long".into()));
        }
        let checked: Result<(), sqlx::Error> = sqlx::query("SELECT now() AT TIME ZONE $1")
            .bind(&tz)
            .execute(&state.db)
            .await
            .map(|_| ());
        match checked {
            Ok(()) => Ok(tz),
            // 22023 invalid_parameter_value: "time zone ... not recognized".
            Err(sqlx::Error::Database(e)) if e.code().as_deref() == Some("22023") => {
                Err(AppError::BadRequest(format!(
                    "unknown time zone \"{tz}\"; use a name like Africa/Nairobi"
                )))
            }
            Err(e) => Err(e.into()),
        }
    }
}

/// `days` means CALENDAR days in the time zone, today included: 1 = since
/// midnight, 30 = today and the 29 days before. So "this month" is
/// days = today's date, and a chart's first day is always complete.
/// Bind $2 = days, $3 = time zone.
const PERIOD_START: &str =
    "((((now() AT TIME ZONE $3)::date - ($2 - 1))::timestamp) AT TIME ZONE $3)";

/// Percentage with one decimal, or null when there's nothing to divide by.
fn rate(part: i64, whole: i64) -> Value {
    if whole == 0 {
        Value::Null
    } else {
        json!(((part as f64) * 1000.0 / (whole as f64)).round() / 10.0)
    }
}

// ---------------------------------------------------------------------------
// GET /v1/stats/summary
// ---------------------------------------------------------------------------

pub async fn summary(
    client: Member<perm::StatsRead>,
    State(state): State<AppState>,
    Query(params): Query<StatsParams>,
) -> Result<Json<Value>, AppError> {
    let days = params.days()?;
    let tz = params.time_zone(&state).await?;

    // One pass over the company's messages in the period.
    let rows: Vec<(String, String, Option<String>, i64, i64)> = sqlx::query_as(&format!(
        "SELECT channel, status, delivery_status, COUNT(*), COALESCE(SUM(credits), 0)::bigint
         FROM messages
         WHERE client_id = $1 AND created_at >= {PERIOD_START}
         GROUP BY channel, status, delivery_status"
    ))
    .bind(client.client_id)
    .bind(days)
    .bind(&tz)
    .fetch_all(&state.db)
    .await?;

    // Money in and out, from the ledger.
    let ledger: Vec<(String, String, i64, i64)> = sqlx::query_as(&format!(
        "SELECT channel, kind, COALESCE(SUM(amount), 0)::bigint, COALESCE(SUM(amount_paid_cents), 0)::bigint
         FROM credit_transactions
         WHERE client_id = $1 AND created_at >= {PERIOD_START}
         GROUP BY channel, kind"
    ))
    .bind(client.client_id)
    .bind(days)
    .bind(&tz)
    .fetch_all(&state.db)
    .await?;

    let balances: (i64, i64, i64) = sqlx::query_as(
        "SELECT sms_credits, email_credits, whatsapp_credits FROM clients WHERE id = $1",
    )
    .bind(client.client_id)
    .fetch_one(&state.db)
    .await?;

    let mut channels = Map::new();
    for channel in [Channel::Sms, Channel::Email, Channel::Whatsapp] {
        let c = channel.as_str();
        let mine = || rows.iter().filter(move |r| r.0 == c);
        let by_status = |s: &str| -> i64 { mine().filter(|r| r.1 == s).map(|r| r.3).sum() };
        let by_delivery = |d: &str| -> i64 {
            mine()
                .filter(|r| r.2.as_deref() == Some(d))
                .map(|r| r.3)
                .sum()
        };
        let total: i64 = mine().map(|r| r.3).sum();
        let sent = by_status("sent");
        let delivered = by_delivery("delivered");
        let undelivered = by_delivery("undelivered") + by_delivery("bounced");
        let ledger_sum = |kind: &str| -> i64 {
            ledger
                .iter()
                .filter(|l| l.0 == c && l.1 == kind)
                .map(|l| l.2)
                .sum()
        };
        let paid_cents: i64 = ledger
            .iter()
            .filter(|l| l.0 == c && l.1 == "topup")
            .map(|l| l.3)
            .sum();
        // Debits are negative in the ledger; refunds give credits back.
        let spent = -ledger_sum("debit") - ledger_sum("refund");
        channels.insert(
            c.to_string(),
            json!({
                "messages": total,
                "queued": by_status("queued") + by_status("sending"),
                "sent": sent,
                "failed": by_status("failed"),
                "unknown": by_status("unknown"),
                "cancelled": by_status("cancelled"),
                "delivered": delivered,
                "undelivered": undelivered,
                "complained": by_delivery("complained"),
                // Of the messages with a delivery report, how many arrived.
                "delivery_rate_percent": rate(delivered, delivered + undelivered),
                // Of the messages the worker finished, how many the provider accepted.
                "success_rate_percent": rate(sent, sent + by_status("failed")),
                "credits_spent": spent,
                "credits_bought": ledger_sum("topup"),
                "amount_paid_kes": paid_cents as f64 / 100.0,
                "balance": match channel {
                    Channel::Sms => balances.0,
                    Channel::Email => balances.1,
                    Channel::Whatsapp => balances.2,
                },
            }),
        );
    }

    Ok(Json(
        json!({ "days": days, "time_zone": tz, "channels": channels }),
    ))
}

// ---------------------------------------------------------------------------
// GET /v1/stats/daily
// ---------------------------------------------------------------------------

pub async fn daily(
    client: Member<perm::StatsRead>,
    State(state): State<AppState>,
    Query(params): Query<StatsParams>,
) -> Result<Json<Value>, AppError> {
    let days = params.days()?;
    let tz = params.time_zone(&state).await?;

    let rows: Vec<(String, i64, i64, i64, i64, i64, i64)> = sqlx::query_as(&format!(
        "SELECT to_char((created_at AT TIME ZONE $3)::date, 'YYYY-MM-DD') AS day,
                COUNT(*),
                COUNT(*) FILTER (WHERE status = 'sent'),
                COUNT(*) FILTER (WHERE status = 'failed'),
                COUNT(*) FILTER (WHERE delivery_status = 'delivered'),
                COUNT(*) FILTER (WHERE delivery_status IN ('undelivered', 'bounced')),
                COALESCE(SUM(credits) FILTER (WHERE status NOT IN ('failed', 'cancelled')), 0)::bigint
         FROM messages
         WHERE client_id = $1 AND created_at >= {PERIOD_START}
           AND ($4::text IS NULL OR channel = $4)
         GROUP BY day ORDER BY day"
    ))
    .bind(client.client_id)
    .bind(days)
    .bind(&tz)
    .bind(params.channel.map(Channel::as_str))
    .fetch_all(&state.db)
    .await?;

    let series: Vec<Value> = rows
        .into_iter()
        .map(
            |(day, messages, sent, failed, delivered, undelivered, credits)| {
                json!({
                    "day": day,
                    "messages": messages,
                    "sent": sent,
                    "failed": failed,
                    "delivered": delivered,
                    "undelivered": undelivered,
                    "credits_spent": credits,
                })
            },
        )
        .collect();
    Ok(Json(json!({
        "days": days,
        "time_zone": tz,
        "channel": params.channel.map(Channel::as_str),
        "series": series,
    })))
}

// ---------------------------------------------------------------------------
// GET /admin/stats/overview — the platform at a glance
// ---------------------------------------------------------------------------

pub async fn platform_overview(
    _staff: Staff<staff_perm::ViewPlatformStats>,
    State(state): State<AppState>,
) -> Result<Json<Value>, AppError> {
    let db = &state.db;

    let companies: (i64, i64) =
        sqlx::query_as("SELECT COUNT(*), COUNT(*) FILTER (WHERE is_active) FROM clients")
            .fetch_one(db)
            .await?;

    // Messages in the last 24 hours and 7 days, per channel and status.
    let traffic: Vec<(String, String, i64, i64)> = sqlx::query_as(
        "SELECT channel, status,
                COUNT(*) FILTER (WHERE created_at >= now() - interval '24 hours'),
                COUNT(*)
         FROM messages WHERE created_at >= now() - interval '7 days'
         GROUP BY channel, status",
    )
    .fetch_all(db)
    .await?;
    let mut messages = Map::new();
    for channel in ["sms", "email"] {
        let mut by_status = Map::new();
        for (c, status, day, week) in &traffic {
            if c == channel {
                by_status.insert(status.clone(), json!({ "last_24h": day, "last_7d": week }));
            }
        }
        messages.insert(channel.to_string(), Value::Object(by_status));
    }

    // Revenue: money received for top-ups (manual and M-Pesa).
    let revenue: (i64, i64, i64, i64, i64) = sqlx::query_as(
        "SELECT
            COALESCE(SUM(amount_paid_cents) FILTER (WHERE created_at >= now() - interval '24 hours'), 0)::bigint,
            COALESCE(SUM(amount_paid_cents) FILTER (WHERE created_at >= now() - interval '7 days'), 0)::bigint,
            COALESCE(SUM(amount_paid_cents), 0)::bigint,
            COALESCE(SUM(amount) FILTER (WHERE channel = 'sms'), 0)::bigint,
            COALESCE(SUM(amount) FILTER (WHERE channel = 'email'), 0)::bigint
         FROM credit_transactions
         WHERE kind = 'topup' AND created_at >= now() - interval '30 days'",
    )
    .fetch_one(db)
    .await?;

    let mpesa: (i64, i64, i64, i64) = sqlx::query_as(
        "SELECT
            COUNT(*) FILTER (WHERE status = 'succeeded' AND created_at >= now() - interval '7 days'),
            COALESCE(SUM(amount_kes) FILTER (WHERE status = 'succeeded' AND created_at >= now() - interval '7 days'), 0)::bigint,
            COUNT(*) FILTER (WHERE status = 'pending'),
            COUNT(*) FILTER (WHERE status = 'needs_review')
         FROM mpesa_payments",
    )
    .fetch_one(db)
    .await?;

    // Queue health: how much is waiting, and how late the oldest due message is.
    let queue: Vec<(String, i64, i64, Option<f64>)> = sqlx::query_as(
        "SELECT channel,
                COUNT(*) FILTER (WHERE status = 'queued'),
                COUNT(*) FILTER (WHERE status = 'sending'),
                EXTRACT(EPOCH FROM now() - MIN(next_attempt_at) FILTER (WHERE status = 'queued' AND next_attempt_at <= now()))::float8
         FROM messages WHERE status IN ('queued', 'sending')
         GROUP BY channel",
    )
    .fetch_all(db)
    .await?;
    let queue: Vec<Value> = queue
        .into_iter()
        .map(|(channel, queued, sending, oldest)| {
            json!({
                "channel": channel,
                "queued": queued,
                "sending": sending,
                // Alert when this passes ~300 s: messages are waiting longer than they should.
                "oldest_due_seconds": oldest.map(|s| s.round()),
            })
        })
        .collect();

    let webhooks: (i64, i64) = sqlx::query_as(
        "SELECT COUNT(*) FILTER (WHERE status = 'pending'),
                COUNT(*) FILTER (WHERE status = 'failed' AND created_at >= now() - interval '24 hours')
         FROM webhook_deliveries",
    )
    .fetch_one(db)
    .await?;

    let top: Vec<(Uuid, String, i64, i64)> = sqlx::query_as(
        "SELECT c.id, c.name, COUNT(*), COALESCE(SUM(m.credits), 0)::bigint
         FROM messages m JOIN clients c ON c.id = m.client_id
         WHERE m.created_at >= now() - interval '7 days'
         GROUP BY c.id, c.name ORDER BY COUNT(*) DESC LIMIT 10",
    )
    .fetch_all(db)
    .await?;

    Ok(Json(json!({
        "companies": { "total": companies.0, "active": companies.1 },
        "messages": messages,
        "revenue_kes": {
            "last_24h": revenue.0 as f64 / 100.0,
            "last_7d": revenue.1 as f64 / 100.0,
            "last_30d": revenue.2 as f64 / 100.0,
        },
        "credits_sold_30d": { "sms": revenue.3, "email": revenue.4 },
        "mpesa": {
            "succeeded_7d": mpesa.0,
            "succeeded_kes_7d": mpesa.1,
            "pending": mpesa.2,
            "needs_review": mpesa.3,
        },
        "queue": queue,
        "webhooks": { "pending": webhooks.0, "failed_24h": webhooks.1 },
        "top_companies_7d": top
            .into_iter()
            .map(|(id, name, messages, credits)| json!({
                "id": id, "name": name, "messages": messages, "credits": credits
            }))
            .collect::<Vec<_>>(),
    })))
}
