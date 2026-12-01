//! Two-way SMS: people texting companies.
//!
//! Africa's Talking forwards each incoming SMS to
//! `POST /webhooks/africastalking-inbound/{secret}` (form fields from, to,
//! text, id, linkId). We decide which company it's for:
//!
//! 1. The number it was sent TO is one of ours (`inbound_numbers`).
//! 2. A DEDICATED number belongs to one company.
//! 3. On a SHARED shortcode, the first word is the KEYWORD ("ACME yes").
//!
//! Then:
//!   * "STOP" (or UNSUBSCRIBE, END, QUIT, STOPALL), optionally followed by
//!     the keyword on a shared code, opts the sender out of that company's
//!     messages (their contact is marked opted out; sends skip them).
//!   * A keyword with a group SUBSCRIBES the sender to it.
//!   * A keyword with an auto-reply answers them (charged like any SMS).
//!   * The company gets a "message.received" webhook and sees the message
//!     in `GET /v1/inbound`.
//!
//!   * Someone answering one of the company's SMS surveys gets the next
//!     question instead (see routes/flows.rs).
//!
//! Company: GET /v1/inbound, GET /v1/inbound-numbers,
//!          GET|POST /v1/keywords, DELETE /v1/keywords/{id}
//! Staff:   GET|POST /admin/inbound-numbers

use std::collections::HashMap;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::{Form, Json};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::audit;
use crate::auth::{Member, Staff};
use crate::error::{is_unique_violation, AppError};
use crate::models::Channel;
use crate::permissions::{perm, staff_perm};
use crate::sending::{self, NewBatch, NewMessage};
use crate::sms_segments::sms_segments;
use crate::timestamp::Timestamp;
use crate::validation::normalize_phone;
use crate::AppState;

const STOP_WORDS: [&str; 5] = ["STOP", "UNSUBSCRIBE", "END", "QUIT", "STOPALL"];

/// Shortcodes are digits ("22384"); long numbers are normalised phones.
pub fn normalize_number(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if (3..=8).contains(&trimmed.len()) && trimmed.chars().all(|c| c.is_ascii_digit()) {
        return Some(trimmed.to_string());
    }
    normalize_phone(trimmed)
}

/// Splits "  acme   Yes please" into ("ACME", "Yes please").
pub fn first_word(text: &str) -> (String, &str) {
    let text = text.trim();
    match text.split_once(char::is_whitespace) {
        Some((word, rest)) => (word.to_ascii_uppercase(), rest.trim()),
        None => (text.to_ascii_uppercase(), ""),
    }
}

// ---------------------------------------------------------------------------
// The webhook
// ---------------------------------------------------------------------------

pub async fn africastalking_inbound(
    State(state): State<AppState>,
    Path(secret): Path<String>,
    Form(fields): Form<HashMap<String, String>>,
) -> Result<Json<Value>, AppError> {
    super::delivery::check_secret(&state, &secret)?;
    let get = |name: &str| fields.get(name).map(|v| v.trim()).filter(|v| !v.is_empty());
    let (Some(to), Some(from)) = (get("to"), get("from")) else {
        return Err(AppError::BadRequest("missing to or from".into()));
    };
    let outcome = receive(
        &state,
        to,
        from,
        get("text").unwrap_or(""),
        get("id"),
        get("linkId"),
    )
    .await?;
    Ok(Json(json!({ "received": true, "action": outcome })))
}

/// Records and acts on one incoming SMS. Public so the tests can call it.
pub async fn receive(
    state: &AppState,
    to: &str,
    from: &str,
    text: &str,
    provider_id: Option<&str>,
    link_id: Option<&str>,
) -> Result<&'static str, AppError> {
    let number = normalize_number(to).unwrap_or_else(|| to.to_string());
    let from_number = normalize_phone(from).unwrap_or_else(|| from.to_string());
    let text: String = text.chars().take(1600).collect();

    let owner: Option<Option<Uuid>> =
        sqlx::query_scalar("SELECT client_id FROM inbound_numbers WHERE number = $1")
            .bind(&number)
            .fetch_optional(&state.db)
            .await?;
    let (word, rest) = first_word(&text);
    let is_stop = STOP_WORDS.contains(&word.as_str());
    // On a shared code the keyword is the first word ("ACME hi"), or the
    // second after STOP ("STOP ACME").
    let keyword_text = if is_stop {
        first_word(rest).0
    } else {
        word.clone()
    };

    let keyword: Option<(Uuid, Uuid, Option<String>, Option<Uuid>)> = sqlx::query_as(
        "SELECT id, client_id, auto_reply, subscribe_group_id FROM keywords
         WHERE number = $1 AND keyword = $2 AND is_active",
    )
    .bind(&number)
    .bind(&keyword_text)
    .fetch_optional(&state.db)
    .await?;
    // A premium on-demand service on this code and keyword?
    let premium: Option<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT id, client_id FROM premium_services
         WHERE number = $1 AND keyword = $2 AND kind = 'on_demand' AND is_active",
    )
    .bind(&number)
    .bind(&keyword_text)
    .fetch_optional(&state.db)
    .await?;
    let client_id = match (&owner, &keyword, &premium) {
        (Some(Some(dedicated)), _, _) => Some(*dedicated),
        (_, Some((_, keyword_client, _, _)), _) => Some(*keyword_client),
        (_, _, Some((_, premium_client))) => Some(*premium_client),
        _ => None,
    };
    let premium_service = premium.filter(|p| Some(p.1) == client_id).map(|p| p.0);
    // On a dedicated number a keyword only counts if it's the owner's.
    let keyword = keyword.filter(|k| Some(k.1) == client_id);

    let action = match client_id {
        None => "unmatched",
        Some(_) if is_stop => "opted_out",
        Some(_) if keyword.as_ref().is_some_and(|k| k.3.is_some()) => "subscribed",
        Some(_) => "received",
    };

    let mut tx = state.db.begin().await?;
    let inbound_id: Option<i64> = sqlx::query_scalar(
        "INSERT INTO inbound_messages (client_id, number, from_number, text, keyword_id, action, provider_message_id, link_id, premium_service_id)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
         ON CONFLICT (provider_message_id) DO NOTHING
         RETURNING id",
    )
    .bind(client_id)
    .bind(&number)
    .bind(&from_number)
    .bind(&text)
    .bind(keyword.as_ref().map(|k| k.0))
    .bind(action)
    .bind(provider_id)
    .bind(link_id)
    .bind(premium_service)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(inbound_id) = inbound_id else {
        return Ok("duplicate");
    };
    let Some(client_id) = client_id else {
        tx.commit().await?;
        return Ok(action);
    };

    // The sender as a contact of this company (created if new).
    let contact_id: Uuid = sqlx::query_scalar(
        "INSERT INTO contacts (client_id, phone) VALUES ($1, $2)
         ON CONFLICT (client_id, phone) WHERE phone IS NOT NULL
         DO UPDATE SET updated_at = now()
         RETURNING id",
    )
    .bind(client_id)
    .bind(&from_number)
    .fetch_one(&mut *tx)
    .await?;
    match action {
        "opted_out" => {
            sqlx::query("UPDATE contacts SET opted_out = TRUE, updated_at = now() WHERE id = $1")
                .bind(contact_id)
                .execute(&mut *tx)
                .await?;
        }
        "subscribed" => {
            if let Some(group_id) = keyword.as_ref().and_then(|k| k.3) {
                sqlx::query(
                    "INSERT INTO contact_group_members (group_id, contact_id) VALUES ($1, $2)
                     ON CONFLICT DO NOTHING",
                )
                .bind(group_id)
                .bind(contact_id)
                .execute(&mut *tx)
                .await?;
                // Subscribing again after a STOP means they want messages again.
                sqlx::query("UPDATE contacts SET opted_out = FALSE WHERE id = $1")
                    .bind(contact_id)
                    .execute(&mut *tx)
                    .await?;
            }
        }
        _ => {}
    }
    crate::webhooks::enqueue_inbound_event(&mut *tx, inbound_id).await?;
    tx.commit().await?;

    // Someone answering an SMS survey: the answer is the text after the
    // keyword on a shared code, or the whole text on a dedicated number.
    if action == "received" {
        let answer = if keyword.is_some() { rest } else { text.trim() };
        match super::flows::continue_sms_survey(state, client_id, &from_number, &number, answer)
            .await
        {
            Ok(true) => return Ok(action),
            Ok(false) => {}
            Err(err) => tracing::warn!("survey reply for inbound {inbound_id} failed: {err:?}"),
        }
    }

    // Auto-reply (not after STOP): charged to the company like any SMS. If
    // they're out of credits the reply is skipped; the message is still kept.
    if action != "opted_out" {
        if let Some(reply) = keyword.as_ref().and_then(|k| k.2.clone()) {
            let batch = NewBatch {
                channel: Channel::Sms,
                // Replies come FROM the number they texted.
                sender_id: Some(number.clone()),
                from_address: None,
                urgent: true,
                wa_template_id: None,
                wa_params: None,
                subject: None,
                messages: vec![NewMessage::plain(from_number.clone(), sms_segments(&reply))],
                body: reply,
                body_html: None,
                hold: None,
                premium: None,
            };
            if let Err(err) = sending::queue_batch(state, client_id, None, batch).await {
                tracing::warn!("auto-reply for inbound {inbound_id} not sent: {err:?}");
            }
        }
    }
    Ok(action)
}

// ---------------------------------------------------------------------------
// Company side
// ---------------------------------------------------------------------------

#[derive(Serialize, sqlx::FromRow)]
pub struct InboundView {
    id: i64,
    number: String,
    from_number: String,
    text: String,
    keyword: Option<String>,
    action: String,
    received_at: Timestamp,
    /// "sms" or "whatsapp" (WhatsApp ids start with "wamid.").
    channel: String,
    /// A premium-rate message: answer it from the Premium SMS page.
    premium: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InboxParams {
    limit: Option<i64>,
    /// Older pages: messages before this id.
    before_id: Option<i64>,
    /// One person's messages (any phone format).
    from: Option<String>,
}

pub(crate) async fn list_inbound(
    client: Member<perm::BatchesRead>,
    State(state): State<AppState>,
    Query(params): Query<InboxParams>,
) -> Result<Json<Vec<InboundView>>, AppError> {
    let from = match params
        .from
        .as_deref()
        .map(str::trim)
        .filter(|f| !f.is_empty())
    {
        None => None,
        Some(raw) => Some(normalize_phone(raw).ok_or_else(|| {
            AppError::BadRequest("from must be a phone number, e.g. 0712345678".into())
        })?),
    };
    let rows = sqlx::query_as::<_, InboundView>(
        "SELECT i.id, i.number, i.from_number, i.text, k.keyword, i.action, i.received_at,
                CASE WHEN i.provider_message_id LIKE 'wamid.%' THEN 'whatsapp' ELSE 'sms' END AS channel,
                i.premium_service_id IS NOT NULL AS premium
         FROM inbound_messages i LEFT JOIN keywords k ON k.id = i.keyword_id
         WHERE i.client_id = $1
           AND ($3::bigint IS NULL OR i.id < $3)
           AND ($4::text IS NULL OR i.from_number = $4)
         ORDER BY i.id DESC LIMIT $2",
    )
    .bind(client.client_id)
    .bind(params.limit.unwrap_or(50).clamp(1, 200))
    .bind(params.before_id)
    .bind(from)
    .fetch_all(&state.db)
    .await?;
    Ok(Json(rows))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReplyRequest {
    message: String,
}

/// Longest reply: three SMS parts.
const MAX_REPLY: usize = 459;

/// Answers an SMS someone sent in, FROM the number they texted, so their
/// phone keeps the conversation together. Charged like any SMS.
pub async fn reply(
    client: Member<perm::SmsSend>,
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Json(req): Json<ReplyRequest>,
) -> Result<(StatusCode, Json<Value>), AppError> {
    let row: Option<(String, String, Option<String>, bool)> = sqlx::query_as(
        "SELECT number, from_number, provider_message_id, premium_service_id IS NOT NULL
         FROM inbound_messages WHERE id = $1 AND client_id = $2",
    )
    .bind(id)
    .bind(client.client_id)
    .fetch_optional(&state.db)
    .await?;
    let (number, from_number, provider_id, premium) =
        row.ok_or_else(|| AppError::NotFound("message not found".into()))?;
    if provider_id.is_some_and(|p| p.starts_with("wamid.")) {
        return Err(AppError::BadRequest(
            "WhatsApp needs an approved template to message people: send one from the WhatsApp page"
                .into(),
        ));
    }
    if premium {
        return Err(AppError::BadRequest(
            "this came in on a premium service: answer it from the Premium SMS page".into(),
        ));
    }
    let text = req.message.trim().to_string();
    if text.is_empty() || text.chars().count() > MAX_REPLY || text.contains('\0') {
        return Err(AppError::BadRequest(format!(
            "message must be 1-{MAX_REPLY} characters"
        )));
    }
    let batch = NewBatch {
        channel: Channel::Sms,
        sender_id: Some(number.clone()),
        from_address: None,
        urgent: true,
        wa_template_id: None,
        wa_params: None,
        subject: None,
        messages: vec![NewMessage::plain(from_number.clone(), sms_segments(&text))],
        body: text,
        body_html: None,
        hold: None,
        premium: None,
    };
    let result = sending::queue_batch(&state, client.client_id, None, batch).await?;
    audit::record(
        &state.db,
        client.audit_actor(),
        Some(client.client_id),
        "inbound.reply",
        json!({ "inbound_id": id, "to": from_number, "from": number }),
    )
    .await?;
    Ok((StatusCode::ACCEPTED, Json(result)))
}

/// Numbers this company can use: its dedicated ones, and shared shortcodes
/// (where it needs a keyword).
pub async fn list_numbers(
    client: Member<perm::AccountRead>,
    State(state): State<AppState>,
) -> Result<Json<Value>, AppError> {
    let rows: Vec<(String, String, bool)> = sqlx::query_as(
        "SELECT number, kind, client_id IS NOT NULL FROM inbound_numbers
         WHERE client_id = $1 OR client_id IS NULL ORDER BY number",
    )
    .bind(client.client_id)
    .fetch_all(&state.db)
    .await?;
    let list: Vec<Value> = rows
        .into_iter()
        .map(|(number, kind, dedicated)| {
            json!({ "number": number, "kind": kind, "dedicated": dedicated })
        })
        .collect();
    Ok(Json(Value::Array(list)))
}

#[derive(Serialize, sqlx::FromRow)]
pub struct KeywordView {
    id: Uuid,
    number: String,
    keyword: String,
    auto_reply: Option<String>,
    subscribe_group_id: Option<Uuid>,
    is_active: bool,
    /// How many messages it has received (votes, entries, sign-ups).
    messages: i64,
    created_at: Timestamp,
}

pub async fn list_keywords(
    client: Member<perm::AccountRead>,
    State(state): State<AppState>,
) -> Result<Json<Vec<KeywordView>>, AppError> {
    let rows = sqlx::query_as::<_, KeywordView>(
        "SELECT k.id, k.number, k.keyword, k.auto_reply, k.subscribe_group_id, k.is_active,
                (SELECT COUNT(*) FROM inbound_messages i WHERE i.keyword_id = k.id) AS messages,
                k.created_at
         FROM keywords k WHERE k.client_id = $1 ORDER BY k.number, k.keyword",
    )
    .bind(client.client_id)
    .fetch_all(&state.db)
    .await?;
    Ok(Json(rows))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewKeyword {
    number: String,
    keyword: String,
    auto_reply: Option<String>,
    subscribe_group_id: Option<Uuid>,
}

pub async fn create_keyword(
    client: Member<perm::ContactsManage>,
    State(state): State<AppState>,
    Json(req): Json<NewKeyword>,
) -> Result<(StatusCode, Json<Value>), AppError> {
    let number = normalize_number(&req.number)
        .ok_or_else(|| AppError::BadRequest("number is not a shortcode or phone number".into()))?;
    let keyword = req.keyword.trim().to_ascii_uppercase();
    if !(2..=20).contains(&keyword.len()) || !keyword.chars().all(|c| c.is_ascii_alphanumeric()) {
        return Err(AppError::BadRequest(
            "keyword must be 2-20 letters or digits".into(),
        ));
    }
    if STOP_WORDS.contains(&keyword.as_str()) || keyword == "HELP" {
        return Err(AppError::BadRequest(format!("{keyword} is reserved")));
    }
    // The number must be shared, or dedicated to THIS company.
    let owner: Option<Option<Uuid>> =
        sqlx::query_scalar("SELECT client_id FROM inbound_numbers WHERE number = $1")
            .bind(&number)
            .fetch_optional(&state.db)
            .await?;
    match owner {
        Some(None) => {}
        Some(Some(owner)) if owner == client.client_id => {}
        _ => return Err(AppError::NotFound("number not found".into())),
    }
    let auto_reply = req
        .auto_reply
        .as_deref()
        .map(str::trim)
        .filter(|r| !r.is_empty());
    if auto_reply.is_some_and(|r| r.chars().count() > 459) {
        return Err(AppError::BadRequest(
            "auto_reply can be at most 459 characters (3 SMS)".into(),
        ));
    }
    if let Some(group_id) = req.subscribe_group_id {
        let ours: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM contact_groups WHERE id = $1 AND client_id = $2)",
        )
        .bind(group_id)
        .bind(client.client_id)
        .fetch_one(&state.db)
        .await?;
        if !ours {
            return Err(AppError::NotFound("group not found".into()));
        }
    }
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO keywords (number, keyword, client_id, auto_reply, subscribe_group_id)
         VALUES ($1, $2, $3, $4, $5) RETURNING id",
    )
    .bind(&number)
    .bind(&keyword)
    .bind(client.client_id)
    .bind(auto_reply)
    .bind(req.subscribe_group_id)
    .fetch_one(&state.db)
    .await
    .map_err(|err| {
        if is_unique_violation(&err) {
            AppError::Conflict(format!("{keyword} is already taken on {number}"))
        } else {
            err.into()
        }
    })?;
    audit::record(
        &state.db,
        client.audit_actor(),
        Some(client.client_id),
        "keyword.create",
        json!({ "keyword_id": id, "number": number, "keyword": keyword }),
    )
    .await?;
    Ok((
        StatusCode::CREATED,
        Json(
            json!({ "id": id, "number": number, "keyword": keyword, "auto_reply": auto_reply,
                     "subscribe_group_id": req.subscribe_group_id }),
        ),
    ))
}

pub async fn delete_keyword(
    client: Member<perm::ContactsManage>,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, AppError> {
    // Kept (switched off) so past messages still show their keyword.
    let updated = sqlx::query(
        "UPDATE keywords SET is_active = FALSE WHERE id = $1 AND client_id = $2 AND is_active",
    )
    .bind(id)
    .bind(client.client_id)
    .execute(&state.db)
    .await?;
    if updated.rows_affected() == 0 {
        return Err(AppError::NotFound("keyword not found".into()));
    }
    // Free the word for others: rename the switched-off row out of the way.
    sqlx::query("UPDATE keywords SET keyword = left(keyword, 11) || upper(substr(md5(id::text), 1, 8)) WHERE id = $1")
        .bind(id)
        .execute(&state.db)
        .await?;
    Ok(Json(json!({ "deleted": true })))
}

// ---------------------------------------------------------------------------
// Staff: the numbers we rent
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NumberRequest {
    number: String,
    kind: String,
    /// A company for a dedicated number; leave out for a shared shortcode.
    client_id: Option<Uuid>,
}

pub async fn admin_list_numbers(
    _staff: Staff<staff_perm::UpdateClients>,
    State(state): State<AppState>,
) -> Result<Json<Value>, AppError> {
    let rows: Vec<(String, String, Option<Uuid>)> =
        sqlx::query_as("SELECT number, kind, client_id FROM inbound_numbers ORDER BY number")
            .fetch_all(&state.db)
            .await?;
    let list: Vec<Value> = rows
        .into_iter()
        .map(|(number, kind, client_id)| json!({ "number": number, "kind": kind, "client_id": client_id }))
        .collect();
    Ok(Json(Value::Array(list)))
}

/// Adds a number, or changes who it belongs to.
pub async fn admin_set_number(
    staff: Staff<staff_perm::UpdateClients>,
    State(state): State<AppState>,
    Json(req): Json<NumberRequest>,
) -> Result<Json<Value>, AppError> {
    let number = normalize_number(&req.number)
        .ok_or_else(|| AppError::BadRequest("number is not a shortcode or phone number".into()))?;
    if !matches!(req.kind.as_str(), "shortcode" | "longcode") {
        return Err(AppError::BadRequest(
            "kind must be shortcode or longcode".into(),
        ));
    }
    sqlx::query(
        "INSERT INTO inbound_numbers (number, kind, client_id) VALUES ($1, $2, $3)
         ON CONFLICT (number) DO UPDATE SET kind = EXCLUDED.kind, client_id = EXCLUDED.client_id",
    )
    .bind(&number)
    .bind(&req.kind)
    .bind(req.client_id)
    .execute(&state.db)
    .await
    .map_err(|err| match &err {
        sqlx::Error::Database(db) if db.is_foreign_key_violation() => {
            AppError::NotFound("client not found".into())
        }
        _ => err.into(),
    })?;
    audit::record(
        &state.db,
        staff.audit_actor(),
        req.client_id,
        "inbound_number.set",
        json!({ "number": number, "kind": req.kind, "client_id": req.client_id }),
    )
    .await?;
    Ok(Json(
        json!({ "number": number, "kind": req.kind, "client_id": req.client_id }),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_and_keywords() {
        assert_eq!(normalize_number("22384").as_deref(), Some("22384"));
        assert_eq!(
            normalize_number(" 0712345678 ").as_deref(),
            normalize_phone("0712345678").as_deref()
        );
        assert_eq!(
            first_word("  acme   Yes please "),
            ("ACME".to_string(), "Yes please")
        );
        assert_eq!(first_word("stop"), ("STOP".to_string(), ""));
        assert_eq!(first_word(""), (String::new(), ""));
    }
}
