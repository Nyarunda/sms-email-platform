//! Company users: login, "who am I", password changes, and managing the
//! company's own team (needs the `users:manage` permission).

use crate::timestamp::Timestamp;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::PgPool;
use uuid::Uuid;

use super::{check_login_allowed, login_failed, normalize_login_email};
use crate::audit::{self, Actor};
use crate::auth::{create_user_session, ClientActor, ClientSession, Member};
use crate::error::{is_unique_violation, AppError};
use crate::passwords::{
    dummy_hash, generate_temporary_password, hash_password, validate_new_password, verify_password,
};
use crate::permissions::{perm, ClientRole};
use crate::security::ClientIp;
use crate::validation::normalize_email;
use crate::AppState;

// ---------------------------------------------------------------------------
// Login / logout / me / change password
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LoginRequest {
    email: String,
    password: String,
}

pub async fn login(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    Json(req): Json<LoginRequest>,
) -> Result<Json<Value>, AppError> {
    let email = normalize_login_email(&req.email);
    let email_key = format!("user-login:{email}");
    check_login_allowed(&state, &ip, &email_key)?;

    let row: Option<(Uuid, Uuid, String, bool, bool)> = sqlx::query_as(
        "SELECT id, client_id, password_hash, is_active, email_verified_at IS NOT NULL
         FROM client_users WHERE lower(email) = $1",
    )
    .bind(&email)
    .fetch_optional(&state.db)
    .await?;

    // Same slow check whether or not the email exists (no timing leak).
    let stored_hash = match &row {
        Some((_, _, hash, _, _)) => hash.clone(),
        None => dummy_hash().await,
    };
    let password_ok = verify_password(req.password, stored_hash).await;

    match row {
        // Right password, but the sign-up email link wasn't clicked yet.
        // (Only said AFTER the password checked out, so it reveals nothing
        // to someone guessing.)
        Some((_, _, _, true, false)) if password_ok => Err(AppError::Forbidden(
            "verify your email address first: click the link we sent (or POST /v1/signup/resend)"
                .into(),
        )),
        Some((user_id, client_id, _, true, true)) if password_ok => {
            let (token, expires_at) = create_user_session(&state.db, user_id).await?;
            audit::record(
                &state.db,
                Actor::ClientUser(user_id),
                Some(client_id),
                "user.login",
                json!({ "ip": ip }),
            )
            .await?;
            Ok(Json(json!({ "token": token, "expires_at": expires_at })))
        }
        _ => Err(login_failed(&state, &ip, &email_key)),
    }
}

pub async fn logout(
    State(state): State<AppState>,
    ClientSession(me): ClientSession,
) -> Result<Json<Value>, AppError> {
    if me.user().is_none() {
        return Err(AppError::BadRequest(
            "API keys can't log out — revoke the key instead".into(),
        ));
    }
    sqlx::query("DELETE FROM user_sessions WHERE token_hash = $1")
        .bind(&me.token_hash)
        .execute(&state.db)
        .await?;
    state.security.client_cache.remove(&me.token_hash);
    Ok(Json(json!({ "logged_out": true })))
}

/// Who am I, and what am I allowed to do? (Front-ends use this to show/hide buttons.)
pub async fn me(ClientSession(me): ClientSession) -> Json<Value> {
    let actor = match &me.actor {
        ClientActor::User { id, role, .. } => json!({ "type": "user", "id": id, "role": role }),
        ClientActor::ApiKey { id, .. } => json!({ "type": "api_key", "id": id }),
    };
    Json(json!({
        "client_id": me.client_id,
        "client_name": me.client_name,
        "actor": actor,
        "permissions": me.permissions(),
    }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChangePasswordRequest {
    current_password: String,
    new_password: String,
}

pub async fn change_password(
    State(state): State<AppState>,
    ClientSession(me): ClientSession,
    Json(req): Json<ChangePasswordRequest>,
) -> Result<Json<Value>, AppError> {
    let Some((user_id, _)) = me.user() else {
        return Err(AppError::BadRequest("API keys don't have passwords".into()));
    };
    let (stored, email): (String, String) =
        sqlx::query_as("SELECT password_hash, email FROM client_users WHERE id = $1")
            .bind(user_id)
            .fetch_one(&state.db)
            .await?;
    if !verify_password(req.current_password, stored).await {
        return Err(AppError::LoginFailed);
    }
    validate_new_password(&req.new_password, &email)?;
    let new_hash = hash_password(req.new_password).await?;

    let mut tx = state.db.begin().await?;
    sqlx::query(
        "UPDATE client_users SET password_hash = $2, must_change_password = FALSE WHERE id = $1",
    )
    .bind(user_id)
    .bind(new_hash)
    .execute(&mut *tx)
    .await?;
    sqlx::query("DELETE FROM user_sessions WHERE user_id = $1 AND token_hash <> $2")
        .bind(user_id)
        .bind(&me.token_hash)
        .execute(&mut *tx)
        .await?;
    audit::record(
        &mut *tx,
        me.audit_actor(),
        Some(me.client_id),
        "user.change_password",
        json!({}),
    )
    .await?;
    tx.commit().await?;

    // Forget every cached login of this user, so "must change password" is
    // lifted at once (the current session stays valid; it is re-read from the DB).
    state
        .security
        .client_cache
        .remove_where(|p| matches!(p.actor, ClientActor::User { id, .. } if id == user_id));
    Ok(Json(json!({ "changed": true })))
}

// ---------------------------------------------------------------------------
// Team management
// ---------------------------------------------------------------------------

#[derive(Serialize, sqlx::FromRow)]
pub struct UserView {
    id: Uuid,
    email: String,
    name: String,
    role: String,
    is_active: bool,
    created_at: Timestamp,
}

pub async fn list_users_of(db: &PgPool, client_id: Uuid) -> Result<Vec<UserView>, AppError> {
    let rows = sqlx::query_as::<_, UserView>(
        "SELECT id, email, name, role, is_active, created_at FROM client_users
         WHERE client_id = $1 ORDER BY created_at",
    )
    .bind(client_id)
    .fetch_all(db)
    .await?;
    Ok(rows)
}

/// Creates a company user with a temporary password. Shared by the company
/// endpoint below and the staff support endpoint in admin.rs.
pub async fn insert_client_user(
    db: &PgPool,
    client_id: Uuid,
    email: &str,
    name: &str,
    role: ClientRole,
    actor: Actor,
) -> Result<Value, AppError> {
    let email =
        normalize_email(email).ok_or_else(|| AppError::BadRequest("email is not valid".into()))?;
    let name = name.trim().to_string();
    if name.is_empty() || name.chars().count() > 100 {
        return Err(AppError::BadRequest("name must be 1-100 characters".into()));
    }
    let temporary_password = generate_temporary_password();
    let hash = hash_password(temporary_password.clone()).await?;

    let mut tx = db.begin().await?;
    let id: Uuid = sqlx::query_scalar(
        // Invited by a trusted person, so the email counts as verified.
        "INSERT INTO client_users (client_id, email, name, password_hash, role, must_change_password, email_verified_at)
         VALUES ($1, $2, $3, $4, $5, TRUE, now()) RETURNING id",
    )
    .bind(client_id)
    .bind(&email)
    .bind(&name)
    .bind(hash)
    .bind(role.as_str())
    .fetch_one(&mut *tx)
    .await
    .map_err(|err| {
        if is_unique_violation(&err) {
            AppError::Conflict("a user with this email already exists".into())
        } else {
            err.into()
        }
    })?;
    audit::record(
        &mut *tx,
        actor,
        Some(client_id),
        "user.create",
        json!({ "user_id": id, "email": email, "role": role.as_str() }),
    )
    .await?;
    tx.commit().await?;

    Ok(json!({
        "id": id,
        "email": email,
        "role": role,
        "temporary_password": temporary_password,
        "warning": "Share this password securely. It is shown only once."
    }))
}

pub async fn list_users(
    State(state): State<AppState>,
    member: Member<perm::UsersManage>,
) -> Result<Json<Vec<UserView>>, AppError> {
    Ok(Json(list_users_of(&state.db, member.client_id).await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateUserRequest {
    email: String,
    name: String,
    role: ClientRole,
}

pub async fn create_user(
    State(state): State<AppState>,
    member: Member<perm::UsersManage>,
    Json(req): Json<CreateUserRequest>,
) -> Result<(StatusCode, Json<Value>), AppError> {
    // `users:manage` can't be given to API keys, so this is always a person.
    let (_, my_role) = member
        .user()
        .ok_or_else(|| AppError::Forbidden("only people can manage users".into()))?;
    if !my_role.can_manage(req.role) {
        return Err(AppError::Forbidden(format!(
            "a {} can't create a {}",
            my_role.as_str(),
            req.role.as_str()
        )));
    }
    let created = insert_client_user(
        &state.db,
        member.client_id,
        &req.email,
        &req.name,
        req.role,
        member.audit_actor(),
    )
    .await?;
    Ok((StatusCode::CREATED, Json(created)))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateUserRequest {
    role: Option<ClientRole>,
    is_active: Option<bool>,
}

pub async fn update_user(
    State(state): State<AppState>,
    member: Member<perm::UsersManage>,
    Path(target_id): Path<Uuid>,
    Json(req): Json<UpdateUserRequest>,
) -> Result<Json<Value>, AppError> {
    let (my_id, my_role) = member
        .user()
        .ok_or_else(|| AppError::Forbidden("only people can manage users".into()))?;
    if target_id == my_id {
        return Err(AppError::Forbidden(
            "you can't change your own role or status".into(),
        ));
    }

    // `AND client_id = $2`: you can only see users in YOUR company.
    let current: Option<String> =
        sqlx::query_scalar("SELECT role FROM client_users WHERE id = $1 AND client_id = $2")
            .bind(target_id)
            .bind(member.client_id)
            .fetch_optional(&state.db)
            .await?;
    let current = current
        .and_then(|r| ClientRole::parse(&r))
        .ok_or_else(|| AppError::NotFound("user not found".into()))?;

    if !my_role.can_manage(current) || req.role.is_some_and(|new| !my_role.can_manage(new)) {
        return Err(AppError::Forbidden(
            "you can only manage users below your own role".into(),
        ));
    }

    let mut tx = state.db.begin().await?;
    sqlx::query(
        "UPDATE client_users SET role = COALESCE($3, role), is_active = COALESCE($4, is_active)
         WHERE id = $1 AND client_id = $2",
    )
    .bind(target_id)
    .bind(member.client_id)
    .bind(req.role.map(|r| r.as_str()))
    .bind(req.is_active)
    .execute(&mut *tx)
    .await?;
    sqlx::query("DELETE FROM user_sessions WHERE user_id = $1")
        .bind(target_id)
        .execute(&mut *tx)
        .await?;
    audit::record(
        &mut *tx,
        member.audit_actor(),
        Some(member.client_id),
        "user.update",
        json!({ "user_id": target_id, "role": req.role.map(|r| r.as_str()), "is_active": req.is_active }),
    )
    .await?;
    tx.commit().await?;

    state
        .security
        .client_cache
        .remove_where(|p| matches!(p.actor, ClientActor::User { id, .. } if id == target_id));
    Ok(Json(json!({ "updated": true })))
}
