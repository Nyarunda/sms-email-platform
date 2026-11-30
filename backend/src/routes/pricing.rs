//! Prices: volume tiers for everyone, negotiated prices for some companies.
//! The rules for which price applies are in pricing.rs.
//!
//!   GET /v1/pricing                     this company's price list
//!   GET /v1/pricing/quote?channel=sms&credits=50000
//!   GET /admin/pricing                  staff: tiers and defaults
//!   PUT /admin/pricing/{channel}        staff: replace a channel's tiers
//!   PUT /admin/clients/{id}/prices      staff: set or remove a company's negotiated prices

use axum::extract::{Path, Query, State};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::audit;
use crate::auth::{Member, Staff};
use crate::error::AppError;
use crate::models::Channel;
use crate::permissions::{perm, staff_perm};
use crate::pricing::{self, default_price};
use crate::AppState;

const MAX_TIERS: usize = 20;
const MAX_QUOTE_CREDITS: i64 = 100_000_000;

fn tiers_json(tiers: &[(i64, i32)]) -> Value {
    tiers
        .iter()
        .map(|(min, price)| json!({ "min_credits": min, "price_cents": price }))
        .collect()
}

pub async fn price_list(
    client: Member<perm::AccountRead>,
    State(state): State<AppState>,
) -> Result<Json<Value>, AppError> {
    let mut out = serde_json::Map::new();
    for channel in [Channel::Sms, Channel::Email, Channel::Whatsapp] {
        let tiers = pricing::tiers(&state.db, channel).await?;
        let negotiated = pricing::negotiated(&state.db, client.client_id, channel).await?;
        out.insert(
            channel.as_str().into(),
            json!({
                "default_price_cents": default_price(&state.config, channel),
                "tiers": tiers_json(&tiers),
                // When set, this beats the tiers.
                "your_price_cents": negotiated,
            }),
        );
    }
    Ok(Json(Value::Object(out)))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuoteParams {
    channel: Channel,
    credits: i64,
}

pub async fn quote(
    client: Member<perm::AccountRead>,
    State(state): State<AppState>,
    Query(params): Query<QuoteParams>,
) -> Result<Json<Value>, AppError> {
    if !(1..=MAX_QUOTE_CREDITS).contains(&params.credits) {
        return Err(AppError::BadRequest(format!(
            "credits must be 1 to {MAX_QUOTE_CREDITS}"
        )));
    }
    let quote = pricing::quote(
        &state.db,
        &state.config,
        client.client_id,
        params.channel,
        params.credits,
    )
    .await?;
    // Plus the top-up limits, so the portal can say "the smallest top-up is
    // KES 10" before the customer tries to pay less.
    let mut body = serde_json::to_value(quote).map_err(|e| AppError::Internal(e.to_string()))?;
    body["min_topup_kes"] = json!(state.config.min_topup_kes);
    body["max_topup_kes"] = json!(state.config.max_topup_kes);
    Ok(Json(body))
}

pub async fn admin_price_list(
    _staff: Staff<staff_perm::ManagePricing>,
    State(state): State<AppState>,
) -> Result<Json<Value>, AppError> {
    let mut out = serde_json::Map::new();
    for channel in [Channel::Sms, Channel::Email, Channel::Whatsapp] {
        let tiers = pricing::tiers(&state.db, channel).await?;
        out.insert(
            channel.as_str().into(),
            json!({ "default_price_cents": default_price(&state.config, channel), "tiers": tiers_json(&tiers) }),
        );
    }
    Ok(Json(Value::Object(out)))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tier {
    min_credits: i64,
    price_cents: i32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetTiers {
    /// All tiers for the channel; `[]` removes them (the default price applies).
    tiers: Vec<Tier>,
}

/// Checks a tier list: sensible numbers, no duplicates, and prices that never
/// go UP as volume grows (that's almost always a typo).
pub fn check_tiers(tiers: &mut [Tier]) -> Result<(), String> {
    if tiers.len() > MAX_TIERS {
        return Err(format!("at most {MAX_TIERS} tiers"));
    }
    tiers.sort_by_key(|t| t.min_credits);
    for (i, tier) in tiers.iter().enumerate() {
        if tier.min_credits < 1 || tier.min_credits > MAX_QUOTE_CREDITS {
            return Err(format!("min_credits must be 1 to {MAX_QUOTE_CREDITS}"));
        }
        if !(1..=100_000).contains(&tier.price_cents) {
            return Err("price_cents must be 1 to 100000".into());
        }
        if let Some(previous) = i.checked_sub(1).map(|p| &tiers[p]) {
            if previous.min_credits == tier.min_credits {
                return Err(format!("two tiers start at {} credits", tier.min_credits));
            }
            if tier.price_cents > previous.price_cents {
                return Err(format!(
                    "the tier from {} credits costs more than the one before it; prices should fall as volume grows",
                    tier.min_credits
                ));
            }
        }
    }
    Ok(())
}

pub async fn set_tiers(
    staff: Staff<staff_perm::ManagePricing>,
    State(state): State<AppState>,
    Path(channel): Path<String>,
    Json(mut req): Json<SetTiers>,
) -> Result<Json<Value>, AppError> {
    let channel = Channel::parse(&channel)
        .ok_or_else(|| AppError::NotFound("channel must be sms or email".into()))?;
    check_tiers(&mut req.tiers).map_err(AppError::BadRequest)?;
    let mins: Vec<i64> = req.tiers.iter().map(|t| t.min_credits).collect();
    let prices: Vec<i32> = req.tiers.iter().map(|t| t.price_cents).collect();

    let mut tx = state.db.begin().await?;
    sqlx::query("DELETE FROM price_tiers WHERE channel = $1")
        .bind(channel.as_str())
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO price_tiers (channel, min_credits, price_cents)
         SELECT $1, m, p FROM UNNEST($2::bigint[], $3::int[]) AS t(m, p)",
    )
    .bind(channel.as_str())
    .bind(&mins)
    .bind(&prices)
    .execute(&mut *tx)
    .await?;
    audit::record(
        &mut *tx,
        staff.audit_actor(),
        None,
        "pricing.tiers",
        json!({ "channel": channel.as_str(), "min_credits": mins, "price_cents": prices }),
    )
    .await?;
    tx.commit().await?;

    let tiers = pricing::tiers(&state.db, channel).await?;
    Ok(Json(
        json!({ "channel": channel, "tiers": tiers_json(&tiers) }),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetClientPrices {
    /// Cents per credit; null or left out = no negotiated price (tiers apply).
    sms_price_cents: Option<i32>,
    email_price_cents: Option<i32>,
}

pub async fn set_client_prices(
    staff: Staff<staff_perm::ManagePricing>,
    State(state): State<AppState>,
    Path(client_id): Path<Uuid>,
    Json(req): Json<SetClientPrices>,
) -> Result<Json<Value>, AppError> {
    for price in [req.sms_price_cents, req.email_price_cents]
        .into_iter()
        .flatten()
    {
        if !(1..=100_000).contains(&price) {
            return Err(AppError::BadRequest(
                "prices must be 1 to 100000 cents per credit".into(),
            ));
        }
    }
    let mut tx = state.db.begin().await?;
    let updated = sqlx::query(
        "UPDATE clients SET sms_price_cents = $2, email_price_cents = $3 WHERE id = $1",
    )
    .bind(client_id)
    .bind(req.sms_price_cents)
    .bind(req.email_price_cents)
    .execute(&mut *tx)
    .await?;
    if updated.rows_affected() == 0 {
        return Err(AppError::NotFound("client not found".into()));
    }
    audit::record(
        &mut *tx,
        staff.audit_actor(),
        Some(client_id),
        "pricing.client",
        json!({ "sms_price_cents": req.sms_price_cents, "email_price_cents": req.email_price_cents }),
    )
    .await?;
    tx.commit().await?;
    Ok(Json(json!({
        "sms_price_cents": req.sms_price_cents,
        "email_price_cents": req.email_price_cents,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tier(min_credits: i64, price_cents: i32) -> Tier {
        Tier {
            min_credits,
            price_cents,
        }
    }

    #[test]
    fn tier_lists_are_checked() {
        let mut ok = vec![tier(50_001, 40), tier(1, 60), tier(500_001, 35)];
        assert!(check_tiers(&mut ok).is_ok());
        assert_eq!(ok[0].min_credits, 1, "sorted by volume");
        assert!(check_tiers(&mut [tier(1, 60), tier(1, 50)]).is_err());
        assert!(check_tiers(&mut [tier(1, 40), tier(1000, 60)])
            .unwrap_err()
            .contains("costs more"));
        assert!(check_tiers(&mut [tier(0, 40)]).is_err());
        assert!(check_tiers(&mut [tier(1, 0)]).is_err());
        assert!(check_tiers(&mut []).is_ok(), "no tiers = default price");
    }
}
