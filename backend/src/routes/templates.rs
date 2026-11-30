//! Reusable message templates.
//!
//!   POST   /v1/templates                create
//!   GET    /v1/templates                list (?channel=sms)
//!   GET    /v1/templates/{id}
//!   PATCH  /v1/templates/{id}
//!   DELETE /v1/templates/{id}
//!   POST   /v1/templates/{id}/preview   fill in the placeholders for one
//!                                       contact (or sample values) and show
//!                                       the exact text and price
//!
//! Templates are checked when saved, so a broken placeholder is caught by
//! the person writing it, not at 6 a.m. when a scheduled send runs.

use std::collections::HashMap;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::auth::Member;
use crate::error::{is_unique_violation, AppError};
use crate::models::Channel;
use crate::permissions::perm;
use crate::sending::check_content;
use crate::sms_segments::sms_segments;
use crate::templating::{contact_values, Escape, Template};
use crate::timestamp::Timestamp;
use crate::AppState;

#[derive(Serialize, sqlx::FromRow)]
pub struct TemplateView {
    id: Uuid,
    name: String,
    channel: String,
    subject: Option<String>,
    body: String,
    body_html: Option<String>,
    created_at: Timestamp,
    updated_at: Timestamp,
}

const TEMPLATE_COLUMNS: &str =
    "id, name, channel, subject, body, body_html, created_at, updated_at";

fn conflict(err: sqlx::Error) -> AppError {
    if is_unique_violation(&err) {
        AppError::Conflict("a template with this name already exists".into())
    } else {
        err.into()
    }
}

/// Checks the content and that every placeholder is written correctly.
fn check_template(
    channel: Channel,
    name: &str,
    subject: Option<&str>,
    body: &str,
    html: Option<&str>,
) -> Result<(), AppError> {
    if name.trim().is_empty() || name.chars().count() > 100 || name.chars().any(|c| c.is_control())
    {
        return Err(AppError::BadRequest("name must be 1-100 characters".into()));
    }
    check_content(channel, subject, body, html)?;
    for (field, text) in [("body", Some(body)), ("subject", subject), ("html", html)] {
        if let Some(text) = text {
            Template::parse(text).map_err(|e| AppError::BadRequest(format!("{field}: {e}")))?;
        }
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateTemplate {
    name: String,
    channel: Channel,
    subject: Option<String>,
    body: String,
    html: Option<String>,
}

pub async fn create_template(
    client: Member<perm::TemplatesManage>,
    State(state): State<AppState>,
    Json(req): Json<CreateTemplate>,
) -> Result<(StatusCode, Json<TemplateView>), AppError> {
    let subject = req.subject.as_deref().map(str::trim);
    check_template(
        req.channel,
        &req.name,
        subject,
        &req.body,
        req.html.as_deref(),
    )?;
    let template = sqlx::query_as::<_, TemplateView>(&format!(
        "INSERT INTO templates (client_id, name, channel, subject, body, body_html)
         VALUES ($1, $2, $3, $4, $5, $6) RETURNING {TEMPLATE_COLUMNS}"
    ))
    .bind(client.client_id)
    .bind(req.name.trim())
    .bind(req.channel.as_str())
    .bind(subject)
    .bind(&req.body)
    .bind(&req.html)
    .fetch_one(&state.db)
    .await
    .map_err(conflict)?;
    Ok((StatusCode::CREATED, Json(template)))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TemplateFilter {
    channel: Option<Channel>,
}

pub async fn list_templates(
    client: Member<perm::TemplatesManage>,
    State(state): State<AppState>,
    Query(filter): Query<TemplateFilter>,
) -> Result<Json<Vec<TemplateView>>, AppError> {
    let templates = sqlx::query_as::<_, TemplateView>(&format!(
        "SELECT {TEMPLATE_COLUMNS} FROM templates
         WHERE client_id = $1 AND ($2::text IS NULL OR channel = $2)
         ORDER BY lower(name)"
    ))
    .bind(client.client_id)
    .bind(filter.channel.map(Channel::as_str))
    .fetch_all(&state.db)
    .await?;
    Ok(Json(templates))
}

async fn load(state: &AppState, client_id: Uuid, id: Uuid) -> Result<TemplateView, AppError> {
    sqlx::query_as::<_, TemplateView>(&format!(
        "SELECT {TEMPLATE_COLUMNS} FROM templates WHERE id = $1 AND client_id = $2"
    ))
    .bind(id)
    .bind(client_id)
    .fetch_optional(&state.db)
    .await?
    .ok_or_else(|| AppError::NotFound("template not found".into()))
}

pub async fn get_template(
    client: Member<perm::TemplatesManage>,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<TemplateView>, AppError> {
    Ok(Json(load(&state, client.client_id, id).await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateTemplate {
    name: Option<String>,
    subject: Option<String>,
    body: Option<String>,
    /// Send "" to remove the HTML version.
    html: Option<String>,
}

pub async fn update_template(
    client: Member<perm::TemplatesManage>,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(req): Json<UpdateTemplate>,
) -> Result<Json<TemplateView>, AppError> {
    let current = load(&state, client.client_id, id).await?;
    let channel = Channel::parse(&current.channel)
        .ok_or_else(|| AppError::Internal("bad template channel".into()))?;
    let name = req.name.unwrap_or(current.name);
    let subject = req
        .subject
        .map(|s| s.trim().to_string())
        .or(current.subject);
    let body = req.body.unwrap_or(current.body);
    let html = match req.html {
        Some(h) if h.is_empty() => None,
        Some(h) => Some(h),
        None => current.body_html,
    };
    check_template(channel, &name, subject.as_deref(), &body, html.as_deref())?;
    let template = sqlx::query_as::<_, TemplateView>(&format!(
        "UPDATE templates SET name = $3, subject = $4, body = $5, body_html = $6, updated_at = now()
         WHERE id = $1 AND client_id = $2 RETURNING {TEMPLATE_COLUMNS}"
    ))
    .bind(id)
    .bind(client.client_id)
    .bind(name.trim())
    .bind(&subject)
    .bind(&body)
    .bind(&html)
    .fetch_one(&state.db)
    .await
    .map_err(conflict)?;
    Ok(Json(template))
}

pub async fn delete_template(
    client: Member<perm::TemplatesManage>,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, AppError> {
    let deleted = sqlx::query("DELETE FROM templates WHERE id = $1 AND client_id = $2")
        .bind(id)
        .bind(client.client_id)
        .execute(&state.db)
        .await?;
    if deleted.rows_affected() == 0 {
        return Err(AppError::NotFound("template not found".into()));
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct PreviewRequest {
    /// Fill in this contact's values.
    contact_id: Option<Uuid>,
    /// And/or these values (used when the contact doesn't have one).
    #[serde(default)]
    variables: HashMap<String, String>,
}

pub async fn preview_template(
    client: Member<perm::TemplatesManage>,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(req): Json<PreviewRequest>,
) -> Result<Json<Value>, AppError> {
    let template = load(&state, client.client_id, id).await?;
    let mut values = HashMap::new();
    if let Some(contact_id) = req.contact_id {
        let row: Option<(String, Option<String>, Option<String>, Value)> = sqlx::query_as(
            "SELECT name, phone, email, attributes FROM contacts WHERE id = $1 AND client_id = $2",
        )
        .bind(contact_id)
        .bind(client.client_id)
        .fetch_optional(&state.db)
        .await?;
        let (name, phone, email, attributes) =
            row.ok_or_else(|| AppError::NotFound("contact not found".into()))?;
        values = contact_values(&name, phone.as_deref(), email.as_deref(), &attributes);
    }
    let lookup = |key: &str| values.get(key).or_else(|| req.variables.get(key)).cloned();
    let render = |text: &str, escape: Escape| -> Result<String, AppError> {
        Ok(Template::parse(text)
            .map_err(AppError::BadRequest)?
            .render(&lookup, escape))
    };

    let body = render(&template.body, Escape::None)?;
    let subject = template
        .subject
        .as_deref()
        .map(|s| render(s, Escape::SingleLine))
        .transpose()?;
    let html = template
        .body_html
        .as_deref()
        .map(|h| render(h, Escape::Html))
        .transpose()?;
    let credits = if template.channel == "sms" {
        sms_segments(&body)
    } else {
        1
    };
    Ok(Json(json!({
        "subject": subject,
        "body": body,
        "html": html,
        "characters": body.chars().count(),
        "credits_per_message": credits,
    })))
}
