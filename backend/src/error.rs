//! One error type for the whole web API.
//!
//! Every handler returns `Result<Something, AppError>`. If it returns an
//! error, the code at the bottom of this file turns it into an HTTP response
//! with the right status code and a JSON body like:
//!     { "error": "not enough sms credits: need 300, have 120" }

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::json;

#[derive(Debug, thiserror::Error)]
pub enum AppError {
    /// The client sent something wrong (bad phone number, empty message...). HTTP 400
    #[error("{0}")]
    BadRequest(String),

    /// No token, or a wrong/expired one. HTTP 401
    #[error("missing, invalid or expired credentials")]
    Unauthorized,

    /// Wrong email or password. Deliberately vague: we never say WHICH was
    /// wrong, so attackers can't discover which emails have accounts. HTTP 401
    #[error("wrong email or password")]
    LoginFailed,

    /// Valid key, but not allowed (e.g. account suspended). HTTP 403
    #[error("{0}")]
    Forbidden(String),

    /// The thing asked for doesn't exist (or belongs to another client). HTTP 404
    #[error("{0}")]
    NotFound(String),

    /// Clashes with something that already exists (duplicate payment). HTTP 409
    #[error("{0}")]
    Conflict(String),

    /// Not enough credits to send. HTTP 402 "Payment Required".
    #[error("not enough {channel} credits: need {needed}, have {available}")]
    InsufficientCredits {
        channel: &'static str,
        needed: i64,
        available: i64,
    },

    /// Right password, but this account also needs its 6-digit code. HTTP 401
    #[error("two-factor code required")]
    TwoFactorRequired,

    /// Too many requests (rate limit or too many wrong API keys). HTTP 429
    #[error("too many requests — slow down and retry shortly")]
    TooManyRequests,

    /// Something broke on OUR side (database down, a bug). HTTP 500.
    /// The details are logged for us, but hidden from the client.
    #[error("internal server error")]
    Internal(String),
}

/// Lets us use `?` on database calls: any `sqlx::Error` becomes `AppError::Internal`.
impl From<sqlx::Error> for AppError {
    fn from(err: sqlx::Error) -> Self {
        AppError::Internal(err.to_string())
    }
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        let status = match &self {
            AppError::BadRequest(_) => StatusCode::BAD_REQUEST,
            AppError::Unauthorized | AppError::LoginFailed | AppError::TwoFactorRequired => {
                StatusCode::UNAUTHORIZED
            }
            AppError::Forbidden(_) => StatusCode::FORBIDDEN,
            AppError::NotFound(_) => StatusCode::NOT_FOUND,
            AppError::Conflict(_) => StatusCode::CONFLICT,
            AppError::InsufficientCredits { .. } => StatusCode::PAYMENT_REQUIRED,
            AppError::TooManyRequests => StatusCode::TOO_MANY_REQUESTS,
            AppError::Internal(details) => {
                // Log the real reason so we can fix it. Don't show it to clients:
                // error details can reveal table names and other internals to attackers.
                tracing::error!("internal error: {details}");
                StatusCode::INTERNAL_SERVER_ERROR
            }
        };
        let body = match &self {
            // The numbers too, so an app can offer to buy exactly what's missing.
            AppError::InsufficientCredits {
                channel,
                needed,
                available,
            } => json!({
                "error": self.to_string(),
                "channel": channel,
                "needed": needed,
                "available": available,
            }),
            _ => json!({ "error": self.to_string() }),
        };
        let mut response = (status, Json(body)).into_response();
        if status == StatusCode::TOO_MANY_REQUESTS {
            // Tells well-behaved clients how many seconds to wait.
            response.headers_mut().insert(
                axum::http::header::RETRY_AFTER,
                axum::http::HeaderValue::from_static("1"),
            );
        }
        response
    }
}

/// True if a database error means "this row would be a duplicate".
/// We use it to detect double top-ups and repeated Idempotency-Keys.
pub fn is_unique_violation(err: &sqlx::Error) -> bool {
    matches!(err, sqlx::Error::Database(db_err) if db_err.is_unique_violation())
}
