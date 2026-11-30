//! WhatsApp: templates, sending, and Meta's webhook.
//!
//!   GET  /v1/whatsapp/templates                 this company's templates
//!   POST /v1/whatsapp/templates                 submit one to Meta for approval
//!   POST /v1/whatsapp/templates/{id}/refresh    ask Meta for its status now
//!   POST /v1/whatsapp                           send an approved template
//!   GET|POST /webhooks/whatsapp/{account_id}    Meta: verification, delivery
//!                                               statuses, and replies
//!
//! PRICE: a message costs WHATSAPP_<CATEGORY>_CREDITS WhatsApp credits
//! (marketing more than utility/authentication), charged when queued and
//! refunded if it finally fails, exactly like SMS and email.
//!
//! REPLIES: when someone answers on WhatsApp, the reply goes to the company
//! that most recently messaged that number (within 24 hours: WhatsApp's
//! customer-service window), as a "message.received" webhook and in
//! GET /v1/inbound.

use std::collections::HashMap;

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::Sha256;
use uuid::Uuid;

use crate::audit;
use crate::auth::{constant_time_eq, Member};
use crate::error::{is_unique_violation, AppError};
use crate::models::Channel;
use crate::permissions::perm;
use crate::routing::decrypt_secret;
use crate::sending::{self, NewBatch, NewMessage};
use crate::timestamp::Timestamp;
use crate::whatsapp::{count_params, render};
use crate::AppState;

const MAX_RECIPIENTS: usize = 10_000;

// ---------------------------------------------------------------------------
// Templates
// ---------------------------------------------------------------------------

#[derive(Serialize, sqlx::FromRow)]
pub struct TemplateView {
    id: Uuid,
    name: String,
    language: String,
    category: String,
    body: String,
    param_count: i32,
    status: String,
    rejection_reason: Option<String>,
    created_at: Timestamp,
}

const TEMPLATE_COLUMNS: &str =
    "id, name, language, category, body, param_count, status, rejection_reason, created_at";

pub async fn list_templates(
    client: Member<perm::AccountRead>,
    State(state): State<AppState>,
) -> Result<Json<Vec<TemplateView>>, AppError> {
    let sql = format!(
        "SELECT {TEMPLATE_COLUMNS} FROM whatsapp_templates WHERE client_id = $1 ORDER BY name, language"
    );
    let rows = sqlx::query_as::<_, TemplateView>(&sql)
        .bind(client.client_id)
        .fetch_all(&state.db)
        .await?;
    Ok(Json(rows))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewTemplate {
    /// Lower-case letters, digits and _, e.g. "order_shipped".
    name: String,
    /// e.g. "en", "en_US", "sw".
    language: String,
    /// marketing | utility | authentication
    category: String,
    /// The text, with {{1}}, {{2}}... where values go.
    body: String,
    /// One example value per placeholder (Meta's reviewers need them).
    #[serde(default)]
    examples: Vec<String>,
}

pub async fn create_template(
    client: Member<perm::WhatsappSend>,
    State(state): State<AppState>,
    Json(req): Json<NewTemplate>,
) -> Result<(StatusCode, Json<TemplateView>), AppError> {
    let name = req.name.trim().to_string();
    if name.is_empty()
        || name.len() > 40
        || !name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
    {
        return Err(AppError::BadRequest(
            "name must be 1-40 lower-case letters, digits or _".into(),
        ));
    }
    let language = req.language.trim().to_string();
    let language_ok = match language.split_once('_') {
        None => language.len() == 2 && language.chars().all(|c| c.is_ascii_lowercase()),
        Some((l, r)) => {
            l.len() == 2
                && l.chars().all(|c| c.is_ascii_lowercase())
                && r.len() == 2
                && r.chars().all(|c| c.is_ascii_uppercase())
        }
    };
    if !language_ok {
        return Err(AppError::BadRequest(
            "language must look like en, sw or en_US".into(),
        ));
    }
    if !matches!(
        req.category.as_str(),
        "marketing" | "utility" | "authentication"
    ) {
        return Err(AppError::BadRequest(
            "category must be marketing, utility or authentication".into(),
        ));
    }
    let body = req.body.trim().to_string();
    if body.is_empty() || body.chars().count() > 1024 {
        return Err(AppError::BadRequest(
            "body must be 1-1024 characters".into(),
        ));
    }
    let param_count = count_params(&body).ok_or_else(|| {
        AppError::BadRequest(
            "placeholders must be {{1}}, {{2}}... in order, with none skipped".into(),
        )
    })?;
    if param_count > 20 {
        return Err(AppError::BadRequest("at most 20 placeholders".into()));
    }
    if req.examples.len() != param_count {
        return Err(AppError::BadRequest(format!(
            "give one example per placeholder ({param_count})"
        )));
    }
    // Unique on the platform's WhatsApp account: prefix with the company.
    let meta_name = format!("c{}_{name}", &client.client_id.simple().to_string()[..8]);

    let (account_id, provider) = state
        .providers
        .primary_whatsapp(&state.db, &state.secrets)
        .await;
    let (provider_id, template_state) = provider
        .submit_template(&meta_name, &language, &req.category, &body, &req.examples)
        .await
        .map_err(AppError::BadRequest)?;

    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO whatsapp_templates
             (client_id, name, meta_name, language, category, body, param_count, status,
              rejection_reason, provider_template_id, provider_account_id)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11) RETURNING id",
    )
    .bind(client.client_id)
    .bind(&name)
    .bind(&meta_name)
    .bind(&language)
    .bind(&req.category)
    .bind(&body)
    .bind(param_count as i32)
    .bind(&template_state.status)
    .bind(&template_state.rejection_reason)
    .bind(&provider_id)
    .bind(account_id)
    .fetch_one(&state.db)
    .await
    .map_err(|err| {
        if is_unique_violation(&err) {
            AppError::Conflict(format!("you already have a template {name} in {language}"))
        } else {
            err.into()
        }
    })?;
    audit::record(
        &state.db,
        client.audit_actor(),
        Some(client.client_id),
        "whatsapp.template_submit",
        json!({ "template_id": id, "name": name, "language": language, "category": req.category }),
    )
    .await?;
    let sql = format!("SELECT {TEMPLATE_COLUMNS} FROM whatsapp_templates WHERE id = $1");
    let row = sqlx::query_as::<_, TemplateView>(&sql)
        .bind(id)
        .fetch_one(&state.db)
        .await?;
    Ok((StatusCode::CREATED, Json(row)))
}

pub async fn refresh_template(
    client: Member<perm::WhatsappSend>,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<TemplateView>, AppError> {
    let provider_id: Option<Option<String>> = sqlx::query_scalar(
        "SELECT provider_template_id FROM whatsapp_templates WHERE id = $1 AND client_id = $2",
    )
    .bind(id)
    .bind(client.client_id)
    .fetch_optional(&state.db)
    .await?;
    let provider_id = provider_id
        .ok_or_else(|| AppError::NotFound("template not found".into()))?
        .ok_or_else(|| AppError::Conflict("this template was never registered with Meta".into()))?;
    let (_, provider) = state
        .providers
        .primary_whatsapp(&state.db, &state.secrets)
        .await;
    let template_state = provider
        .template_state(&provider_id)
        .await
        .map_err(AppError::BadRequest)?;
    sqlx::query(
        "UPDATE whatsapp_templates SET status = $2, rejection_reason = $3, updated_at = now() WHERE id = $1",
    )
    .bind(id)
    .bind(&template_state.status)
    .bind(&template_state.rejection_reason)
    .execute(&state.db)
    .await?;
    let sql = format!("SELECT {TEMPLATE_COLUMNS} FROM whatsapp_templates WHERE id = $1");
    Ok(Json(
        sqlx::query_as::<_, TemplateView>(&sql)
            .bind(id)
            .fetch_one(&state.db)
            .await?,
    ))
}

// ---------------------------------------------------------------------------
// POST /v1/whatsapp
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SendWhatsapp {
    to: Vec<String>,
    template_id: Uuid,
    /// Values for {{1}}, {{2}}... shared by everyone.
    #[serde(default)]
    params: Vec<String>,
    /// Personalised values for some recipients: {"+2547...": ["Jane", "42"]}.
    #[serde(default)]
    per_recipient: HashMap<String, Vec<String>>,
}

fn check_values(values: &[String], expected: usize, whose: &str) -> Result<(), AppError> {
    if values.len() != expected {
        return Err(AppError::BadRequest(format!(
            "{whose}: this template needs {expected} value(s), got {}",
            values.len()
        )));
    }
    if values
        .iter()
        .any(|v| v.trim().is_empty() || v.chars().count() > 1024 || v.contains('\n'))
    {
        return Err(AppError::BadRequest(format!(
            "{whose}: values must be 1-1024 characters on one line"
        )));
    }
    Ok(())
}

pub async fn send(
    client: Member<perm::WhatsappSend>,
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<SendWhatsapp>,
) -> Result<(StatusCode, Json<Value>), AppError> {
    let template: Option<(String, String, i32, String)> = sqlx::query_as(
        "SELECT status, body, param_count, category FROM whatsapp_templates WHERE id = $1 AND client_id = $2",
    )
    .bind(req.template_id)
    .bind(client.client_id)
    .fetch_optional(&state.db)
    .await?;
    let (status, body, param_count, category) =
        template.ok_or_else(|| AppError::NotFound("template not found".into()))?;
    if status != "approved" {
        return Err(AppError::BadRequest(format!(
            "this template is {status}; only templates Meta has approved can be sent"
        )));
    }
    let credits_each = match category.as_str() {
        "marketing" => state.config.whatsapp_marketing_credits,
        "authentication" => state.config.whatsapp_authentication_credits,
        _ => state.config.whatsapp_utility_credits,
    };
    let expected = param_count as usize;
    let recipients = sending::normalize_recipients(Channel::Whatsapp, req.to)?;
    if recipients.is_empty() || recipients.len() > MAX_RECIPIENTS {
        return Err(AppError::BadRequest(format!(
            "send to 1-{MAX_RECIPIENTS} numbers"
        )));
    }
    if req.per_recipient.is_empty() {
        check_values(&req.params, expected, "params")?;
    }
    let mut personal: HashMap<String, Vec<String>> = HashMap::new();
    for (number, values) in req.per_recipient {
        let number = crate::validation::normalize_phone(&number).ok_or_else(|| {
            AppError::BadRequest(format!("per_recipient: {number} isn't a phone number"))
        })?;
        check_values(&values, expected, &number)?;
        personal.insert(number, values);
    }
    let shared_ok = req.params.len() == expected;
    let messages = recipients
        .into_iter()
        .map(|number| {
            let own = personal.remove(&number);
            if own.is_none() && !shared_ok {
                return Err(AppError::BadRequest(format!(
                    "{number} has no values: give params, or per_recipient for every number"
                )));
            }
            let mut message = NewMessage::plain(number, credits_each);
            if let Some(values) = own {
                message.body = Some(render(&body, &values));
                message.wa_params = Some(values);
            }
            Ok(message)
        })
        .collect::<Result<Vec<_>, AppError>>()?;

    let mut batch = NewBatch {
        channel: Channel::Whatsapp,
        sender_id: None,
        from_address: None,
        urgent: false,
        wa_template_id: Some(req.template_id),
        wa_params: shared_ok.then(|| req.params.clone()),
        subject: None,
        body: render(&body, &req.params),
        body_html: None,
        messages,
        hold: None,
        premium: None,
    };
    batch.hold = super::approvals::hold_for(&state, &client, batch.messages.len()).await?;
    let key = super::idempotency_key(&headers)?;
    let response = sending::queue_batch(&state, client.client_id, key, batch).await?;
    Ok((StatusCode::ACCEPTED, Json(response)))
}

// ---------------------------------------------------------------------------
// Meta's webhook
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
pub struct Verification {
    #[serde(rename = "hub.mode")]
    mode: Option<String>,
    #[serde(rename = "hub.verify_token")]
    verify_token: Option<String>,
    #[serde(rename = "hub.challenge")]
    challenge: Option<String>,
}

async fn account_secret(state: &AppState, account_id: Uuid) -> Option<Value> {
    let stored: Option<Option<String>> = sqlx::query_scalar(
        "SELECT secret_encrypted FROM provider_accounts WHERE id = $1 AND channel = 'whatsapp'",
    )
    .bind(account_id)
    .fetch_optional(&state.db)
    .await
    .ok()?;
    decrypt_secret(&state.secrets, account_id, stored?.as_deref()).ok()
}

/// Meta checks the URL once when you register it: echo the challenge if the
/// verify token matches the account's.
pub async fn verify_webhook(
    State(state): State<AppState>,
    Path(account_id): Path<Uuid>,
    Query(q): Query<Verification>,
) -> Response {
    let expected = account_secret(&state, account_id)
        .await
        .and_then(|s| s["verify_token"].as_str().map(String::from));
    match (q.mode.as_deref(), q.verify_token, q.challenge, expected) {
        (Some("subscribe"), Some(given), Some(challenge), Some(expected))
            if constant_time_eq(given.as_bytes(), expected.as_bytes()) =>
        {
            challenge.into_response()
        }
        _ => StatusCode::FORBIDDEN.into_response(),
    }
}

/// `X-Hub-Signature-256: sha256=<hex HMAC of the body with the app secret>`.
pub fn signature_ok(app_secret: &str, body: &[u8], header: Option<&str>) -> bool {
    let Some(hex_sig) = header.and_then(|h| h.strip_prefix("sha256=")) else {
        return false;
    };
    let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(app_secret.as_bytes()) else {
        return false;
    };
    mac.update(body);
    let expected = hex::encode(mac.finalize().into_bytes());
    constant_time_eq(expected.as_bytes(), hex_sig.as_bytes())
}

pub async fn webhook(
    State(state): State<AppState>,
    Path(account_id): Path<Uuid>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>, AppError> {
    let app_secret = account_secret(&state, account_id)
        .await
        .and_then(|s| s["app_secret"].as_str().map(String::from))
        .ok_or_else(|| AppError::NotFound("not found".into()))?;
    let header = headers
        .get("x-hub-signature-256")
        .and_then(|v| v.to_str().ok());
    if !signature_ok(&app_secret, &body, header) {
        return Err(AppError::NotFound("not found".into()));
    }
    let payload: Value = serde_json::from_slice(&body)
        .map_err(|_| AppError::BadRequest("unreadable body".into()))?;
    let (statuses, replies) = handle_webhook(&state, &payload).await?;
    Ok(Json(json!({ "statuses": statuses, "replies": replies })))
}

/// Applies delivery statuses and stores replies. Public for the tests.
/// Returns (statuses recorded, replies stored).
pub async fn handle_webhook(state: &AppState, payload: &Value) -> Result<(usize, usize), AppError> {
    let mut statuses = 0;
    let mut replies = 0;
    let changes = payload["entry"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|entry| entry["changes"].as_array().into_iter().flatten());
    for change in changes {
        let value = &change["value"];
        for status in value["statuses"].as_array().into_iter().flatten() {
            let Some(id) = status["id"].as_str() else {
                continue;
            };
            let detail = status["errors"][0]["title"].as_str().map(String::from);
            // "read" also means it arrived; "sent" is just a step along the way.
            let label = match status["status"].as_str().unwrap_or("") {
                "delivered" | "read" => "delivered",
                "failed" => "undelivered",
                _ => continue,
            };
            statuses += super::delivery::record_delivery(
                state,
                Channel::Whatsapp,
                id,
                label,
                detail.as_deref(),
            )
            .await?;
        }
        for message in value["messages"].as_array().into_iter().flatten() {
            let (Some(from), Some(id)) = (message["from"].as_str(), message["id"].as_str()) else {
                continue;
            };
            let text = message["text"]["body"]
                .as_str()
                .or(message["button"]["text"].as_str())
                .unwrap_or("[non-text message]");
            let phone = format!("+{}", from.trim_start_matches('+'));
            let number = format!(
                "whatsapp:{}",
                value["metadata"]["display_phone_number"]
                    .as_str()
                    .unwrap_or("")
            );
            // The company that most recently messaged this person (24 h window).
            let client_id: Option<Uuid> = sqlx::query_scalar(
                "SELECT client_id FROM messages
                 WHERE channel = 'whatsapp' AND recipient = $1 AND created_at > now() - interval '24 hours'
                 ORDER BY created_at DESC LIMIT 1",
            )
            .bind(&phone)
            .fetch_optional(&state.db)
            .await?;
            let action = if client_id.is_some() {
                "received"
            } else {
                "unmatched"
            };
            let mut tx = state.db.begin().await?;
            let inbound: Option<i64> = sqlx::query_scalar(
                "INSERT INTO inbound_messages (client_id, number, from_number, text, action, provider_message_id)
                 VALUES ($1, $2, $3, $4, $5, $6)
                 ON CONFLICT (provider_message_id) DO NOTHING
                 RETURNING id",
            )
            .bind(client_id)
            .bind(&number)
            .bind(&phone)
            .bind(text.chars().take(1600).collect::<String>())
            .bind(action)
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?;
            if let Some(inbound_id) = inbound {
                crate::webhooks::enqueue_inbound_event(&mut *tx, inbound_id).await?;
                replies += 1;
            }
            tx.commit().await?;
        }
    }
    Ok((statuses, replies))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn webhook_signatures() {
        let body = br#"{"entry":[]}"#;
        let mut mac = Hmac::<Sha256>::new_from_slice(b"app-secret").unwrap();
        mac.update(body);
        let good = format!("sha256={}", hex::encode(mac.finalize().into_bytes()));
        assert!(signature_ok("app-secret", body, Some(&good)));
        assert!(!signature_ok("other-secret", body, Some(&good)));
        assert!(!signature_ok("app-secret", b"changed", Some(&good)));
        assert!(!signature_ok("app-secret", body, None));
        assert!(!signature_ok("app-secret", body, Some("md5=abc")));
    }
}
