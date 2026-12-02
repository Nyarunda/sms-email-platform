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
pub mod approvals;
mod contacts;
mod delivery;
mod email_domains;
pub mod flows;
pub mod invoices;
mod messages;
pub mod otp;
pub mod payments;
pub mod premium;
mod pricing;
pub(crate) mod providers;
mod send;
pub mod sender_ids;
mod signup;
pub mod smpp_accounts;
pub mod staff;
mod stats;
mod templates;
pub mod topups;
pub mod two_way;
mod users;
mod webhooks;
pub mod whatsapp;

use std::time::Duration;

use axum::extract::{DefaultBodyLimit, State};
use axum::http::HeaderMap;
use axum::http::{header, HeaderValue};
use axum::routing::{delete, get, patch, post, put};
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
        .route("/v1/signup", post(signup::signup))
        .route("/v1/signup/verify", post(signup::verify))
        .route("/v1/signup/resend", post(signup::resend))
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
        .route("/v1/api-keys/{id}", delete(api_keys::revoke_key))
        // ---- Account ----
        .route("/v1/account", get(account::get_account))
        .route("/v1/account/alerts", put(account::update_alert_settings))
        .route(
            "/v1/account/approval-rule",
            get(approvals::get_rule).put(approvals::set_rule),
        )
        .route("/v1/approvals", get(approvals::list_pending))
        .route("/v1/batches/{id}/approve", post(approvals::approve))
        .route("/v1/batches/{id}/reject", post(approvals::reject))
        .route("/v1/account/transactions", get(account::list_transactions))
        .route(
            "/v1/account/notifications",
            get(account::list_notifications),
        )
        .route(
            "/v1/account/notifications/unread",
            get(account::unread_notifications),
        )
        .route(
            "/v1/account/notifications/read",
            post(account::mark_notifications_read),
        )
        // ---- Sending ----
        // ---- Sender IDs and prices ----
        .route(
            "/v1/sender-ids",
            get(sender_ids::list).post(sender_ids::apply),
        )
        .route("/v1/sender-ids/{id}", delete(sender_ids::withdraw))
        .route(
            "/v1/sender-ids/{id}/documents",
            post(sender_ids::upload_document),
        )
        .route(
            "/v1/sender-ids/{id}/documents/{doc_id}",
            delete(sender_ids::delete_document),
        )
        .route("/v1/sender-ids/{id}/submit", post(sender_ids::submit))
        .route(
            "/v1/sender-ids/{id}/default",
            post(sender_ids::make_default),
        )
        .route(
            "/v1/email-domains",
            get(email_domains::list).post(email_domains::add),
        )
        .route("/v1/email-domains/{id}", delete(email_domains::remove))
        .route("/v1/email-domains/{id}/check", post(email_domains::check))
        // ---- Two-way SMS, keywords, one-time codes ----
        .route("/v1/inbound", get(two_way::list_inbound))
        .route("/v1/inbound/{id}/reply", post(two_way::reply))
        .route("/v1/inbound-numbers", get(two_way::list_numbers))
        .route(
            "/v1/keywords",
            get(two_way::list_keywords).post(two_way::create_keyword),
        )
        .route("/v1/keywords/{id}", delete(two_way::delete_keyword))
        .route("/v1/otp/send", post(otp::send_otp))
        .route("/v1/otp/verify", post(otp::verify_otp))
        .route(
            "/webhooks/africastalking-inbound/{secret}",
            post(two_way::africastalking_inbound),
        )
        // ---- SMPP logins ----
        .route(
            "/v1/smpp-accounts",
            get(smpp_accounts::list).post(smpp_accounts::create),
        )
        .route("/v1/smpp-accounts/{id}", patch(smpp_accounts::update))
        .route(
            "/v1/smpp-accounts/{id}/reset-password",
            post(smpp_accounts::reset_password),
        )
        // ---- Premium-rate SMS ----
        .route("/v1/premium/services", get(premium::list))
        .route(
            "/v1/premium/services/{id}/subscribers",
            get(premium::subscribers),
        )
        .route(
            "/v1/premium/services/{id}/send",
            post(premium::send_to_subscribers),
        )
        .route("/v1/premium/reply", post(premium::reply))
        .route("/v1/premium/revenue", get(premium::company_revenue))
        .route(
            "/webhooks/africastalking-subscription/{secret}",
            post(premium::africastalking_subscription),
        )
        // ---- USSD menus and surveys ----
        .route("/v1/flows", get(flows::list).post(flows::create))
        .route(
            "/v1/flows/{id}",
            get(flows::get_one)
                .patch(flows::update)
                .delete(flows::delete),
        )
        .route("/v1/flows/{id}/simulate", post(flows::simulate))
        .route("/v1/flows/{id}/send", post(flows::send_survey))
        .route("/v1/flows/{id}/sessions", get(flows::sessions))
        .route("/v1/flows/{id}/results", get(flows::results))
        .route("/v1/ussd-codes", get(flows::list_codes))
        .route("/v1/ussd-codes/assign", post(flows::assign_code))
        .route(
            "/webhooks/africastalking-ussd/{secret}",
            post(flows::africastalking_ussd),
        )
        // ---- WhatsApp ----
        .route("/v1/whatsapp", post(whatsapp::send))
        .route(
            "/v1/whatsapp/templates",
            get(whatsapp::list_templates).post(whatsapp::create_template),
        )
        .route(
            "/v1/whatsapp/templates/{id}/refresh",
            post(whatsapp::refresh_template),
        )
        .route(
            "/webhooks/whatsapp/{account_id}",
            get(whatsapp::verify_webhook).post(whatsapp::webhook),
        )
        .route("/v1/invoices", get(invoices::list_invoices))
        .route("/v1/invoices/{id}", get(invoices::get_invoice))
        .route("/v1/pricing", get(pricing::price_list))
        .route("/v1/pricing/quote", get(pricing::quote))
        .route("/v1/sms", post(messages::send_sms))
        .route("/v1/email", post(messages::send_email))
        .route("/v1/send", post(send::send))
        .route("/v1/batches/{id}", get(messages::batch_status))
        .route("/v1/batches/{id}/cancel", post(messages::cancel_batch))
        .route(
            "/v1/batches/{id}/retry-failed",
            post(messages::retry_failed),
        )
        .route("/v1/messages", get(messages::list_messages))
        .route("/v1/messages/export", get(messages::export_messages))
        // ---- Scheduled sends ----
        .route("/v1/schedules", get(send::list_schedules))
        .route(
            "/v1/schedules/{id}",
            get(send::get_schedule).delete(send::cancel_schedule),
        )
        .route("/v1/schedules/{id}/pause", post(send::pause_schedule))
        .route("/v1/schedules/{id}/resume", post(send::resume_schedule))
        // ---- Address book & templates ----
        .route(
            "/v1/contacts",
            get(contacts::list_contacts).post(contacts::create_contact),
        )
        .route("/v1/contacts/import", post(contacts::import_contacts))
        .route(
            "/v1/contacts/{id}",
            get(contacts::get_contact)
                .patch(contacts::update_contact)
                .delete(contacts::delete_contact),
        )
        .route(
            "/v1/groups",
            get(contacts::list_groups).post(contacts::create_group),
        )
        .route(
            "/v1/groups/{id}",
            patch(contacts::update_group).delete(contacts::delete_group),
        )
        .route(
            "/v1/groups/{id}/members",
            post(contacts::add_members).delete(contacts::remove_members),
        )
        .route(
            "/v1/templates",
            get(templates::list_templates).post(templates::create_template),
        )
        .route(
            "/v1/templates/{id}",
            get(templates::get_template)
                .patch(templates::update_template)
                .delete(templates::delete_template),
        )
        .route(
            "/v1/templates/{id}/preview",
            post(templates::preview_template),
        )
        // ---- Stats ----
        .route("/v1/stats/summary", get(stats::summary))
        .route("/v1/stats/daily", get(stats::daily))
        // ---- Webhooks to the customer's own system ----
        .route(
            "/v1/webhooks",
            get(webhooks::list_endpoints).post(webhooks::create_endpoint),
        )
        .route("/v1/webhooks/{id}", delete(webhooks::delete_endpoint))
        .route("/v1/webhooks/{id}/test", post(webhooks::test_endpoint))
        .route(
            "/v1/webhooks/{id}/deliveries",
            get(webhooks::list_deliveries),
        )
        // ---- Buying credits ----
        .route(
            "/v1/topups/mpesa",
            post(topups::start_mpesa_topup).get(topups::list_mpesa_topups),
        )
        .route("/v1/topups/mpesa/{id}", get(topups::get_mpesa_topup))
        // Safaricom calls this; the secret in the path is checked in the handler.
        .route("/webhooks/mpesa/{secret}", post(topups::mpesa_callback))
        // ---- Paybill and card/bank payments ----
        .route("/v1/topups/paybill", get(payments::paybill_details))
        .route("/v1/topups/card", post(payments::start_card_payment))
        .route("/v1/topups/card/{id}", get(payments::get_card_payment))
        .route(
            "/webhooks/mpesa-c2b/{secret}/validation",
            post(payments::c2b_validation),
        )
        .route(
            "/webhooks/mpesa-c2b/{secret}/confirmation",
            post(payments::c2b_confirmation),
        )
        .route(
            "/webhooks/pesapal/{account_id}/{secret}",
            get(payments::pesapal_ipn).post(payments::pesapal_ipn),
        )
        // Delivery reports from providers (secret checked in the handlers).
        .route(
            "/webhooks/africastalking/{secret}",
            post(delivery::africastalking_report),
        )
        .route("/webhooks/ses/{secret}", post(delivery::ses_event));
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
        .route("/admin/stats/overview", get(stats::platform_overview))
        .route("/admin/suppressions", get(delivery::list_suppressions))
        .route(
            "/admin/suppressions/{channel}/{recipient}",
            delete(delivery::remove_suppression),
        )
        // ---- Sender ID applications ----
        .route("/admin/sender-ids", get(sender_ids::review_queue))
        .route("/admin/sender-ids/{id}", get(sender_ids::staff_get))
        .route(
            "/admin/sender-ids/{id}/documents/{doc_id}",
            get(sender_ids::download_document),
        )
        .route(
            "/admin/sender-ids/{id}/networks/{network}",
            post(sender_ids::decide),
        )
        // ---- Paybill and card payments needing a person ----
        .route("/admin/paybill", get(payments::list_paybill))
        .route(
            "/admin/paybill/register-urls",
            post(payments::register_c2b_urls),
        )
        .route("/admin/paybill/{id}/assign", post(payments::assign_paybill))
        .route(
            "/admin/paybill/{id}/approve",
            post(payments::approve_paybill),
        )
        .route(
            "/admin/paybill/{id}/returned",
            post(payments::mark_paybill_returned),
        )
        .route("/admin/card-payments", get(payments::list_card_payments))
        .route(
            "/admin/providers/{id}/register-ipn",
            post(providers::register_ipn),
        )
        // ---- Inbound numbers (shortcodes and long numbers we rent) ----
        .route(
            "/admin/inbound-numbers",
            get(two_way::admin_list_numbers).post(two_way::admin_set_number),
        )
        .route(
            "/admin/premium-services",
            get(premium::admin_list).post(premium::admin_create),
        )
        .route("/admin/premium-services/{id}", patch(premium::admin_update))
        .route("/admin/premium-revenue", get(premium::admin_revenue))
        .route(
            "/admin/ussd-codes",
            get(flows::admin_list_codes).post(flows::admin_set_code),
        )
        // ---- Postpaid billing ----
        .route("/admin/clients/{id}/billing", put(invoices::set_billing))
        .route("/admin/invoices", get(invoices::admin_list_invoices))
        .route("/admin/invoices/{id}/mark-paid", post(invoices::mark_paid))
        .route("/admin/invoices/{id}/void", post(invoices::void_invoice))
        // ---- Prices ----
        .route("/admin/pricing", get(pricing::admin_price_list))
        .route("/admin/pricing/{channel}", put(pricing::set_tiers))
        .route(
            "/admin/clients/{id}/prices",
            put(pricing::set_client_prices),
        )
        // ---- Provider accounts (who delivers SMS and email) ----
        .route(
            "/admin/providers",
            get(providers::list_providers).post(providers::create_provider),
        )
        .route("/admin/providers/{id}", patch(providers::update_provider))
        .route("/admin/providers/{id}/test", post(providers::test_provider))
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
        .route("/admin/messages", get(admin::search_messages))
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
