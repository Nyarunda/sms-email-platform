//! What a credit costs.
//!
//! Three sources, checked in this order:
//!   1. A NEGOTIATED PRICE for this company (clients.sms_price_cents /
//!      email_price_cents), set by staff for big customers.
//!   2. PRICE TIERS: "from 50,000 credits, 40 cents each". The highest tier
//!      whose minimum fits the purchase applies, so buying more at once
//!      costs less per credit.
//!   3. The DEFAULT price from SMS_PRICE_CENTS / EMAIL_PRICE_CENTS.
//!
//! Prices are whole cents per credit (KES 0.35 = 35). The total is rounded UP
//! to whole shillings, because M-Pesa has no cents.

use serde::Serialize;
use sqlx::PgPool;
use uuid::Uuid;

use crate::config::Config;
use crate::models::Channel;

/// A quote for buying `credits` credits.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Quote {
    pub channel: Channel,
    pub credits: i64,
    pub price_cents_per_credit: i64,
    /// What decided the price: "negotiated", "tier" or "default".
    pub basis: &'static str,
    pub amount_kes: i64,
}

/// Whole shillings, rounded up.
pub fn amount_kes(price_cents_per_credit: i64, credits: i64) -> i64 {
    (credits * price_cents_per_credit + 99) / 100
}

/// The tier that applies to a purchase: the highest minimum <= credits.
/// `tiers` are (min_credits, price_cents) in any order.
pub fn tier_price(tiers: &[(i64, i32)], credits: i64) -> Option<i64> {
    tiers
        .iter()
        .filter(|(min, _)| *min <= credits)
        .max_by_key(|(min, _)| *min)
        .map(|(_, price)| i64::from(*price))
}

pub fn default_price(config: &Config, channel: Channel) -> i64 {
    match channel {
        Channel::Sms => config.sms_price_cents,
        Channel::Email => config.email_price_cents,
        Channel::Whatsapp => config.whatsapp_price_cents,
    }
}

pub async fn tiers(db: &PgPool, channel: Channel) -> Result<Vec<(i64, i32)>, sqlx::Error> {
    sqlx::query_as(
        "SELECT min_credits, price_cents FROM price_tiers WHERE channel = $1 ORDER BY min_credits",
    )
    .bind(channel.as_str())
    .fetch_all(db)
    .await
}

/// The negotiated price for a company, if staff set one.
pub async fn negotiated(
    db: &PgPool,
    client_id: Uuid,
    channel: Channel,
) -> Result<Option<i64>, sqlx::Error> {
    let column = match channel {
        Channel::Sms => "sms_price_cents",
        Channel::Email => "email_price_cents",
        Channel::Whatsapp => "whatsapp_price_cents",
    };
    // `column` is one of two fixed names, never user input.
    let sql = format!("SELECT {column} FROM clients WHERE id = $1");
    let price: Option<Option<i32>> = sqlx::query_scalar(&sql)
        .bind(client_id)
        .fetch_optional(db)
        .await?;
    Ok(price.flatten().map(i64::from))
}

pub async fn quote(
    db: &PgPool,
    config: &Config,
    client_id: Uuid,
    channel: Channel,
    credits: i64,
) -> Result<Quote, sqlx::Error> {
    let (price, basis) = match negotiated(db, client_id, channel).await? {
        Some(price) => (price, "negotiated"),
        None => match tier_price(&tiers(db, channel).await?, credits) {
            Some(price) => (price, "tier"),
            None => (default_price(config, channel), "default"),
        },
    };
    Ok(Quote {
        channel,
        credits,
        price_cents_per_credit: price,
        basis,
        amount_kes: amount_kes(price, credits),
    })
}

/// The other direction, for Paybill: someone paid `amount_kes`; how many
/// credits does that buy? Uses the same rules, choosing the best tier the
/// amount reaches. Rounds credits DOWN (we never give more than was paid for).
pub fn credits_for_amount_with(
    negotiated: Option<i64>,
    tiers: &[(i64, i32)],
    default: i64,
    amount_kes: i64,
) -> (i64, i64, &'static str) {
    let cents = amount_kes * 100;
    if let Some(price) = negotiated {
        return (cents / price, price, "negotiated");
    }
    let mut by_size: Vec<(i64, i64)> = tiers.iter().map(|(m, p)| (*m, i64::from(*p))).collect();
    by_size.sort_by_key(|(min, _)| std::cmp::Reverse(*min));
    for (min, price) in by_size {
        let credits = cents / price;
        if credits >= min {
            return (credits, price, "tier");
        }
    }
    (cents / default, default, "default")
}

pub async fn credits_for_amount(
    db: &PgPool,
    config: &Config,
    client_id: Uuid,
    channel: Channel,
    amount_kes: i64,
) -> Result<(i64, i64, &'static str), sqlx::Error> {
    let negotiated = negotiated(db, client_id, channel).await?;
    let tiers = tiers(db, channel).await?;
    Ok(credits_for_amount_with(
        negotiated,
        &tiers,
        default_price(config, channel),
        amount_kes,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn amounts_round_up_to_whole_shillings() {
        assert_eq!(amount_kes(80, 1000), 800);
        assert_eq!(amount_kes(80, 1), 1);
        assert_eq!(amount_kes(35, 3), 2); // KES 1.05 -> 2
        assert_eq!(amount_kes(5, 1001), 51);
    }

    #[test]
    fn the_highest_fitting_tier_applies() {
        let tiers = [(1, 60), (50_001, 40), (500_001, 35), (2_000_001, 25)];
        assert_eq!(tier_price(&tiers, 10), Some(60));
        assert_eq!(tier_price(&tiers, 50_000), Some(60));
        assert_eq!(tier_price(&tiers, 50_001), Some(40));
        assert_eq!(tier_price(&tiers, 3_000_000), Some(25));
        // Tiers starting above the purchase don't apply.
        assert_eq!(tier_price(&[(1000, 50)], 999), None);
        assert_eq!(tier_price(&[], 5), None);
    }

    #[test]
    fn paybill_amounts_buy_the_best_tier_they_reach() {
        let tiers = [(1, 60), (50_001, 40)];
        // KES 600 at 60 cents = 1,000 credits.
        assert_eq!(
            credits_for_amount_with(None, &tiers, 80, 600),
            (1000, 60, "tier")
        );
        // KES 20,000 at 40 cents = 50,000 credits: not quite tier 2, so 60 cents.
        assert_eq!(credits_for_amount_with(None, &tiers, 80, 20_000).1, 60);
        // KES 20,001 at 40 cents = 50,002 credits: reaches tier 2.
        assert_eq!(
            credits_for_amount_with(None, &tiers, 80, 20_001),
            (50_002, 40, "tier")
        );
        // Negotiated beats tiers; no tiers = default; credits round down.
        assert_eq!(
            credits_for_amount_with(Some(30), &tiers, 80, 100),
            (333, 30, "negotiated")
        );
        assert_eq!(
            credits_for_amount_with(None, &[], 80, 1),
            (1, 80, "default")
        );
        assert_eq!(
            credits_for_amount_with(None, &[(10, 60)], 80, 1),
            (1, 80, "default")
        );
    }
}
