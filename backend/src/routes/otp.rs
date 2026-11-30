//! One-time codes (OTPs) as a service.
//!
//!   POST /v1/otp/send     { channel, to, length?, ttl_seconds?, message?, from? }
//!   POST /v1/otp/verify   { otp_id, code }
//!
//! We generate the code, send it (charged like any message, but sent ahead
//! of the company's bulk traffic), and check it later. The code itself is
//! never stored: only a hash of "<otp id>:<code>".
//!
//! Safety rules:
//!   * a code works ONCE, and only until it expires (default 5 minutes);
//!   * 5 wrong guesses and the code is dead;
//!   * at most 5 codes per destination per 15 minutes per company (stops
//!     someone using the company's OTP form to flood a victim's phone).
//!
//! Permissions: sending or checking an SMS code needs sms:send; email codes
//! need email:send. API keys may use OTPs (that's what servers do).

use axum::extract::State;
use axum::http::StatusCode;
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::auth::{constant_time_eq, hash_token, ClientSession};
use crate::error::AppError;
use crate::models::Channel;
use crate::permissions::ClientPermission;
use crate::sending::{self, NewBatch, NewMessage};
use crate::sms_segments::sms_segments;
use crate::timestamp::Timestamp;
use crate::validation::{normalize_email, normalize_phone};
use crate::AppState;

const MAX_PER_WINDOW: i64 = 5;
const WINDOW_MINUTES: i32 = 15;

fn permission_for(channel: Channel) -> ClientPermission {
    match channel {
        Channel::Sms => ClientPermission::SmsSend,
        Channel::Email => ClientPermission::EmailSend,
        Channel::Whatsapp => ClientPermission::WhatsappSend,
    }
}

/// `length` random digits. A random UUID has 122 random bits from the
/// operating system; 10^8 is tiny next to that, so the digits are even.
pub fn random_code(length: u32) -> String {
    let n = Uuid::new_v4().as_u128() % 10u128.pow(length);
    format!("{n:0width$}", width = length as usize)
}

fn code_hash(otp_id: Uuid, code: &str) -> String {
    hash_token(&format!("{otp_id}:{}", code.trim()))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SendOtp {
    channel: Channel,
    to: String,
    /// Digits in the code: 4-8 (default 6).
    length: Option<u32>,
    /// How long the code works: 60-1800 seconds (default 300).
    ttl_seconds: Option<i32>,
    /// Your own wording; must contain {code}. Default: "Your verification code is {code}."
    message: Option<String>,
    /// SMS: an active sender ID. Email: an address on a verified domain.
    from: Option<String>,
}

pub async fn send_otp(
    State(state): State<AppState>,
    ClientSession(client): ClientSession,
    Json(req): Json<SendOtp>,
) -> Result<(StatusCode, Json<Value>), AppError> {
    client.require(permission_for(req.channel))?;
    if req.channel == Channel::Whatsapp {
        return Err(AppError::BadRequest(
            "one-time codes go by sms or email (WhatsApp needs an approved authentication template)".into(),
        ));
    }
    let length = req.length.unwrap_or(6);
    if !(4..=8).contains(&length) {
        return Err(AppError::BadRequest("length must be 4-8 digits".into()));
    }
    let ttl = req.ttl_seconds.unwrap_or(300);
    if !(60..=1800).contains(&ttl) {
        return Err(AppError::BadRequest("ttl_seconds must be 60-1800".into()));
    }
    let to = match req.channel {
        Channel::Sms | Channel::Whatsapp => normalize_phone(&req.to),
        Channel::Email => normalize_email(&req.to),
    }
    .ok_or_else(|| {
        AppError::BadRequest("to is not a valid phone number or email address".into())
    })?;
    let template = req
        .message
        .unwrap_or_else(|| "Your verification code is {code}.".into());
    if !template.contains("{code}") || template.chars().count() > 300 {
        return Err(AppError::BadRequest(
            "message must contain {code} and be at most 300 characters".into(),
        ));
    }

    let recent: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM otps
         WHERE client_id = $1 AND destination = $2 AND created_at > now() - make_interval(mins => $3)",
    )
    .bind(client.client_id)
    .bind(&to)
    .bind(WINDOW_MINUTES)
    .fetch_one(&state.db)
    .await?;
    if recent >= MAX_PER_WINDOW {
        return Err(AppError::TooManyRequests);
    }

    let (sender_id, from_address) = match req.channel {
        Channel::Sms => (
            sending::sender_for(&state, client.client_id, req.from.as_deref()).await?,
            None,
        ),
        Channel::Email => (
            None,
            sending::email_from_for(&state, client.client_id, req.from.as_deref()).await?,
        ),
        Channel::Whatsapp => (None, None), // refused above
    };
    let otp_id = Uuid::new_v4();
    let code = random_code(length);
    let text = template.replace("{code}", &code);
    let credits = match req.channel {
        Channel::Sms => sms_segments(&text),
        Channel::Email | Channel::Whatsapp => 1,
    };
    let batch = NewBatch {
        channel: req.channel,
        sender_id,
        from_address,
        urgent: true, // ahead of the company's own bulk sends
        wa_template_id: None,
        wa_params: None,
        subject: (req.channel == Channel::Email).then(|| "Your verification code".to_string()),
        body: text,
        body_html: None,
        messages: vec![NewMessage::plain(to.clone(), credits)],
        hold: None,
        premium: None,
    };
    let queued = sending::queue_batch(&state, client.client_id, None, batch).await?;
    let batch_id = queued["batch_id"]
        .as_str()
        .and_then(|id| id.parse::<Uuid>().ok());

    let expires_at: Timestamp = sqlx::query_scalar(
        "INSERT INTO otps (id, client_id, channel, destination, code_hash, expires_at, batch_id)
         VALUES ($1, $2, $3, $4, $5, now() + make_interval(secs => $6), $7)
         RETURNING expires_at",
    )
    .bind(otp_id)
    .bind(client.client_id)
    .bind(req.channel.as_str())
    .bind(&to)
    .bind(code_hash(otp_id, &code))
    .bind(f64::from(ttl))
    .bind(batch_id)
    .fetch_one(&state.db)
    .await?;
    Ok((
        StatusCode::ACCEPTED,
        Json(json!({ "otp_id": otp_id, "expires_at": expires_at, "batch_id": batch_id })),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VerifyOtp {
    otp_id: Uuid,
    code: String,
}

pub async fn verify_otp(
    State(state): State<AppState>,
    ClientSession(client): ClientSession,
    Json(req): Json<VerifyOtp>,
) -> Result<Json<Value>, AppError> {
    let mut tx = state.db.begin().await?;
    // FOR UPDATE: two checks of the same code at once can't both succeed.
    let row: Option<(String, String, i32, i32, bool, bool)> = sqlx::query_as(
        "SELECT channel, code_hash, attempts, max_attempts, verified_at IS NOT NULL, expires_at < now()
         FROM otps WHERE id = $1 AND client_id = $2 FOR UPDATE",
    )
    .bind(req.otp_id)
    .bind(client.client_id)
    .fetch_optional(&mut *tx)
    .await?;
    let (channel, stored, attempts, max_attempts, used, expired) =
        row.ok_or_else(|| AppError::NotFound("code not found".into()))?;
    let channel =
        Channel::parse(&channel).ok_or_else(|| AppError::Internal("bad channel".into()))?;
    client.require(permission_for(channel))?;

    let invalid = |reason: &str| Json(json!({ "valid": false, "reason": reason }));
    if used {
        return Ok(invalid("already used"));
    }
    if expired {
        return Ok(invalid("expired"));
    }
    if attempts >= max_attempts {
        return Ok(invalid("too many attempts"));
    }
    let matches = constant_time_eq(
        code_hash(req.otp_id, &req.code).as_bytes(),
        stored.as_bytes(),
    );
    if matches {
        sqlx::query("UPDATE otps SET verified_at = now(), attempts = attempts + 1 WHERE id = $1")
            .bind(req.otp_id)
            .execute(&mut *tx)
            .await?;
    } else {
        sqlx::query("UPDATE otps SET attempts = attempts + 1 WHERE id = $1")
            .bind(req.otp_id)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(if matches {
        Json(json!({ "valid": true }))
    } else {
        Json(
            json!({ "valid": false, "reason": "wrong code", "attempts_left": (max_attempts - attempts - 1).max(0) }),
        )
    })
}

/// Tests need the code, which is only ever sent: this rebuilds the hash
/// check for a code they choose by planting it. (Not used by the app.)
pub fn hash_for_tests(otp_id: Uuid, code: &str) -> String {
    code_hash(otp_id, code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_have_the_right_length() {
        for length in 4..=8 {
            let code = random_code(length);
            assert_eq!(code.len(), length as usize);
            assert!(code.chars().all(|c| c.is_ascii_digit()));
        }
    }
}
