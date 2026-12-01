//! Platform staff: login, managing staff accounts, assigning account managers,
//! and reading the audit log. All on the PRIVATE admin port.

use crate::timestamp::Timestamp;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::PgPool;
use uuid::Uuid;

use super::{check_login_allowed, login_failed, normalize_login_email};
use crate::audit::{self, Actor};
use crate::auth::{
    constant_time_eq, create_staff_session, generate_token, hash_token, Staff, StaffSession,
};
use crate::error::{is_unique_violation, AppError};
use crate::passwords::{
    dummy_hash, generate_temporary_password, hash_password, validate_new_password, verify_password,
};
use crate::permissions::{staff_perm, StaffRole};
use crate::security::ClientIp;
use crate::totp;
use crate::validation::normalize_email;
use crate::AppState;

// ---------------------------------------------------------------------------
// First owner (runs once at startup)
// ---------------------------------------------------------------------------

/// Creates the very first owner if no staff exist yet. Returns true if created.
pub async fn bootstrap_owner(db: &PgPool, email: &str, password: &str) -> Result<bool, AppError> {
    let staff_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM staff_users")
        .fetch_one(db)
        .await?;
    if staff_count > 0 {
        return Ok(false);
    }
    let email = normalize_email(email)
        .ok_or_else(|| AppError::BadRequest("BOOTSTRAP_OWNER_EMAIL is invalid".into()))?;
    validate_new_password(password, &email)?;
    let hash = hash_password(password.to_string()).await?;

    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO staff_users (email, name, password_hash, role) VALUES ($1, 'Owner', $2, 'owner') RETURNING id",
    )
    .bind(&email)
    .bind(hash)
    .fetch_one(db)
    .await?;
    audit::record(
        db,
        Actor::System,
        None,
        "staff.bootstrap_owner",
        json!({ "staff_id": id, "email": email }),
    )
    .await?;
    Ok(true)
}

// ---------------------------------------------------------------------------
// Login / logout / me / change password
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LoginRequest {
    email: String,
    password: String,
    /// The 6-digit code from the authenticator app (only once 2FA is set up).
    code: Option<String>,
}

pub async fn login(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    Json(req): Json<LoginRequest>,
) -> Result<Json<Value>, AppError> {
    let email = normalize_login_email(&req.email);
    let email_key = format!("staff-login:{email}");
    check_login_allowed(&state, &ip, &email_key)?;

    let row: Option<(Uuid, String, bool, bool, Option<String>, i64)> = sqlx::query_as(
        "SELECT id, password_hash, is_active, totp_enabled, totp_secret, totp_last_step
         FROM staff_users WHERE lower(email) = $1",
    )
    .bind(&email)
    .fetch_optional(&state.db)
    .await?;

    // Always run the slow password check, even for unknown emails (same timing).
    let stored_hash = match &row {
        Some((_, hash, ..)) => hash.clone(),
        None => dummy_hash().await,
    };
    let password_ok = verify_password(req.password, stored_hash).await;

    // Wrong password, unknown email and deactivated account all look the same.
    let Some((staff_id, _, true, totp_enabled, totp_secret, last_step)) =
        row.filter(|_| password_ok)
    else {
        return Err(login_failed(&state, &ip, &email_key));
    };

    // Second factor: the password was right; now the code must be too.
    if totp_enabled {
        let Some(code) = req.code.as_deref() else {
            return Err(AppError::TwoFactorRequired);
        };
        // The secret is stored encrypted; it only decrypts for THIS staff id.
        let context = staff_id.to_string();
        let (secret, encrypted_with_old_key) = totp_secret
            .and_then(|stored| state.secrets.decrypt_with_rotation(&stored, &context))
            .ok_or_else(|| {
                AppError::Internal(format!(
                    "2FA secret for staff {staff_id} can't be decrypted"
                ))
            })?;
        // Key rotation: re-save secrets still encrypted with a previous key.
        if encrypted_with_old_key {
            let fresh = state
                .secrets
                .encrypt(&secret, &context)
                .map_err(AppError::Internal)?;
            sqlx::query("UPDATE staff_users SET totp_secret = $2 WHERE id = $1")
                .bind(staff_id)
                .bind(fresh)
                .execute(&state.db)
                .await?;
        }
        let Some(step) = totp::verify(&secret, code, unix_now(), last_step) else {
            return Err(login_failed(&state, &ip, &email_key));
        };
        // Record the step so the same code can never be used again — even by a
        // second login racing this one (only one UPDATE can match).
        let claimed = sqlx::query(
            "UPDATE staff_users SET totp_last_step = $2 WHERE id = $1 AND totp_last_step < $2",
        )
        .bind(staff_id)
        .bind(step)
        .execute(&state.db)
        .await?;
        if claimed.rows_affected() == 0 {
            return Err(login_failed(&state, &ip, &email_key));
        }
    }

    let (token, expires_at) = create_staff_session(&state.db, staff_id).await?;
    audit::record(
        &state.db,
        Actor::Staff(staff_id),
        None,
        "staff.login",
        json!({ "ip": ip, "two_factor": totp_enabled }),
    )
    .await?;
    Ok(Json(json!({ "token": token, "expires_at": expires_at })))
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------
// Two-factor setup: POST /admin/auth/2fa/setup, then /admin/auth/2fa/confirm
// ---------------------------------------------------------------------------

/// A one-time ENROLMENT CODE, handed to a new staff member (or one whose 2FA
/// was reset) together with their temporary password — ideally by a
/// different route (password by email, code by phone call).
///
/// Why: without it, anyone who learns a temporary password, or the password
/// of someone whose 2FA was just reset, could log in and attach THEIR OWN
/// authenticator app, locking the real person out for good. With it, setting
/// up 2FA needs something the password alone doesn't give.
///
/// Only the SHA-256 hash is stored, like API keys.
fn new_enrolment_code() -> (String, String) {
    let code = generate_token("en");
    let hash = hash_token(&code);
    (code, hash)
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct SetupTwoFactorRequest {
    enrolment_code: Option<String>,
}

/// Step 1: creates a secret. Show `otpauth_uri` as a QR code; the person scans
/// it with their authenticator app. Nothing changes until they confirm.
///
/// Body (optional): `{"enrolment_code": "en_..."}` — required when an
/// enrolment code was issued for this account.
pub async fn two_factor_setup(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    StaffSession(me): StaffSession,
    body: Bytes,
) -> Result<Json<Value>, AppError> {
    if me.two_factor_enabled {
        return Err(AppError::Conflict(
            "two-factor login is already on. To move to a new phone, ask an owner or sub-admin to reset it.".into(),
        ));
    }
    // The body is optional, so it's read as raw bytes and parsed only if present.
    let req: SetupTwoFactorRequest = if body.iter().all(u8::is_ascii_whitespace) {
        SetupTwoFactorRequest::default()
    } else {
        serde_json::from_slice(&body).map_err(|_| {
            AppError::BadRequest("body must be {\"enrolment_code\": \"...\"} or empty".into())
        })?
    };

    let required_hash: Option<String> =
        sqlx::query_scalar("SELECT totp_enrolment_code_hash FROM staff_users WHERE id = $1")
            .bind(me.id)
            .fetch_one(&state.db)
            .await?;
    if let Some(expected) = required_hash {
        let key = format!("2fa-enrol:{}", me.id);
        let limiter = &state.security.failed_auth_limiter;
        if !limiter.has_tokens(&key) {
            return Err(AppError::TooManyRequests);
        }
        let given = req.enrolment_code.as_deref().map(|c| hash_token(c.trim()));
        let ok = given.is_some_and(|g| constant_time_eq(g.as_bytes(), expected.as_bytes()));
        if !ok {
            limiter.check(&key);
            tracing::warn!(
                "2FA setup without a valid enrolment code for staff {} from {ip}",
                me.id
            );
            return Err(AppError::Forbidden(
                "an enrolment_code is required to set up two-factor login; ask the person who created or reset your account".into(),
            ));
        }
    }
    let secret = totp::generate_secret();
    // Stored encrypted, bound to this person's id.
    let encrypted = state
        .secrets
        .encrypt(&secret, &me.id.to_string())
        .map_err(AppError::Internal)?;
    sqlx::query("UPDATE staff_users SET totp_pending_secret = $2 WHERE id = $1")
        .bind(me.id)
        .bind(&encrypted)
        .execute(&state.db)
        .await?;
    Ok(Json(json!({
        "secret": secret,
        "otpauth_uri": totp::otpauth_uri(&state.config.totp_issuer, &me.email, &secret),
        "next": "Scan the QR code, then send a current code to POST /admin/auth/2fa/confirm"
    })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfirmTwoFactorRequest {
    code: String,
}

/// Step 2: proves the phone has the secret, then switches 2FA on.
pub async fn two_factor_confirm(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    StaffSession(me): StaffSession,
    Json(req): Json<ConfirmTwoFactorRequest>,
) -> Result<Json<Value>, AppError> {
    let pending: Option<String> =
        sqlx::query_scalar("SELECT totp_pending_secret FROM staff_users WHERE id = $1")
            .bind(me.id)
            .fetch_one(&state.db)
            .await?;
    let Some(secret) =
        pending.and_then(|stored| state.secrets.decrypt(&stored, &me.id.to_string()))
    else {
        return Err(AppError::BadRequest(
            "start with POST /admin/auth/2fa/setup".into(),
        ));
    };
    let key = format!("2fa-confirm:{}", me.id);
    if !state.security.failed_auth_limiter.has_tokens(&key) {
        return Err(AppError::TooManyRequests);
    }
    let Some(step) = totp::verify(&secret, &req.code, unix_now(), 0) else {
        state.security.failed_auth_limiter.check(&key);
        tracing::warn!("wrong 2FA confirmation code for staff {} from {ip}", me.id);
        return Err(AppError::BadRequest(
            "that code isn't right — check the phone's clock and try again".into(),
        ));
    };

    let mut tx = state.db.begin().await?;
    sqlx::query(
        "UPDATE staff_users
         SET totp_secret = totp_pending_secret, totp_pending_secret = NULL, totp_enabled = TRUE,
             totp_last_step = $2, totp_enrolment_code_hash = NULL
         WHERE id = $1",
    )
    .bind(me.id)
    .bind(step)
    .execute(&mut *tx)
    .await?;
    audit::record(
        &mut *tx,
        me.audit_actor(),
        None,
        "staff.2fa_enabled",
        json!({}),
    )
    .await?;
    tx.commit().await?;

    let my_id = me.id;
    state.security.staff_cache.remove_where(|p| p.id == my_id);
    Ok(Json(json!({ "two_factor_enabled": true })))
}

pub async fn logout(
    State(state): State<AppState>,
    StaffSession(me): StaffSession,
) -> Result<Json<Value>, AppError> {
    sqlx::query("DELETE FROM staff_sessions WHERE token_hash = $1")
        .bind(&me.token_hash)
        .execute(&state.db)
        .await?;
    state.security.staff_cache.remove(&me.token_hash);
    Ok(Json(json!({ "logged_out": true })))
}

pub async fn me(StaffSession(me): StaffSession) -> Json<Value> {
    Json(json!({
        "id": me.id,
        "email": me.email,
        "name": me.name,
        "role": me.role,
        "two_factor_enabled": me.two_factor_enabled,
        "must_change_password": me.must_change_password,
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
    StaffSession(me): StaffSession,
    Json(req): Json<ChangePasswordRequest>,
) -> Result<Json<Value>, AppError> {
    let stored: String = sqlx::query_scalar("SELECT password_hash FROM staff_users WHERE id = $1")
        .bind(me.id)
        .fetch_one(&state.db)
        .await?;
    if !verify_password(req.current_password, stored).await {
        return Err(AppError::LoginFailed);
    }
    validate_new_password(&req.new_password, &me.email)?;
    let new_hash = hash_password(req.new_password).await?;

    let mut tx = state.db.begin().await?;
    sqlx::query(
        "UPDATE staff_users SET password_hash = $2, must_change_password = FALSE WHERE id = $1",
    )
    .bind(me.id)
    .bind(new_hash)
    .execute(&mut *tx)
    .await?;
    // Log out every OTHER session (e.g. a stolen one), keep this one.
    sqlx::query("DELETE FROM staff_sessions WHERE staff_id = $1 AND token_hash <> $2")
        .bind(me.id)
        .bind(&me.token_hash)
        .execute(&mut *tx)
        .await?;
    audit::record(
        &mut *tx,
        me.audit_actor(),
        None,
        "staff.change_password",
        json!({}),
    )
    .await?;
    tx.commit().await?;

    // Forget all cached logins for this person so "must change password" is lifted now.
    let my_id = me.id;
    state.security.staff_cache.remove_where(|p| p.id == my_id);
    Ok(Json(json!({ "changed": true })))
}

// ---------------------------------------------------------------------------
// Staff accounts
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateStaffRequest {
    email: String,
    name: String,
    role: StaffRole,
}

pub async fn create_staff(
    State(state): State<AppState>,
    me: Staff<staff_perm::ManageStaff>,
    Json(req): Json<CreateStaffRequest>,
) -> Result<(StatusCode, Json<Value>), AppError> {
    // Rank rule: owners create sub-admins/account managers; sub-admins create account managers.
    if !me.role.can_manage(req.role) {
        return Err(AppError::Forbidden(format!(
            "a {} can't create a {}",
            me.role.as_str(),
            req.role.as_str()
        )));
    }
    let email = normalize_email(&req.email)
        .ok_or_else(|| AppError::BadRequest("email is not valid".into()))?;
    let name = required_name(&req.name)?;
    let temporary_password = generate_temporary_password();
    let hash = hash_password(temporary_password.clone()).await?;
    let (enrolment_code, enrolment_hash) = new_enrolment_code();

    let mut tx = state.db.begin().await?;
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO staff_users (email, name, password_hash, role, created_by, must_change_password, totp_enrolment_code_hash)
         VALUES ($1, $2, $3, $4, $5, TRUE, $6) RETURNING id",
    )
    .bind(&email)
    .bind(&name)
    .bind(hash)
    .bind(req.role.as_str())
    .bind(me.id)
    .bind(&enrolment_hash)
    .fetch_one(&mut *tx)
    .await
    .map_err(|err| {
        if is_unique_violation(&err) {
            AppError::Conflict("a staff account with this email already exists".into())
        } else {
            err.into()
        }
    })?;
    audit::record(
        &mut *tx,
        me.audit_actor(),
        None,
        "staff.create",
        json!({ "staff_id": id, "email": email, "role": req.role.as_str() }),
    )
    .await?;
    tx.commit().await?;

    Ok((
        StatusCode::CREATED,
        Json(json!({
            "id": id,
            "email": email,
            "role": req.role,
            "temporary_password": temporary_password,
            "two_factor_enrolment_code": enrolment_code,
            "warning": "Both are shown only once. Send the password and the enrolment code by DIFFERENT routes (e.g. email and a phone call). They change the password, then use the code to set up two-factor login."
        })),
    ))
}

#[derive(Serialize, sqlx::FromRow)]
pub struct StaffView {
    id: Uuid,
    email: String,
    name: String,
    role: String,
    is_active: bool,
    created_at: Timestamp,
    two_factor_enabled: bool,
    /// Companies an account manager looks after (empty for everyone else).
    client_ids: Vec<Uuid>,
}

pub async fn list_staff(
    State(state): State<AppState>,
    _me: Staff<staff_perm::ManageStaff>,
) -> Result<Json<Vec<StaffView>>, AppError> {
    let rows = sqlx::query_as::<_, StaffView>(
        "SELECT s.id, s.email, s.name, s.role, s.is_active, s.created_at,
                s.totp_enabled AS two_factor_enabled,
                COALESCE(ARRAY(SELECT a.client_id FROM account_manager_clients a WHERE a.staff_id = s.id),
                         '{}'::uuid[]) AS client_ids
         FROM staff_users s ORDER BY s.created_at",
    )
    .fetch_all(&state.db)
    .await?;
    Ok(Json(rows))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateStaffRequest {
    is_active: Option<bool>,
    role: Option<StaffRole>,
    /// `true` = switch their two-factor login off (lost phone). They must set it up again.
    reset_two_factor: Option<bool>,
}

pub async fn update_staff(
    State(state): State<AppState>,
    me: Staff<staff_perm::ManageStaff>,
    Path(target_id): Path<Uuid>,
    Json(req): Json<UpdateStaffRequest>,
) -> Result<Json<Value>, AppError> {
    if target_id == me.id {
        return Err(AppError::Forbidden(
            "you can't change your own role or status".into(),
        ));
    }
    let current_role: Option<String> =
        sqlx::query_scalar("SELECT role FROM staff_users WHERE id = $1")
            .bind(target_id)
            .fetch_optional(&state.db)
            .await?;
    let current_role = current_role
        .and_then(|r| StaffRole::parse(&r))
        .ok_or_else(|| AppError::NotFound("staff member not found".into()))?;

    // You must outrank both their current role and the role you're giving them.
    if !me.role.can_manage(current_role) || req.role.is_some_and(|new| !me.role.can_manage(new)) {
        return Err(AppError::Forbidden(
            "you can only manage staff below your own role".into(),
        ));
    }

    // Resetting 2FA issues a NEW enrolment code: the person needs it (not
    // just their password) to attach a new phone. See `new_enrolment_code`.
    let reset_two_factor = req.reset_two_factor.unwrap_or(false);
    let enrolment = reset_two_factor.then(new_enrolment_code);

    let mut tx = state.db.begin().await?;
    sqlx::query(
        "UPDATE staff_users
         SET is_active = COALESCE($2, is_active),
             role = COALESCE($3, role),
             totp_enabled = CASE WHEN $4 THEN FALSE ELSE totp_enabled END,
             totp_secret = CASE WHEN $4 THEN NULL ELSE totp_secret END,
             totp_pending_secret = CASE WHEN $4 THEN NULL ELSE totp_pending_secret END,
             totp_enrolment_code_hash = CASE WHEN $4 THEN $5 ELSE totp_enrolment_code_hash END
         WHERE id = $1",
    )
    .bind(target_id)
    .bind(req.is_active)
    .bind(req.role.map(|r| r.as_str()))
    .bind(reset_two_factor)
    .bind(enrolment.as_ref().map(|(_, hash)| hash.clone()))
    .execute(&mut *tx)
    .await?;
    // Any change to role or status logs them out everywhere, so it applies immediately.
    sqlx::query("DELETE FROM staff_sessions WHERE staff_id = $1")
        .bind(target_id)
        .execute(&mut *tx)
        .await?;
    audit::record(
        &mut *tx,
        me.audit_actor(),
        None,
        "staff.update",
        json!({
            "staff_id": target_id,
            "is_active": req.is_active,
            "role": req.role.map(|r| r.as_str()),
            "reset_two_factor": req.reset_two_factor,
        }),
    )
    .await?;
    tx.commit().await?;

    state
        .security
        .staff_cache
        .remove_where(|p| p.id == target_id);
    match enrolment {
        Some((code, _)) => Ok(Json(json!({
            "updated": true,
            "two_factor_enrolment_code": code,
            "warning": "Shown only once. Give it to the person by a trusted route (phone call, in person) after checking it's really them."
        }))),
        None => Ok(Json(json!({ "updated": true }))),
    }
}

// ---------------------------------------------------------------------------
// Account manager assignments
// ---------------------------------------------------------------------------

pub async fn assign_client(
    State(state): State<AppState>,
    me: Staff<staff_perm::AssignAccountManagers>,
    Path((staff_id, client_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<Value>, AppError> {
    let role: Option<String> = sqlx::query_scalar("SELECT role FROM staff_users WHERE id = $1")
        .bind(staff_id)
        .fetch_optional(&state.db)
        .await?;
    match role.as_deref() {
        None => return Err(AppError::NotFound("staff member not found".into())),
        Some("account_manager") => {}
        Some(_) => {
            return Err(AppError::BadRequest(
                "only account managers are assigned to companies".into(),
            ))
        }
    }

    sqlx::query(
        "INSERT INTO account_manager_clients (staff_id, client_id) VALUES ($1, $2) ON CONFLICT DO NOTHING",
    )
    .bind(staff_id)
    .bind(client_id)
    .execute(&state.db)
    .await
    .map_err(|err| match &err {
        // Foreign key violation = the company doesn't exist.
        sqlx::Error::Database(db) if db.is_foreign_key_violation() => AppError::NotFound("client not found".into()),
        _ => err.into(),
    })?;

    audit::record(
        &state.db,
        me.audit_actor(),
        Some(client_id),
        "account_manager.assign",
        json!({ "staff_id": staff_id }),
    )
    .await?;
    Ok(Json(json!({ "assigned": true })))
}

pub async fn unassign_client(
    State(state): State<AppState>,
    me: Staff<staff_perm::AssignAccountManagers>,
    Path((staff_id, client_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<Value>, AppError> {
    let result =
        sqlx::query("DELETE FROM account_manager_clients WHERE staff_id = $1 AND client_id = $2")
            .bind(staff_id)
            .bind(client_id)
            .execute(&state.db)
            .await?;
    if result.rows_affected() == 0 {
        return Err(AppError::NotFound("assignment not found".into()));
    }
    audit::record(
        &state.db,
        me.audit_actor(),
        Some(client_id),
        "account_manager.unassign",
        json!({ "staff_id": staff_id }),
    )
    .await?;
    Ok(Json(json!({ "unassigned": true })))
}

// ---------------------------------------------------------------------------
// Audit log
// ---------------------------------------------------------------------------

#[derive(Serialize, sqlx::FromRow)]
pub struct AuditEntry {
    id: i64,
    actor_type: String,
    actor_id: Option<Uuid>,
    /// Who: the staff member's or company user's name, or the key's name.
    actor_name: Option<String>,
    client_id: Option<Uuid>,
    client_name: Option<String>,
    action: String,
    details: Value,
    created_at: Timestamp,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuditParams {
    limit: Option<i64>,
    /// One company's entries only.
    client_id: Option<Uuid>,
    /// One person's entries only (staff, company user or API key id).
    actor_id: Option<Uuid>,
    /// Actions starting with this, e.g. "topup" or "staff.".
    action: Option<String>,
    /// Older pages: entries before this id.
    before_id: Option<i64>,
}

pub(crate) async fn audit_log(
    State(state): State<AppState>,
    _me: Staff<staff_perm::ViewAuditLog>,
    Query(params): Query<AuditParams>,
) -> Result<Json<Vec<AuditEntry>>, AppError> {
    let action = params
        .action
        .as_deref()
        .map(str::trim)
        .filter(|a| !a.is_empty());
    if action.is_some_and(|a| a.len() > 64) {
        return Err(AppError::BadRequest("action filter is too long".into()));
    }
    // LIKE wildcards in the filter are taken literally.
    let action_prefix = action.map(|a| {
        format!(
            "{}%",
            a.replace('\\', "\\\\")
                .replace('%', "\\%")
                .replace('_', "\\_")
        )
    });
    let rows = sqlx::query_as::<_, AuditEntry>(
        "SELECT l.id, l.actor_type, l.actor_id,
                COALESCE(su.name, cu.name, k.name) AS actor_name,
                l.client_id, c.name AS client_name, l.action, l.details, l.created_at
         FROM audit_log l
         LEFT JOIN staff_users su ON l.actor_type = 'staff' AND su.id = l.actor_id
         LEFT JOIN client_users cu ON l.actor_type = 'client_user' AND cu.id = l.actor_id
         LEFT JOIN api_keys k ON l.actor_type = 'api_key' AND k.id = l.actor_id
         LEFT JOIN clients c ON c.id = l.client_id
         WHERE ($2::uuid IS NULL OR l.client_id = $2)
           AND ($3::uuid IS NULL OR l.actor_id = $3)
           AND ($4::text IS NULL OR l.action LIKE $4)
           AND ($5::bigint IS NULL OR l.id < $5)
         ORDER BY l.id DESC LIMIT $1",
    )
    .bind(params.limit.unwrap_or(50).clamp(1, 200))
    .bind(params.client_id)
    .bind(params.actor_id)
    .bind(action_prefix)
    .bind(params.before_id)
    .fetch_all(&state.db)
    .await?;
    Ok(Json(rows))
}

fn required_name(raw: &str) -> Result<String, AppError> {
    let name = raw.trim();
    if name.is_empty() || name.chars().count() > 100 {
        return Err(AppError::BadRequest("name must be 1-100 characters".into()));
    }
    Ok(name.to_string())
}
