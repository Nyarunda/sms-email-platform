//! Low-balance alerts.
//!
//! Every minute this checks every client's balances against two lines:
//!   * "warning"  (almost low) — e.g. 500 credits left
//!   * "critical" (low)        — e.g. 100 credits left
//!
//! When a balance crosses a line going DOWN, we:
//!   1. save a notification (the client can see it via GET /v1/account/notifications)
//!   2. email the client's contact address
//!
//! We remember the last level we alerted about (`sms_alert_level`), so the
//! client gets ONE "warning" email and ONE "critical" email, not one every
//! minute. A top-up resets the level so future drops are alerted again.

use std::time::Duration;

use tokio::sync::watch;
use tracing::{error, info, warn};
use uuid::Uuid;

use crate::error::AppError;
use crate::models::Channel;
use crate::worker::sleep_or_stop;
use crate::AppState;

const CHECK_EVERY: Duration = Duration::from_secs(60);

pub async fn run(state: AppState, mut stop: watch::Receiver<bool>) {
    info!("balance alert checker started");
    loop {
        if *stop.borrow() {
            break;
        }
        if let Err(err) = check_all_clients(&state).await {
            error!("balance alert check failed: {err:?}");
        }
        // Sender ID approvals: reminders before they expire, and expiry.
        if let Err(err) = crate::routes::sender_ids::check_expiries(&state).await {
            error!("sender ID expiry check failed: {err:?}");
        }
        // Sends waiting for approval too long are rejected (and refunded).
        if let Err(err) = crate::routes::approvals::expire_pending(&state).await {
            error!("approval expiry failed: {err:?}");
        }
        // USSD sessions and SMS surveys nobody is answering any more.
        if let Err(err) = crate::routes::flows::expire_sessions(&state).await {
            error!("flow session expiry failed: {err:?}");
        }
        // Postpaid: last month's invoices, and reminders for overdue ones.
        if let Err(err) = crate::routes::invoices::run_billing(&state).await {
            error!("invoice run failed: {err:?}");
        }
        sleep_or_stop(&mut stop, CHECK_EVERY).await;
    }
    info!("balance alert checker stopped");
}

#[derive(sqlx::FromRow)]
struct ClientBalances {
    id: Uuid,
    name: String,
    contact_email: String,
    sms_credits: i64,
    email_credits: i64,
    sms_warning_at: i64,
    sms_critical_at: i64,
    email_warning_at: i64,
    email_critical_at: i64,
    whatsapp_credits: i64,
    whatsapp_warning_at: i64,
    whatsapp_critical_at: i64,
    whatsapp_alert_level: String,
    /// Has it ever bought or used WhatsApp credits? (No alerts otherwise.)
    uses_whatsapp: bool,
    sms_alert_level: String,
    email_alert_level: String,
}

/// Public so the tests can run one check on demand.
pub async fn check_all_clients(state: &AppState) -> Result<(), AppError> {
    // Only load clients that are low now, or were low last time we checked.
    let clients: Vec<ClientBalances> = sqlx::query_as(
        // For postpaid companies "credits" here means what they can still
        // use: their balance plus their credit limit (0 for prepaid).
        "SELECT id, name, contact_email,
                sms_credits + sms_credit_limit AS sms_credits,
                email_credits + email_credit_limit AS email_credits,
                sms_warning_at, sms_critical_at, email_warning_at, email_critical_at,
                sms_alert_level, email_alert_level,
                whatsapp_credits, whatsapp_warning_at, whatsapp_critical_at, whatsapp_alert_level,
                EXISTS (SELECT 1 FROM credit_transactions t
                        WHERE t.client_id = clients.id AND t.channel = 'whatsapp') AS uses_whatsapp
         FROM clients
         WHERE is_active
           AND (sms_credits + sms_credit_limit <= sms_warning_at
                OR email_credits + email_credit_limit <= email_warning_at
                OR (whatsapp_credits <= whatsapp_warning_at AND EXISTS (
                        SELECT 1 FROM credit_transactions t
                        WHERE t.client_id = clients.id AND t.channel = 'whatsapp'))
                OR sms_alert_level <> 'none' OR email_alert_level <> 'none'
                OR whatsapp_alert_level <> 'none')",
    )
    .fetch_all(&state.db)
    .await?;

    for c in &clients {
        let sms_level = level_for(c.sms_credits, c.sms_warning_at, c.sms_critical_at);
        update_level(
            state,
            c,
            Channel::Sms,
            c.sms_credits,
            &c.sms_alert_level,
            sms_level,
        )
        .await?;

        // WhatsApp: only for companies that have used it (most won't have).
        if c.uses_whatsapp {
            let whatsapp_level = level_for(
                c.whatsapp_credits,
                c.whatsapp_warning_at,
                c.whatsapp_critical_at,
            );
            update_level(
                state,
                c,
                Channel::Whatsapp,
                c.whatsapp_credits,
                &c.whatsapp_alert_level,
                whatsapp_level,
            )
            .await?;
        }

        let email_level = level_for(c.email_credits, c.email_warning_at, c.email_critical_at);
        update_level(
            state,
            c,
            Channel::Email,
            c.email_credits,
            &c.email_alert_level,
            email_level,
        )
        .await?;
    }
    Ok(())
}

/// Which level is this balance at right now?
pub fn level_for(balance: i64, warning_at: i64, critical_at: i64) -> &'static str {
    if balance <= critical_at {
        "critical"
    } else if balance <= warning_at {
        "warning"
    } else {
        "none"
    }
}

/// Turns a level into a number so we can ask "did it get worse?".
fn severity(level: &str) -> u8 {
    match level {
        "critical" => 2,
        "warning" => 1,
        _ => 0,
    }
}

async fn update_level(
    state: &AppState,
    client: &ClientBalances,
    channel: Channel,
    balance: i64,
    old_level: &str,
    new_level: &'static str,
) -> Result<(), AppError> {
    if old_level == new_level {
        return Ok(()); // nothing changed
    }

    // Save the new level, but ONLY if nobody else changed it since we read it.
    // If you run 3 copies of the app, all 3 run this check. Only one of them
    // will see `rows_affected() == 1`, so the client gets ONE email, not three.
    let col = channel.alert_level_column();
    let result = sqlx::query(&format!(
        "UPDATE clients SET {col} = $2 WHERE id = $1 AND {col} = $3"
    ))
    .bind(client.id)
    .bind(new_level)
    .bind(old_level)
    .execute(&state.db)
    .await?;

    if result.rows_affected() == 0 {
        return Ok(()); // another copy of the app handled it
    }

    // Balance went UP (e.g. after a top-up): just remember that, no alert.
    if severity(new_level) <= severity(old_level) {
        return Ok(());
    }

    // Balance went DOWN past a line: tell the client.
    let channel_name = channel.as_str().to_uppercase();
    let (kind, subject, text) = if new_level == "critical" {
        (
            "low_balance_critical",
            format!("Action needed: your {channel_name} balance is low"),
            format!(
                "Hello {},\n\nYour {channel_name} balance is LOW: only {balance} credits left.\n\
                 Sending will stop when it reaches 0. Please top up now to avoid interruption.\n",
                client.name
            ),
        )
    } else {
        (
            "low_balance_warning",
            format!("Heads up: your {channel_name} balance is running low"),
            format!(
                "Hello {},\n\nYour {channel_name} balance is getting low: {balance} credits left.\n\
                 Consider topping up soon.\n",
                client.name
            ),
        )
    };

    sqlx::query("INSERT INTO notifications (client_id, kind, message) VALUES ($1, $2, $3)")
        .bind(client.id)
        .bind(kind)
        .bind(&text)
        .execute(&state.db)
        .await?;

    // Alert emails are free for the client (they come from us, not from their wallet).
    if let Err(err) = state
        .providers
        .send_email(
            &state.db,
            &state.secrets,
            &client.contact_email,
            &subject,
            &text,
            None,
        )
        .await
        .result
    {
        // The notification is already saved, so the client still sees it in the dashboard.
        warn!(
            "could not email low-balance alert to {}: {}",
            client.contact_email, err.message
        );
    }

    info!(
        "sent {kind} alert to client {} ({})",
        client.id,
        channel.as_str()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels() {
        assert_eq!(level_for(1000, 500, 100), "none");
        assert_eq!(level_for(500, 500, 100), "warning");
        assert_eq!(level_for(101, 500, 100), "warning");
        assert_eq!(level_for(100, 500, 100), "critical");
        assert_eq!(level_for(0, 500, 100), "critical");
    }

    #[test]
    fn severity_order() {
        assert!(severity("critical") > severity("warning"));
        assert!(severity("warning") > severity("none"));
    }
}
