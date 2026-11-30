//! Self-service sign-up.
//!
//!   POST /v1/signup          { company_name, owner_name, email, password }
//!   POST /v1/signup/verify   { token }      (the link in the email)
//!   POST /v1/signup/resend   { email }
//!
//! Flow: the company and its owner are created straight away, and we email a
//! link. Logging in works only after the link is clicked (proving the person
//! owns that address). Free starter credits (SIGNUP_FREE_*_CREDITS) are added
//! at verification, not sign-up, so throwaway addresses don't get them.
//!
//! PRIVACY: the replies never say whether an email address already has an
//! account. If it does, we email that address instead ("you already have an
//! account") and reply exactly as for a new sign-up.
//!
//! ABUSE: sign-ups count against the same per-IP limit as failed logins,
//! and a new company has no credits to spend until it pays (or verifies, if
//! starter credits are on).

use axum::extract::State;
use axum::http::StatusCode;
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::audit::{self, Actor};
use crate::auth::{generate_token, hash_token};
use crate::credits;
use crate::error::AppError;
use crate::models::Channel;
use crate::passwords::{hash_password, validate_new_password};
use crate::security::ClientIp;
use crate::validation::normalize_email;
use crate::AppState;

/// How long a verification link works.
const LINK_HOURS: i32 = 48;

fn accepted() -> (StatusCode, Json<Value>) {
    (
        StatusCode::ACCEPTED,
        Json(json!({
            "message": "Check your email: we've sent a link to finish setting up your account."
        })),
    )
}

/// Each sign-up or resend uses one token from the caller's per-IP allowance.
fn check_rate(state: &AppState, ip: &str) -> Result<(), AppError> {
    let key = format!("signup:{ip}");
    let limiter = &state.security.failed_auth_limiter;
    if !limiter.has_tokens(&key) {
        return Err(AppError::TooManyRequests);
    }
    limiter.check(&key);
    Ok(())
}

async fn send_platform_email(state: &AppState, to: &str, subject: &str, text: &str) {
    let delivery = state
        .providers
        .send_email(&state.db, &state.secrets, to, subject, text, None)
        .await;
    if let Err(err) = delivery.result {
        tracing::warn!(
            "couldn't send sign-up email to {}: {}",
            crate::security::mask_recipient(to),
            err.message
        );
    }
}

/// Creates a new verification link for a user and emails it.
async fn send_verification(state: &AppState, user_id: Uuid, email: &str) -> Result<(), AppError> {
    let token = generate_token("ver");
    sqlx::query(
        "INSERT INTO email_verifications (token_hash, user_id, expires_at)
         VALUES ($1, $2, now() + make_interval(hours => $3))",
    )
    .bind(hash_token(&token))
    .bind(user_id)
    .bind(LINK_HOURS)
    .execute(&state.db)
    .await?;
    let link = format!(
        "{}/verify-email?token={token}",
        state.config.public_base_url.trim_end_matches('/')
    );
    send_platform_email(
        state,
        email,
        "Confirm your email address",
        &format!(
            "Welcome! Confirm your email address to start sending:\n\n{link}\n\nThe link works for {LINK_HOURS} hours. If you didn't sign up, ignore this email."
        ),
    )
    .await;
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignupRequest {
    company_name: String,
    owner_name: String,
    email: String,
    password: String,
}

pub async fn signup(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    Json(req): Json<SignupRequest>,
) -> Result<(StatusCode, Json<Value>), AppError> {
    if !state.config.self_signup {
        return Err(AppError::NotFound(
            "sign-up is not open; contact us to get an account".into(),
        ));
    }
    check_rate(&state, &ip)?;
    let company = req.company_name.trim();
    let owner = req.owner_name.trim();
    if company.is_empty() || company.chars().count() > 200 {
        return Err(AppError::BadRequest(
            "company_name must be 1-200 characters".into(),
        ));
    }
    if owner.is_empty() || owner.chars().count() > 100 {
        return Err(AppError::BadRequest(
            "owner_name must be 1-100 characters".into(),
        ));
    }
    let email = normalize_email(&req.email)
        .ok_or_else(|| AppError::BadRequest("email is not a valid email address".into()))?;
    validate_new_password(&req.password, &email)?;

    // Already registered? Tell the owner of the address, not the caller.
    let existing: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM client_users WHERE lower(email) = $1)")
            .bind(&email)
            .fetch_one(&state.db)
            .await?;
    if existing {
        send_platform_email(
            &state,
            &email,
            "You already have an account",
            "Someone (hopefully you) tried to sign up with this email address, but it already has an account. Log in instead, or reset your password if you've forgotten it.",
        )
        .await;
        return Ok(accepted());
    }

    let password_hash = hash_password(req.password).await?;
    let mut tx = state.db.begin().await?;
    let client_id: Uuid = sqlx::query_scalar(
        "INSERT INTO clients (name, contact_email, signed_up_via) VALUES ($1, $2, 'self') RETURNING id",
    )
    .bind(company)
    .bind(&email)
    .fetch_one(&mut *tx)
    .await?;
    let user_id: Option<Uuid> = sqlx::query_scalar(
        "INSERT INTO client_users (client_id, email, name, password_hash, role, must_change_password)
         VALUES ($1, $2, $3, $4, 'owner', FALSE)
         ON CONFLICT DO NOTHING
         RETURNING id",
    )
    .bind(client_id)
    .bind(&email)
    .bind(owner)
    .bind(password_hash)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(user_id) = user_id else {
        // The same address signed up a moment ago in a parallel request.
        tx.rollback().await?;
        return Ok(accepted());
    };
    audit::record(
        &mut *tx,
        Actor::ClientUser(user_id),
        Some(client_id),
        "client.signup",
        json!({ "company": company, "email": email, "ip": ip }),
    )
    .await?;
    tx.commit().await?;

    send_verification(&state, user_id, &email).await?;
    Ok(accepted())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VerifyRequest {
    token: String,
}

pub async fn verify(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    Json(req): Json<VerifyRequest>,
) -> Result<Json<Value>, AppError> {
    let limiter = &state.security.failed_auth_limiter;
    if !limiter.has_tokens(&ip) {
        return Err(AppError::TooManyRequests);
    }
    let mut tx = state.db.begin().await?;
    // DELETE ... RETURNING: a link works once, even if clicked twice at once.
    let found: Option<(Uuid, bool)> = sqlx::query_as(
        "DELETE FROM email_verifications WHERE token_hash = $1 RETURNING user_id, expires_at > now()",
    )
    .bind(hash_token(req.token.trim()))
    .fetch_optional(&mut *tx)
    .await?;
    let Some((user_id, true)) = found else {
        tx.commit().await?; // an expired token is removed either way
        limiter.check(&ip);
        return Err(AppError::BadRequest(
            "this link is invalid or has expired; ask for a new one at POST /v1/signup/resend"
                .into(),
        ));
    };
    let client_id: Uuid = sqlx::query_scalar(
        "UPDATE client_users SET email_verified_at = COALESCE(email_verified_at, now())
         WHERE id = $1 RETURNING client_id",
    )
    .bind(user_id)
    .fetch_one(&mut *tx)
    .await?;

    // Starter credits, once per company (also guarded by the unique ledger reference).
    for (channel, amount) in [
        (Channel::Sms, state.config.signup_free_sms_credits),
        (Channel::Email, state.config.signup_free_email_credits),
    ] {
        let reference = format!("signup-bonus:{client_id}:{}", channel.as_str());
        let already: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM credit_transactions WHERE kind = 'topup' AND reference = $1)",
        )
        .bind(&reference)
        .fetch_one(&mut *tx)
        .await?;
        if amount > 0 && !already {
            credits::top_up_in_tx(
                &mut tx,
                client_id,
                channel,
                amount,
                0,
                &reference,
                Actor::System,
            )
            .await?;
        }
    }
    // Any other outstanding links for this person are now pointless.
    sqlx::query("DELETE FROM email_verifications WHERE user_id = $1")
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
    audit::record(
        &mut *tx,
        Actor::ClientUser(user_id),
        Some(client_id),
        "user.email_verified",
        json!({}),
    )
    .await?;
    tx.commit().await?;
    Ok(Json(
        json!({ "verified": true, "next": "Log in at POST /v1/auth/login" }),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResendRequest {
    email: String,
}

pub async fn resend(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    Json(req): Json<ResendRequest>,
) -> Result<(StatusCode, Json<Value>), AppError> {
    check_rate(&state, &ip)?;
    if let Some(email) = normalize_email(&req.email) {
        let unverified: Option<Uuid> = sqlx::query_scalar(
            "SELECT id FROM client_users WHERE lower(email) = $1 AND email_verified_at IS NULL",
        )
        .bind(&email)
        .fetch_optional(&state.db)
        .await?;
        if let Some(user_id) = unverified {
            send_verification(&state, user_id, &email).await?;
        }
    }
    // The same answer whether or not there was anything to resend.
    Ok(accepted())
}
