//! SMPP accounts: logins for a company's SMPP software (see src/smpp).
//!
//!   GET   /v1/smpp-accounts
//!   POST  /v1/smpp-accounts                       {"system_id": "acme1", "allowed_ips": ["203.0.113.7"]}
//!   PATCH /v1/smpp-accounts/{id}                  {"allowed_ips": [...], "is_active": false, ...}
//!   POST  /v1/smpp-accounts/{id}/reset-password
//!
//! The password is shown ONCE, when created or reset. Managed by people
//! with api_keys:manage (like API keys; never by an API key itself).

use std::net::IpAddr;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::audit;
use crate::auth::Member;
use crate::error::{is_unique_violation, AppError};
use crate::passwords::hash_password;
use crate::permissions::perm;
use crate::timestamp::Timestamp;
use crate::AppState;

/// Companies may set up to this many messages per second themselves.
const MAX_SELF_SERVICE_TPS: i32 = 200;

#[derive(Serialize, sqlx::FromRow)]
pub struct AccountView {
    id: Uuid,
    system_id: String,
    allowed_ips: Vec<String>,
    max_binds: i32,
    throughput_per_second: i32,
    is_active: bool,
    created_at: Timestamp,
    last_bind_at: Option<Timestamp>,
}

const COLUMNS: &str =
    "id, system_id, allowed_ips, max_binds, throughput_per_second, is_active, created_at, last_bind_at";

/// 8 random letters and digits: the longest password SMPP 3.4 allows.
pub fn generate_password() -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789";
    let mut out = String::with_capacity(8);
    while out.len() < 8 {
        for byte in Uuid::new_v4().into_bytes() {
            // Skip bytes that would make some characters likelier than others.
            let limit = 256 - 256 % ALPHABET.len();
            if (byte as usize) < limit && out.len() < 8 {
                out.push(ALPHABET[byte as usize % ALPHABET.len()] as char);
            }
        }
    }
    out
}

fn check_ips(ips: &[String]) -> Result<Vec<String>, AppError> {
    if ips.len() > 20 {
        return Err(AppError::BadRequest("at most 20 allowed addresses".into()));
    }
    ips.iter()
        .map(|ip| {
            ip.trim()
                .parse::<IpAddr>()
                .map(|ip| ip.to_string())
                .map_err(|_| AppError::BadRequest(format!("{ip} isn't an IP address")))
        })
        .collect()
}

fn check_tps(tps: i32) -> Result<(), AppError> {
    if !(1..=MAX_SELF_SERVICE_TPS).contains(&tps) {
        return Err(AppError::BadRequest(format!(
            "throughput_per_second must be 1-{MAX_SELF_SERVICE_TPS}"
        )));
    }
    Ok(())
}

pub async fn list(
    client: Member<perm::ApiKeysManage>,
    State(state): State<AppState>,
) -> Result<Json<Vec<AccountView>>, AppError> {
    let sql =
        format!("SELECT {COLUMNS} FROM smpp_accounts WHERE client_id = $1 ORDER BY system_id");
    Ok(Json(
        sqlx::query_as::<_, AccountView>(&sql)
            .bind(client.client_id)
            .fetch_all(&state.db)
            .await?,
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewAccount {
    system_id: String,
    #[serde(default)]
    allowed_ips: Vec<String>,
    throughput_per_second: Option<i32>,
    max_binds: Option<i32>,
}

pub async fn create(
    client: Member<perm::ApiKeysManage>,
    State(state): State<AppState>,
    Json(req): Json<NewAccount>,
) -> Result<(StatusCode, Json<Value>), AppError> {
    let system_id = req.system_id.trim().to_string();
    let valid = (3..=15).contains(&system_id.len())
        && system_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_');
    if !valid {
        return Err(AppError::BadRequest(
            "system_id must be 3-15 letters, digits or _".into(),
        ));
    }
    let ips = check_ips(&req.allowed_ips)?;
    let tps = req.throughput_per_second.unwrap_or(50);
    check_tps(tps)?;
    let max_binds = req.max_binds.unwrap_or(4);
    if !(1..=10).contains(&max_binds) {
        return Err(AppError::BadRequest("max_binds must be 1-10".into()));
    }
    let password = generate_password();
    let hash = hash_password(password.clone()).await?;
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO smpp_accounts
             (client_id, system_id, password_hash, allowed_ips, max_binds, throughput_per_second, created_by_user)
         VALUES ($1, $2, $3, $4, $5, $6, $7) RETURNING id",
    )
    .bind(client.client_id)
    .bind(&system_id)
    .bind(&hash)
    .bind(&ips)
    .bind(max_binds)
    .bind(tps)
    .bind(client.user().map(|(id, _)| id))
    .fetch_one(&state.db)
    .await
    .map_err(|err| {
        if is_unique_violation(&err) {
            AppError::Conflict(format!("the system_id {system_id} is taken"))
        } else {
            err.into()
        }
    })?;
    audit::record(
        &state.db,
        client.audit_actor(),
        Some(client.client_id),
        "smpp_account.create",
        json!({ "smpp_account_id": id, "system_id": system_id, "allowed_ips": ips }),
    )
    .await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "id": id,
            "system_id": system_id,
            "password": password,
            "note": "Shown once. Bind with system_id and password (SMPP 3.4). Restrict allowed_ips if you can.",
        })),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateAccount {
    allowed_ips: Option<Vec<String>>,
    throughput_per_second: Option<i32>,
    max_binds: Option<i32>,
    is_active: Option<bool>,
}

pub async fn update(
    client: Member<perm::ApiKeysManage>,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(req): Json<UpdateAccount>,
) -> Result<Json<AccountView>, AppError> {
    let ips = req.allowed_ips.as_deref().map(check_ips).transpose()?;
    if let Some(tps) = req.throughput_per_second {
        check_tps(tps)?;
    }
    if req.max_binds.is_some_and(|b| !(1..=10).contains(&b)) {
        return Err(AppError::BadRequest("max_binds must be 1-10".into()));
    }
    let sql = format!(
        "UPDATE smpp_accounts
         SET allowed_ips = COALESCE($3, allowed_ips),
             throughput_per_second = COALESCE($4, throughput_per_second),
             max_binds = COALESCE($5, max_binds),
             is_active = COALESCE($6, is_active)
         WHERE id = $1 AND client_id = $2
         RETURNING {COLUMNS}"
    );
    let row = sqlx::query_as::<_, AccountView>(&sql)
        .bind(id)
        .bind(client.client_id)
        .bind(&ips)
        .bind(req.throughput_per_second)
        .bind(req.max_binds)
        .bind(req.is_active)
        .fetch_optional(&state.db)
        .await?
        .ok_or_else(|| AppError::NotFound("SMPP account not found".into()))?;
    audit::record(
        &state.db,
        client.audit_actor(),
        Some(client.client_id),
        "smpp_account.update",
        json!({ "smpp_account_id": id, "allowed_ips": ips, "is_active": req.is_active,
                "throughput_per_second": req.throughput_per_second, "max_binds": req.max_binds }),
    )
    .await?;
    Ok(Json(row))
}

/// A new password; sessions bound with the old one end within 30 seconds.
pub async fn reset_password(
    client: Member<perm::ApiKeysManage>,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, AppError> {
    let password = generate_password();
    let hash = hash_password(password.clone()).await?;
    let result =
        sqlx::query("UPDATE smpp_accounts SET password_hash = $3 WHERE id = $1 AND client_id = $2")
            .bind(id)
            .bind(client.client_id)
            .bind(&hash)
            .execute(&state.db)
            .await?;
    if result.rows_affected() == 0 {
        return Err(AppError::NotFound("SMPP account not found".into()));
    }
    audit::record(
        &state.db,
        client.audit_actor(),
        Some(client.client_id),
        "smpp_account.reset_password",
        json!({ "smpp_account_id": id }),
    )
    .await?;
    Ok(Json(json!({ "id": id, "password": password })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passwords_and_addresses() {
        let a = generate_password();
        assert_eq!(a.len(), 8);
        assert!(a.chars().all(|c| c.is_ascii_alphanumeric()));
        assert_ne!(a, generate_password());
        assert_eq!(
            check_ips(&[" 10.0.0.1 ".into()]).unwrap(),
            vec!["10.0.0.1".to_string()]
        );
        assert!(check_ips(&["10.0.0.0/8".into()]).is_err());
    }
}
