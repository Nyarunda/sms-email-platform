//! Managing webhook endpoints (where we POST message events).
//!
//!   POST   /v1/webhooks                   add one; the signing secret is shown ONCE
//!   GET    /v1/webhooks                   list
//!   DELETE /v1/webhooks/{id}
//!   POST   /v1/webhooks/{id}/test         queue a test event
//!   GET    /v1/webhooks/{id}/deliveries   recent attempts and their results
//!
//! Only people may manage webhooks (never API keys): a leaked key must not be
//! able to send every delivery event to someone else's server.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::audit;
use crate::auth::{generate_token, Member};
use crate::error::AppError;
use crate::permissions::perm;
use crate::timestamp::Timestamp;
use crate::webhooks::{check_url, secret_context, EVENTS};
use crate::AppState;

const MAX_ENDPOINTS: i64 = 5;

#[derive(Serialize, sqlx::FromRow)]
pub struct EndpointView {
    id: Uuid,
    url: String,
    events: Vec<String>,
    is_active: bool,
    created_at: Timestamp,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateEndpoint {
    url: String,
    /// Leave out to receive every event.
    events: Option<Vec<String>>,
}

pub async fn create_endpoint(
    client: Member<perm::WebhooksManage>,
    State(state): State<AppState>,
    Json(req): Json<CreateEndpoint>,
) -> Result<(StatusCode, Json<Value>), AppError> {
    let url = check_url(&req.url, state.config.webhook_allow_private_urls)
        .map_err(AppError::BadRequest)?;
    let events: Vec<String> = match req.events {
        None => EVENTS.iter().map(|e| e.to_string()).collect(),
        Some(list) => {
            let list = crate::validation::dedupe(list);
            if list.is_empty() {
                return Err(AppError::BadRequest("choose at least one event".into()));
            }
            if let Some(bad) = list.iter().find(|e| !EVENTS.contains(&e.as_str())) {
                return Err(AppError::BadRequest(format!(
                    "unknown event \"{bad}\"; choose from: {}",
                    EVENTS.join(", ")
                )));
            }
            list
        }
    };
    let count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM webhook_endpoints WHERE client_id = $1")
            .bind(client.client_id)
            .fetch_one(&state.db)
            .await?;
    if count >= MAX_ENDPOINTS {
        return Err(AppError::BadRequest(format!(
            "at most {MAX_ENDPOINTS} webhook endpoints; delete one first"
        )));
    }

    // We need the secret back to sign each delivery, so it's encrypted (not
    // hashed), bound to this endpoint's id.
    let id = Uuid::new_v4();
    let secret = generate_token("whsec");
    let encrypted = state
        .secrets
        .encrypt(&secret, &secret_context(id))
        .map_err(AppError::Internal)?;

    let mut tx = state.db.begin().await?;
    sqlx::query(
        "INSERT INTO webhook_endpoints (id, client_id, url, secret_encrypted, events)
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(id)
    .bind(client.client_id)
    .bind(url.as_str())
    .bind(&encrypted)
    .bind(&events)
    .execute(&mut *tx)
    .await?;
    audit::record(
        &mut *tx,
        client.audit_actor(),
        Some(client.client_id),
        "webhook.created",
        json!({ "endpoint_id": id, "url": url.as_str(), "events": events }),
    )
    .await?;
    tx.commit().await?;

    Ok((
        StatusCode::CREATED,
        Json(json!({
            "id": id,
            "url": url.as_str(),
            "events": events,
            "secret": secret,
            "warning": "Store the secret now; it is shown only once. Use it to check the Stemic-Signature header on every request.",
        })),
    ))
}

pub async fn list_endpoints(
    client: Member<perm::WebhooksManage>,
    State(state): State<AppState>,
) -> Result<Json<Vec<EndpointView>>, AppError> {
    let rows = sqlx::query_as::<_, EndpointView>(
        "SELECT id, url, events, is_active, created_at FROM webhook_endpoints
         WHERE client_id = $1 ORDER BY created_at",
    )
    .bind(client.client_id)
    .fetch_all(&state.db)
    .await?;
    Ok(Json(rows))
}

pub async fn delete_endpoint(
    client: Member<perm::WebhooksManage>,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, AppError> {
    let mut tx = state.db.begin().await?;
    let deleted = sqlx::query("DELETE FROM webhook_endpoints WHERE id = $1 AND client_id = $2")
        .bind(id)
        .bind(client.client_id)
        .execute(&mut *tx)
        .await?;
    if deleted.rows_affected() == 0 {
        return Err(AppError::NotFound("webhook endpoint not found".into()));
    }
    audit::record(
        &mut *tx,
        client.audit_actor(),
        Some(client.client_id),
        "webhook.deleted",
        json!({ "endpoint_id": id }),
    )
    .await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn test_endpoint(
    client: Member<perm::WebhooksManage>,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<(StatusCode, Json<Value>), AppError> {
    let delivery_id: Option<i64> = sqlx::query_scalar(
        "INSERT INTO webhook_deliveries (endpoint_id, client_id, event, payload)
         SELECT id, client_id, 'webhook.test', jsonb_build_object('message', 'This is a test from Stemic.')
         FROM webhook_endpoints WHERE id = $1 AND client_id = $2
         RETURNING id",
    )
    .bind(id)
    .bind(client.client_id)
    .fetch_optional(&state.db)
    .await?;
    let delivery_id =
        delivery_id.ok_or_else(|| AppError::NotFound("webhook endpoint not found".into()))?;
    Ok((
        StatusCode::ACCEPTED,
        Json(json!({
            "delivery_id": delivery_id,
            "note": "Queued; it is sent within a few seconds. Check GET /v1/webhooks/{id}/deliveries.",
        })),
    ))
}

#[derive(Serialize, sqlx::FromRow)]
pub struct DeliveryView {
    id: i64,
    event: String,
    status: String,
    attempts: i32,
    last_status_code: Option<i32>,
    last_error: Option<String>,
    created_at: Timestamp,
    delivered_at: Option<Timestamp>,
}

pub async fn list_deliveries(
    client: Member<perm::WebhooksManage>,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<Vec<DeliveryView>>, AppError> {
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM webhook_endpoints WHERE id = $1 AND client_id = $2)",
    )
    .bind(id)
    .bind(client.client_id)
    .fetch_one(&state.db)
    .await?;
    if !exists {
        return Err(AppError::NotFound("webhook endpoint not found".into()));
    }
    let rows = sqlx::query_as::<_, DeliveryView>(
        "SELECT id, event, status, attempts, last_status_code, last_error, created_at, delivered_at
         FROM webhook_deliveries WHERE endpoint_id = $1
         ORDER BY created_at DESC LIMIT 50",
    )
    .bind(id)
    .fetch_all(&state.db)
    .await?;
    Ok(Json(rows))
}
