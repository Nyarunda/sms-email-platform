//! Delivery reports: did the message actually ARRIVE?
//!
//! "sent" only means the provider accepted a message. Later the network or
//! mailbox reports what really happened, and these endpoints record it:
//!
//!   POST /webhooks/africastalking/{secret}   SMS delivery reports (form fields)
//!   POST /webhooks/ses/{secret}              Amazon SES events via Amazon SNS
//!
//! and the staff tools for the do-not-send list:
//!
//!   GET    /admin/suppressions                       ?recipient= to look one up
//!   DELETE /admin/suppressions/{channel}/{recipient} e.g. after the person fixed their mailbox
//!
//! SECURITY
//!   * The secret in the URL (DELIVERY_WEBHOOK_SECRET) is compared in constant
//!     time; without it the endpoints answer 404. It's hidden from request logs.
//!   * A forged report can only change a message's delivery label (never money:
//!     undelivered SMS are charged by the network, so they're not refunded).
//!   * SES/SNS: only the configured topic (SES_SNS_TOPIC_ARN) is accepted, and
//!     subscription confirmations only follow https://sns.<region>.amazonaws.com links.
//!     Full SNS signature checking is a planned addition.

use std::collections::HashMap;

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::{Form, Json};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::audit;
use crate::auth::{constant_time_eq, Staff};
use crate::error::AppError;
use crate::models::Channel;
use crate::permissions::staff_perm;
use crate::timestamp::Timestamp;
use crate::webhooks::enqueue_message_events;
use crate::AppState;

/// 404 unless the secret is configured and matches.
pub(crate) fn check_secret(state: &AppState, given: &str) -> Result<(), AppError> {
    let expected = &state.config.delivery_webhook_secret;
    if expected.is_empty() || !constant_time_eq(given.as_bytes(), expected.as_bytes()) {
        return Err(AppError::NotFound("not found".into()));
    }
    Ok(())
}

/// Records a delivery result for the message with this provider id, and
/// queues the matching webhook event. Returns how many messages matched.
///
/// The FIRST final result wins (a late "failed" can't undo "delivered"),
/// except a spam complaint, which can follow a delivery and always counts.
pub(crate) async fn record_delivery(
    state: &AppState,
    channel: Channel,
    provider_id: &str,
    status: &str,
    detail: Option<&str>,
) -> Result<usize, AppError> {
    let mut tx = state.db.begin().await?;
    let ids: Vec<i64> = sqlx::query_scalar(
        "UPDATE messages
         SET delivery_status = $3, delivery_detail = $4,
             delivered_at = CASE WHEN $3 = 'delivered' THEN now() ELSE delivered_at END
         WHERE provider_message_id = $1 AND channel = $2
           AND (delivery_status IS NULL
                OR ($3 = 'complained' AND delivery_status <> 'complained'))
         RETURNING id",
    )
    .bind(provider_id)
    .bind(channel.as_str())
    .bind(status)
    .bind(detail.map(|d| d.chars().take(300).collect::<String>()))
    .fetch_all(&mut *tx)
    .await?;
    enqueue_message_events(&mut *tx, &ids, &format!("message.{status}")).await?;
    tx.commit().await?;
    Ok(ids.len())
}

async fn suppress(
    state: &AppState,
    channel: Channel,
    recipient: &str,
    reason: &str,
    detail: &str,
) -> Result<(), AppError> {
    sqlx::query(
        "INSERT INTO suppressions (channel, recipient, reason, detail) VALUES ($1, $2, $3, $4)
         ON CONFLICT (channel, recipient) DO UPDATE SET reason = EXCLUDED.reason, detail = EXCLUDED.detail",
    )
    .bind(channel.as_str())
    .bind(recipient)
    .bind(reason)
    .bind(detail.chars().take(300).collect::<String>())
    .execute(&state.db)
    .await?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Africa's Talking: POST form fields id, status, phoneNumber, failureReason...
// ---------------------------------------------------------------------------

pub async fn africastalking_report(
    State(state): State<AppState>,
    Path(secret): Path<String>,
    Form(fields): Form<HashMap<String, String>>,
) -> Result<Json<Value>, AppError> {
    check_secret(&state, &secret)?;
    let Some(provider_id) = fields.get("id").filter(|id| !id.is_empty()) else {
        return Err(AppError::BadRequest("missing id".into()));
    };
    let status = fields.get("status").map(String::as_str).unwrap_or_default();
    // Success = on the handset. Failed/Rejected = final failure.
    // Sent/Submitted/Buffered are steps along the way: nothing to record yet.
    let (label, detail) = match status {
        "Success" => ("delivered", None),
        "Failed" | "Rejected" => (
            "undelivered",
            Some(format!(
                "{status}: {}",
                fields
                    .get("failureReason")
                    .map(String::as_str)
                    .unwrap_or("no reason given")
            )),
        ),
        _ => return Ok(Json(json!({ "recorded": false, "status": status }))),
    };
    let matched =
        record_delivery(&state, Channel::Sms, provider_id, label, detail.as_deref()).await?;
    Ok(Json(json!({ "recorded": matched > 0 })))
}

// ---------------------------------------------------------------------------
// Amazon SES -> SNS: a JSON envelope whose "Message" is the SES event as text
// ---------------------------------------------------------------------------

pub async fn ses_event(
    State(state): State<AppState>,
    Path(secret): Path<String>,
    body: Bytes,
) -> Result<Json<Value>, AppError> {
    check_secret(&state, &secret)?;
    // SNS sends Content-Type text/plain, so the body is parsed by hand.
    let envelope: Value = serde_json::from_slice(&body)
        .map_err(|_| AppError::BadRequest("expected an SNS JSON message".into()))?;
    if let Some(expected) = state.config.ses_sns_topic_arn.as_deref() {
        if envelope["TopicArn"].as_str() != Some(expected) {
            return Err(AppError::Forbidden("unexpected SNS topic".into()));
        }
    }

    match envelope["Type"].as_str() {
        Some("SubscriptionConfirmation") => {
            let url = envelope["SubscribeURL"].as_str().unwrap_or_default();
            let parsed = reqwest::Url::parse(url)
                .map_err(|_| AppError::BadRequest("bad SubscribeURL".into()))?;
            let host = parsed.host_str().unwrap_or_default();
            if parsed.scheme() != "https"
                || !host.starts_with("sns.")
                || !host.ends_with(".amazonaws.com")
            {
                return Err(AppError::BadRequest(
                    "SubscribeURL must be an Amazon SNS https link".into(),
                ));
            }
            state
                .webhook_http
                .get(parsed)
                .send()
                .await
                .and_then(|r| r.error_for_status())
                .map_err(|e| {
                    AppError::Internal(format!("couldn't confirm the SNS subscription: {e}"))
                })?;
            tracing::info!("confirmed the SES/SNS subscription");
            Ok(Json(json!({ "confirmed": true })))
        }
        Some("Notification") => {
            let message: Value = envelope["Message"]
                .as_str()
                .and_then(|m| serde_json::from_str(m).ok())
                .ok_or_else(|| AppError::BadRequest("SNS Message is not SES JSON".into()))?;
            let recorded = handle_ses_event(&state, &message).await?;
            Ok(Json(json!({ "recorded": recorded })))
        }
        _ => Ok(Json(json!({ "recorded": false }))),
    }
}

/// Returns how many messages were updated.
async fn handle_ses_event(state: &AppState, event: &Value) -> Result<usize, AppError> {
    let kind = event["eventType"]
        .as_str()
        .or_else(|| event["notificationType"].as_str())
        .unwrap_or_default();
    let Some(message_id) = event["mail"]["messageId"].as_str() else {
        return Ok(0);
    };
    let emails = |list: &Value, field: &str| -> Vec<String> {
        list.as_array()
            .map(|items| {
                items
                    .iter()
                    .filter_map(|r| r[field].as_str())
                    .map(|e| e.trim().to_lowercase())
                    .collect()
            })
            .unwrap_or_default()
    };

    match kind {
        "Delivery" => record_delivery(state, Channel::Email, message_id, "delivered", None).await,
        "Bounce" => {
            let bounce = &event["bounce"];
            let bounce_type = bounce["bounceType"].as_str().unwrap_or("Undetermined");
            let sub_type = bounce["bounceSubType"].as_str().unwrap_or("");
            let detail = format!("{bounce_type} bounce {sub_type}")
                .trim()
                .to_string();
            if bounce_type == "Permanent" {
                // The address doesn't exist: never send to it again (any company).
                for email in emails(&bounce["bouncedRecipients"], "emailAddress") {
                    suppress(state, Channel::Email, &email, "bounce", &detail).await?;
                }
                record_delivery(state, Channel::Email, message_id, "bounced", Some(&detail)).await
            } else {
                // Mailbox full, server busy...: may work next time.
                record_delivery(
                    state,
                    Channel::Email,
                    message_id,
                    "undelivered",
                    Some(&detail),
                )
                .await
            }
        }
        "Complaint" => {
            // The person pressed "report spam": stop emailing them.
            for email in emails(&event["complaint"]["complainedRecipients"], "emailAddress") {
                suppress(state, Channel::Email, &email, "complaint", "marked as spam").await?;
            }
            record_delivery(
                state,
                Channel::Email,
                message_id,
                "complained",
                Some("marked as spam"),
            )
            .await
        }
        "Reject" | "Rendering Failure" => {
            record_delivery(state, Channel::Email, message_id, "undelivered", Some(kind)).await
        }
        _ => Ok(0),
    }
}

// ---------------------------------------------------------------------------
// Staff: the do-not-send list
// ---------------------------------------------------------------------------

#[derive(Serialize, sqlx::FromRow)]
pub struct SuppressionView {
    channel: String,
    recipient: String,
    reason: String,
    detail: Option<String>,
    created_at: Timestamp,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SuppressionSearch {
    recipient: Option<String>,
}

pub async fn list_suppressions(
    _staff: Staff<staff_perm::UpdateClients>,
    State(state): State<AppState>,
    Query(q): Query<SuppressionSearch>,
) -> Result<Json<Vec<SuppressionView>>, AppError> {
    let recipient = q.recipient.as_deref().map(|r| r.trim().to_lowercase());
    let rows = sqlx::query_as::<_, SuppressionView>(
        "SELECT channel, recipient, reason, detail, created_at FROM suppressions
         WHERE $1::text IS NULL OR recipient = $1
         ORDER BY created_at DESC LIMIT 200",
    )
    .bind(&recipient)
    .fetch_all(&state.db)
    .await?;
    Ok(Json(rows))
}

pub async fn remove_suppression(
    staff: Staff<staff_perm::UpdateClients>,
    State(state): State<AppState>,
    Path((channel, recipient)): Path<(String, String)>,
) -> Result<StatusCode, AppError> {
    let channel = Channel::parse(&channel)
        .ok_or_else(|| AppError::BadRequest("channel must be sms or email".into()))?;
    let recipient = recipient.trim().to_lowercase();
    let mut tx = state.db.begin().await?;
    let removed = sqlx::query("DELETE FROM suppressions WHERE channel = $1 AND recipient = $2")
        .bind(channel.as_str())
        .bind(&recipient)
        .execute(&mut *tx)
        .await?;
    if removed.rows_affected() == 0 {
        return Err(AppError::NotFound("not on the suppression list".into()));
    }
    audit::record(
        &mut *tx,
        staff.audit_actor(),
        None,
        "suppression.removed",
        json!({ "channel": channel.as_str(), "recipient": recipient }),
    )
    .await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}
