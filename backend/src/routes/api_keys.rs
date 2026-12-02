//! API keys for a company's software. Each key has SCOPES — the exact
//! permissions it carries — following the "least privilege" principle:
//! a website that only sends receipts gets a key that can only `email:send`.

use crate::timestamp::Timestamp;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::audit;
use crate::auth::{generate_token, hash_token, Member, API_KEY_PREFIX};
use crate::error::AppError;
use crate::permissions::{perm, ClientPermission};
use crate::AppState;

#[derive(Serialize, sqlx::FromRow)]
pub struct ApiKeyView {
    id: Uuid,
    name: String,
    key_prefix: String,
    scopes: Vec<String>,
    created_at: Timestamp,
    revoked_at: Option<Timestamp>,
}

pub async fn list_keys(
    State(state): State<AppState>,
    member: Member<perm::ApiKeysManage>,
) -> Result<Json<Vec<ApiKeyView>>, AppError> {
    let keys = sqlx::query_as::<_, ApiKeyView>(
        "SELECT id, name, key_prefix, scopes, created_at, revoked_at FROM api_keys
         WHERE client_id = $1 ORDER BY created_at DESC",
    )
    .bind(member.client_id)
    .fetch_all(&state.db)
    .await?;
    Ok(Json(keys))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateKeyRequest {
    name: String,
    /// e.g. ["sms:send", "batches:read"]. Unknown names are rejected by serde.
    scopes: Vec<ClientPermission>,
}

pub async fn create_key(
    State(state): State<AppState>,
    member: Member<perm::ApiKeysManage>,
    Json(req): Json<CreateKeyRequest>,
) -> Result<(StatusCode, Json<Value>), AppError> {
    let name = req.name.trim().to_string();
    if name.is_empty() || name.chars().count() > 100 {
        return Err(AppError::BadRequest("name must be 1-100 characters".into()));
    }
    if req.scopes.is_empty() {
        return Err(AppError::BadRequest(
            "give the key at least one scope".into(),
        ));
    }
    for scope in &req.scopes {
        if !scope.allowed_for_api_keys() {
            return Err(AppError::BadRequest(format!(
                "'{}' can't be given to an API key",
                scope.as_str()
            )));
        }
        // NO PRIVILEGE ESCALATION: you can't create a key that can do more
        // than you can. A Developer (no billing access) can't mint a key that
        // reads transactions.
        if !member.has(*scope) {
            return Err(AppError::Forbidden(format!(
                "you can't grant '{}' because you don't have it",
                scope.as_str()
            )));
        }
    }
    let mut scopes: Vec<&str> = req.scopes.iter().map(|s| s.as_str()).collect();
    scopes.sort_unstable();
    scopes.dedup();

    let key = generate_token(API_KEY_PREFIX);
    let prefix: String = key.chars().take(10).collect();

    let mut tx = state.db.begin().await?;
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO api_keys (client_id, name, key_hash, key_prefix, scopes, created_by)
         VALUES ($1, $2, $3, $4, $5, $6) RETURNING id",
    )
    .bind(member.client_id)
    .bind(&name)
    .bind(hash_token(&key))
    .bind(&prefix)
    .bind(&scopes)
    .bind(member.user().map(|(id, _)| id))
    .fetch_one(&mut *tx)
    .await?;
    audit::record(
        &mut *tx,
        member.audit_actor(),
        Some(member.client_id),
        "api_key.create",
        json!({ "key_id": id, "name": name, "scopes": scopes }),
    )
    .await?;
    // A security notice everyone in the company can see.
    sqlx::query(
        "INSERT INTO notifications (client_id, kind, message) VALUES ($1, 'security', $2)",
    )
    .bind(member.client_id)
    .bind(format!(
        "API key \"{name}\" ({prefix}…) was created. If nobody on your team did this, revoke it on the API keys page."
    ))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    Ok((
        StatusCode::CREATED,
        Json(json!({
            "id": id,
            "name": name,
            "api_key": key,
            "scopes": scopes,
            "warning": "Copy this key now. It is NOT stored and can never be shown again."
        })),
    ))
}

pub async fn revoke_key(
    State(state): State<AppState>,
    member: Member<perm::ApiKeysManage>,
    Path(key_id): Path<Uuid>,
) -> Result<Json<Value>, AppError> {
    // `AND client_id = $2`: you can only revoke YOUR company's keys.
    let key_hash: Option<String> = sqlx::query_scalar(
        "UPDATE api_keys SET revoked_at = now()
         WHERE id = $1 AND client_id = $2 AND revoked_at IS NULL
         RETURNING key_hash",
    )
    .bind(key_id)
    .bind(member.client_id)
    .fetch_optional(&state.db)
    .await?;
    let key_hash = key_hash.ok_or_else(|| AppError::NotFound("API key not found".into()))?;

    state.security.client_cache.remove(&key_hash);
    audit::record(
        &state.db,
        member.audit_actor(),
        Some(member.client_id),
        "api_key.revoke",
        json!({ "key_id": key_id }),
    )
    .await?;
    Ok(Json(json!({ "revoked": true })))
}
