//! Credits ("the wallet"): top-ups, charges and refunds.
//!
//! THE MOST IMPORTANT RULES IN THIS FILE:
//!
//! 1. Every balance change happens inside a DATABASE TRANSACTION.
//!    A transaction is "all or nothing": either every step succeeds, or none
//!    of them happen. So we can never take credits without creating the
//!    messages, or create messages without taking credits.
//!
//! 2. We check-and-subtract in ONE SQL statement:
//!    `UPDATE ... SET credits = credits - 10 WHERE credits >= 10`
//!    If two requests arrive at the same moment, the database handles them one
//!    at a time, so a client with 10 credits can never send 20 messages.
//!    (The wrong way: read the balance in Rust, compare, then write it back.
//!    Two requests can both read "10" before either writes. That's a "race
//!    condition", and it's how platforms lose money.)
//!
//! 3. Every change is also written to `credit_transactions`, like a bank
//!    statement, so balances can always be explained and audited.

use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

use serde_json::json;

use crate::audit::{self, Actor};
use crate::error::{is_unique_violation, AppError};
use crate::models::Channel;

/// Takes `amount` credits from a client. Fails with `InsufficientCredits`
/// if they don't have enough. Returns the new balance.
///
/// It takes a `Transaction` (not the pool) because the caller must also
/// create the messages in the SAME transaction.
pub async fn debit(
    tx: &mut Transaction<'_, Postgres>,
    client_id: Uuid,
    channel: Channel,
    amount: i64,
    reference: &str,
) -> Result<i64, AppError> {
    let col = channel.credits_column();
    // Postpaid companies may go down to minus their credit limit; prepaid
    // companies have a limit of 0. (Fixed column names, never user input.)
    let limit = match channel {
        Channel::Sms => "sms_credit_limit",
        Channel::Email => "email_credit_limit",
        Channel::Whatsapp => "whatsapp_credit_limit",
    };

    // Subtract only if the balance (plus any credit limit) is big enough.
    // RETURNING gives us the new value. If it's too small, no row matches and
    // we get `None`.
    let sql = format!(
        "UPDATE clients SET {col} = {col} - $2 WHERE id = $1 AND {col} + {limit} >= $2 RETURNING {col}"
    );
    let new_balance: Option<i64> = sqlx::query_scalar(&sql)
        .bind(client_id)
        .bind(amount)
        .fetch_optional(&mut **tx)
        .await?;

    match new_balance {
        Some(balance) => {
            record(
                tx,
                client_id,
                channel,
                "debit",
                -amount,
                balance,
                Some(reference),
                None,
            )
            .await?;
            Ok(balance)
        }
        None => {
            // Find out how much they DO have, to give a helpful error message.
            let available: i64 = sqlx::query_scalar(&format!(
                "SELECT {col} + {limit} FROM clients WHERE id = $1"
            ))
            .bind(client_id)
            .fetch_one(&mut **tx)
            .await?;
            Err(AppError::InsufficientCredits {
                channel: channel.as_str(),
                needed: amount,
                available,
            })
        }
    }
}

/// Gives credits back, e.g. when a message permanently failed to send.
pub async fn refund(
    tx: &mut Transaction<'_, Postgres>,
    client_id: Uuid,
    channel: Channel,
    amount: i64,
    reference: &str,
) -> Result<i64, AppError> {
    let col = channel.credits_column();
    let sql = format!("UPDATE clients SET {col} = {col} + $2 WHERE id = $1 RETURNING {col}");
    let balance: i64 = sqlx::query_scalar(&sql)
        .bind(client_id)
        .bind(amount)
        .fetch_one(&mut **tx)
        .await?;
    record(
        tx,
        client_id,
        channel,
        "refund",
        amount,
        balance,
        Some(reference),
        None,
    )
    .await?;
    Ok(balance)
}

/// Adds purchased credits to a client. Returns the new balance.
///
/// `payment_reference` is the ID from the payment (bank, card, mobile money).
/// The database refuses to record the same reference twice, so even if a
/// payment notification arrives twice, the client is only credited once.
pub async fn top_up(
    db: &PgPool,
    client_id: Uuid,
    channel: Channel,
    credits: i64,
    amount_paid_cents: i64,
    payment_reference: &str,
    actor: Actor,
) -> Result<i64, AppError> {
    let mut tx = db.begin().await?;
    let new_balance = top_up_in_tx(
        &mut tx,
        client_id,
        channel,
        credits,
        amount_paid_cents,
        payment_reference,
        actor,
    )
    .await?;
    tx.commit().await?;
    Ok(new_balance)
}

/// The same as `top_up`, inside a transaction the caller already opened
/// (M-Pesa settlement uses this so "payment marked paid" and "credits added"
/// happen together or not at all).
#[allow(clippy::too_many_arguments)]
pub async fn top_up_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    client_id: Uuid,
    channel: Channel,
    credits: i64,
    amount_paid_cents: i64,
    payment_reference: &str,
    actor: Actor,
) -> Result<i64, AppError> {
    if credits <= 0 {
        return Err(AppError::BadRequest(
            "credits must be greater than 0".into(),
        ));
    }
    if amount_paid_cents < 0 {
        return Err(AppError::BadRequest(
            "amount_paid_cents cannot be negative".into(),
        ));
    }
    if payment_reference.trim().is_empty() {
        return Err(AppError::BadRequest("payment_reference is required".into()));
    }

    let col = channel.credits_column();
    let level = channel.alert_level_column();
    let warn = channel.warning_column();

    // Add the credits. If the new balance is above the "warning" line, also
    // reset the alert level so the client gets alerted again next time it runs low.
    // (Inside SET, column names refer to the OLD values from before this update.)
    let sql = format!(
        "UPDATE clients
         SET {col} = {col} + $2,
             {level} = CASE WHEN {col} + $2 > {warn} THEN 'none' ELSE {level} END
         WHERE id = $1
         RETURNING {col}"
    );
    let new_balance: Option<i64> = sqlx::query_scalar(&sql)
        .bind(client_id)
        .bind(credits)
        .fetch_optional(&mut **tx)
        .await?;
    let new_balance = new_balance.ok_or_else(|| AppError::NotFound("client not found".into()))?;

    record(
        &mut *tx, // re-borrow so `tx` can still be used below
        client_id,
        channel,
        "topup",
        credits,
        new_balance,
        Some(payment_reference.trim()),
        Some(amount_paid_cents),
    )
    .await
    .map_err(|err| {
        if is_unique_violation(&err) {
            // The unique index on top-up references fired: this payment was already recorded.
            // Returning an error here also cancels the transaction, so no credits are added.
            AppError::Conflict("this payment_reference was already recorded".into())
        } else {
            AppError::from(err)
        }
    })?;

    // The audit entry is written in the SAME transaction: credits can never be
    // added without a record of who added them.
    audit::record(
        &mut **tx,
        actor,
        Some(client_id),
        "topup.create",
        json!({
            "channel": channel.as_str(),
            "credits": credits,
            "amount_paid_cents": amount_paid_cents,
            "payment_reference": payment_reference.trim(),
            "new_balance": new_balance,
        }),
    )
    .await?;

    Ok(new_balance)
}

/// Writes one line to the credit_transactions "bank statement".
#[allow(clippy::too_many_arguments)]
async fn record(
    tx: &mut Transaction<'_, Postgres>,
    client_id: Uuid,
    channel: Channel,
    kind: &str,
    amount: i64,
    balance_after: i64,
    reference: Option<&str>,
    amount_paid_cents: Option<i64>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO credit_transactions
            (client_id, channel, kind, amount, balance_after, reference, amount_paid_cents)
         VALUES ($1, $2, $3, $4, $5, $6, $7)",
    )
    .bind(client_id)
    .bind(channel.as_str())
    .bind(kind)
    .bind(amount)
    .bind(balance_after)
    .bind(reference)
    .bind(amount_paid_cents)
    .execute(&mut **tx)
    .await?;
    Ok(())
}
