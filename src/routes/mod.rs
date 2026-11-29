//! The URLs ("routes") the API answers, and which function handles each.
//!
//! There are TWO routers:
//!   * `public_router` — companies (their people and their software). Internet-facing, behind HTTPS.
//!   * `admin_router`  — platform staff. Runs on a separate port that should only be
//!     reachable from your private network or VPN.
//!
//! The permission each endpoint needs is written in its handler's signature
//! (`Member<perm::...>` or `Staff<staff_perm::...>`). Look there, not here.

mod account;
mod admin;
mod api_keys;
mod messages;
pub mod staff;
pub mod topups;
mod users;

use std::time::Duration;

use axum::extract::{DefaultBodyLimit, State};
use axum::http::HeaderMap;
use axum::http::{header, HeaderValue};
use axum::routing::{get, patch, post, put};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};
use tower_http::set_header::SetResponseHeaderLayer;
use tower_http::timeout::TimeoutLayer;
use tower_http::trace::TraceLayer;

use crate::error::AppError;
use crate::AppState;

/// Largest request body we accept: 2 MB. 10,000 phone numbers are ~200 KB, so
/// this is plenty — and it stops attackers sending gigabytes to exhaust memory.
pub const MAX_BODY_BYTES: usize = 2 * 1024 * 1024;

/// A request taking longer than this is cut off (HTTP 408), so slow or stuck
/// connections can't pile up and use all resources.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

pub fn public_router(state: AppState) -> Router {
    let routes = Router::new()
        .route("/health", get(health))
        // ---- Login (company users) ----
        .route("/v1/auth/login", post(users::login))
        .route("/v1/auth/logout", post(users::logout))
        .route("/v1/auth/change-password", post(users::change_password))
        .route("/v1/me", get(users::me))
        // ---- Team & API keys ----
        .route("/v1/users", get(users::list_users).post(users::create_user))
        .route("/v1/users/{id}", patch(users::update_user))
        .route(
            "/v1/api-keys",
            get(api_keys::list_keys).post(api_keys::create_key),
        )
        .route(
            "/v1/api-keys/{id}",
            axum::routing::delete(api_keys::revoke_key),
        )
        // ---- Account ----
        .route("/v1/account", get(account::get_account))
        .route("/v1/account/alerts", put(account::update_alert_settings))
        .route("/v1/account/transactions", get(account::list_transactions))
        .route(
            "/v1/account/notifications",
            get(account::list_notifications),
        )
        // ---- Sending ----
        .route("/v1/sms", post(messages::send_sms))
        .route("/v1/email", post(messages::send_email))
        .route("/v1/batches/{id}", get(messages::batch_status))
        // ---- Buying credits ----
        .route(
            "/v1/topups/mpesa",
            post(topups::start_mpesa_topup).get(topups::list_mpesa_topups),
        )
        .route("/v1/topups/mpesa/{id}", get(topups::get_mpesa_topup))
        // Safaricom calls this; the secret in the path is checked in the handler.
        .route("/webhooks/mpesa/{secret}", post(topups::mpesa_callback));
    with_protection(routes, state)
}

pub fn admin_router(state: AppState) -> Router {
    let routes = Router::new()
        .route("/health", get(health))
        // ---- Staff login ----
        .route("/admin/auth/login", post(staff::login))
        .route("/admin/auth/logout", post(staff::logout))
        .route("/admin/auth/change-password", post(staff::change_password))
        .route("/admin/me", get(staff::me))
        .route("/admin/auth/2fa/setup", post(staff::two_factor_setup))
        .route("/admin/auth/2fa/confirm", post(staff::two_factor_confirm))
        // ---- Staff management ----
        .route(
            "/admin/staff",
            get(staff::list_staff).post(staff::create_staff),
        )
        .route("/admin/staff/{id}", patch(staff::update_staff))
        .route(
            "/admin/staff/{staff_id}/clients/{client_id}",
            put(staff::assign_client).delete(staff::unassign_client),
        )
        .route("/admin/audit-log", get(staff::audit_log))
        // ---- M-Pesa payments nobody could settle automatically ----
        .route(
            "/admin/payments/review",
            get(topups::list_payments_for_review),
        )
        .route(
            "/admin/payments/{id}/resolve",
            post(topups::resolve_payment),
        )
        .route(
            "/admin/payments/{id}/approve",
            post(topups::approve_payment),
        )
        // ---- Companies ----
        .route(
            "/admin/clients",
            post(admin::create_client).get(admin::list_clients),
        )
        .route(
            "/admin/clients/{id}",
            get(admin::get_client).patch(admin::update_client),
        )
        .route("/admin/clients/{id}/topups", post(admin::top_up))
        .route(
            "/admin/clients/{id}/users",
            get(admin::list_client_users).post(admin::create_client_user),
        );
    with_protection(routes, state)
}

/// Layers applied to every request on both routers.
fn with_protection(routes: Router<AppState>, state: AppState) -> Router {
    routes
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .layer(TimeoutLayer::with_status_code(axum::http::StatusCode::REQUEST_TIMEOUT, REQUEST_TIMEOUT))
        // Tell browsers not to guess content types (blocks some attacks)...
        .layer(SetResponseHeaderLayer::overriding(
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        ))
        // ...and never to cache API responses (they contain balances and keys).
        .layer(SetResponseHeaderLayer::overriding(
            header::CACHE_CONTROL,
            HeaderValue::from_static("no-store"),
        ))
        // Log every request (method, path, status, time taken). Bodies and
        // query strings are NOT logged, and secrets in paths are hidden.
        .layer(TraceLayer::new_for_http().make_span_with(|request: &axum::http::Request<axum::body::Body>| {
            tracing::info_span!("request", method = %request.method(), path = %redact_path(request.uri().path()))
        }))
        .with_state(state)
}

/// Returns 200 if the app AND the database are working, 500 otherwise.
async fn health(State(state): State<AppState>) -> Result<Json<Value>, AppError> {
    sqlx::query("SELECT 1").execute(&state.db).await?;
    Ok(Json(json!({ "status": "ok" })))
}

// ---------------------------------------------------------------------------
// Helpers shared by several route files
// ---------------------------------------------------------------------------

/// `?limit=N` for list endpoints. Default 50, never more than 200.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ListParams {
    limit: Option<i64>,
}

impl ListParams {
    pub(crate) fn limit(&self) -> i64 {
        self.limit.unwrap_or(50).clamp(1, 200)
    }
}

/// Reads the optional `Idempotency-Key` header.
pub(crate) fn idempotency_key(headers: &HeaderMap) -> Result<Option<String>, AppError> {
    match headers.get("Idempotency-Key") {
        None => Ok(None),
        Some(value) => {
            let key = value
                .to_str()
                .map_err(|_| AppError::BadRequest("Idempotency-Key must be plain text".into()))?
                .trim();
            if key.is_empty() || key.len() > 200 {
                return Err(AppError::BadRequest(
                    "Idempotency-Key must be 1-200 characters".into(),
                ));
            }
            Ok(Some(key.to_string()))
        }
    }
}

/// Hides secrets that live in URL paths (the M-Pesa callback secret) so they
/// never reach log files: "/webhooks/mpesa/s3cr3t" -> "/webhooks/mpesa/[redacted]".
pub fn redact_path(path: &str) -> String {
    match path.strip_prefix("/webhooks/") {
        Some(rest) => match rest.split_once('/') {
            Some((provider, _secret)) => format!("/webhooks/{provider}/[redacted]"),
            None => path.to_string(),
        },
        None => path.to_string(),
    }
}

pub(crate) fn normalize_login_email(raw: &str) -> String {
    raw.trim().to_lowercase()
}

/// Login brute-force protection: limits wrong passwords per IP address AND
/// per email (so a botnet with many IPs still can't hammer one account).
pub(crate) fn check_login_allowed(
    state: &AppState,
    ip: &str,
    email_key: &str,
) -> Result<(), AppError> {
    let limiter = &state.security.failed_auth_limiter;
    if limiter.has_tokens(ip) && limiter.has_tokens(email_key) {
        Ok(())
    } else {
        Err(AppError::TooManyRequests)
    }
}

pub(crate) fn login_failed(state: &AppState, ip: &str, email_key: &str) -> AppError {
    let limiter = &state.security.failed_auth_limiter;
    let ip_ok = limiter.check(ip);
    let email_ok = limiter.check(email_key);
    tracing::warn!("failed login from {ip}");
    if ip_ok && email_ok {
        AppError::LoginFailed
    } else {
        AppError::TooManyRequests
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn webhook_secrets_never_reach_logs() {
        assert_eq!(
            redact_path("/webhooks/mpesa/s3cr3t-value"),
            "/webhooks/mpesa/[redacted]"
        );
        assert_eq!(
            redact_path("/webhooks/mpesa/a/b"),
            "/webhooks/mpesa/[redacted]"
        );
        assert_eq!(redact_path("/v1/sms"), "/v1/sms");
        assert_eq!(redact_path("/webhooks/mpesa"), "/webhooks/mpesa");
    }
}
