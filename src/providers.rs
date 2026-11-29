//! Providers: the outside companies that actually deliver SMS and email.
//!
//! We don't connect to phone networks or run mail servers ourselves. We call:
//!   * SMS:   Africa's Talking (built in), or any HTTP SMS API ("http")
//!   * Email: Amazon SES (built in), or any HTTP email API ("http")
//!
//! Each provider is an `enum`. Choose one with SMS_PROVIDER / EMAIL_PROVIDER:
//!   * `console`        — prints instead of sending. Free and safe for learning.
//!   * `africastalking` — real SMS through Africa's Talking.
//!   * `ses`            — real email through Amazon SES.
//!   * `http`           — a generic JSON API; adapt the fields marked ADAPT THIS.
//!   * `fail-temporary` / `fail-permanent` — always fail. For tests, and for
//!     checking on a staging server that retries and refunds work.
//!
//! THE MOST IMPORTANT JOB OF THIS FILE: deciding whether a failure is
//! TEMPORARY (try again later) or PERMANENT (give up and refund). Getting that
//! wrong either spams retries forever or refunds messages that would have gone.

use std::time::Duration;

use aws_sdk_sesv2::error::{DisplayErrorContext, ProvideErrorMetadata, SdkError};
use aws_sdk_sesv2::types::{Body, Content, Destination, EmailContent, Message};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::config::Config;

/// What KIND of failure a send was. The worker treats each one differently,
/// so getting this right matters more than the error text.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FailureKind {
    /// We know the message did NOT go out (couldn't connect, provider said
    /// "server error" before accepting it). Safe to try again later.
    Temporary,
    /// It will never work (invalid number, blocked recipient). Refund now.
    Permanent,
    /// The provider said "slow down" (HTTP 429, SES throttling). Not the
    /// message's fault: try again later WITHOUT using up one of its attempts,
    /// and slow our sending down.
    Throttled { retry_after_seconds: Option<f64> },
    /// We DON'T KNOW whether it went out: the request may have reached the
    /// provider but the reply was lost (timeout, connection cut mid-reply,
    /// unreadable success reply). Resending risks a duplicate; not resending
    /// risks a gap. LEASE_EXPIRY_POLICY decides (see worker.rs).
    Uncertain,
}

/// Why a send failed, and what kind of failure it was.
#[derive(Debug)]
pub struct SendError {
    pub kind: FailureKind,
    pub message: String,
}

impl SendError {
    fn new(kind: FailureKind, message: impl Into<String>) -> Self {
        SendError {
            kind,
            message: message.into(),
        }
    }
    fn temporary(message: impl Into<String>) -> Self {
        Self::new(FailureKind::Temporary, message)
    }
    fn permanent(message: impl Into<String>) -> Self {
        Self::new(FailureKind::Permanent, message)
    }
    fn throttled(retry_after_seconds: Option<f64>, message: impl Into<String>) -> Self {
        Self::new(
            FailureKind::Throttled {
                retry_after_seconds,
            },
            message,
        )
    }
    fn uncertain(message: impl Into<String>) -> Self {
        Self::new(FailureKind::Uncertain, message)
    }
    /// Might trying again ever work?
    pub fn retryable(&self) -> bool {
        self.kind != FailureKind::Permanent
    }
}

/// Network errors from reqwest: was the request possibly delivered?
/// A CONNECT error means we never reached the provider: nothing was sent.
/// Anything after connecting (timeout, connection reset while waiting for
/// the reply) means the provider may have received and sent the message.
fn classify_network_error(provider: &str, err: &reqwest::Error) -> SendError {
    if err.is_connect() {
        SendError::temporary(format!("{provider} unreachable: {err}"))
    } else {
        SendError::uncertain(format!("{provider}: no reply after sending ({err})"))
    }
}

/// Reads a `Retry-After: <seconds>` header, if the provider sent one.
fn retry_after(headers: &reqwest::header::HeaderMap) -> Option<f64> {
    headers
        .get(reqwest::header::RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|s| s.is_finite() && *s >= 0.0)
}

// ===========================================================================
// SMS
// ===========================================================================

pub enum SmsProvider {
    Console,
    /// Always fails with this kind: for tests and staging drills.
    Failing {
        kind: FailureKind,
    },
    AfricasTalking {
        client: reqwest::Client,
        url: String,
        username: String,
        api_key: String,
        default_sender: String,
    },
    Http {
        client: reqwest::Client,
        url: String,
        api_key: String,
        default_sender: String,
    },
}

impl SmsProvider {
    pub fn from_config(config: &Config) -> Self {
        match config.sms_provider.as_str() {
            "africastalking" => SmsProvider::AfricasTalking {
                client: http_client(),
                url: config.africastalking_url.clone(),
                username: config.africastalking_username.clone(),
                api_key: config.africastalking_api_key.clone(),
                default_sender: config.sms_default_sender.clone(),
            },
            "http" => SmsProvider::Http {
                client: http_client(),
                url: config.sms_api_url.clone(),
                api_key: config.sms_api_key.clone(),
                default_sender: config.sms_default_sender.clone(),
            },
            "fail-temporary" => SmsProvider::Failing {
                kind: FailureKind::Temporary,
            },
            "fail-permanent" => SmsProvider::Failing {
                kind: FailureKind::Permanent,
            },
            "fail-throttled" => SmsProvider::Failing {
                kind: FailureKind::Throttled {
                    retry_after_seconds: None,
                },
            },
            "fail-uncertain" => SmsProvider::Failing {
                kind: FailureKind::Uncertain,
            },
            _ => SmsProvider::Console,
        }
    }

    /// Sends one SMS. On success returns the provider's id for the message.
    pub async fn send(
        &self,
        to: &str,
        text: &str,
        sender: Option<&str>,
    ) -> Result<String, SendError> {
        match self {
            SmsProvider::Console => {
                // Development only (refused when APP_ENV=production). Even so,
                // the number is masked and the text isn't printed.
                tracing::info!(
                    "[CONSOLE SMS] from={:?} to={} ({} characters)",
                    sender,
                    crate::security::mask_recipient(to),
                    text.chars().count()
                );
                Ok(format!("console-{}", Uuid::new_v4()))
            }
            SmsProvider::Failing { kind } => Err(simulated_failure(*kind)),
            SmsProvider::AfricasTalking {
                client,
                url,
                username,
                api_key,
                default_sender,
            } => {
                let from = sender
                    .filter(|s| !s.is_empty())
                    .unwrap_or(default_sender.as_str());
                send_africastalking(client, url, username, api_key, to, text, from).await
            }
            SmsProvider::Http {
                client,
                url,
                api_key,
                default_sender,
            } => {
                // ADAPT THIS: change the field names to what your SMS provider expects.
                let body = json!({ "from": sender.unwrap_or(default_sender.as_str()), "to": to, "message": text });
                post_json(client, url, api_key, &body).await
            }
        }
    }
}

/// Africa's Talking: POST form fields to /version1/messaging with an `apiKey`
/// header. The reply lists each recipient with a `statusCode`.
async fn send_africastalking(
    client: &reqwest::Client,
    url: &str,
    username: &str,
    api_key: &str,
    to: &str,
    text: &str,
    from: &str,
) -> Result<String, SendError> {
    let mut fields = vec![("username", username), ("to", to), ("message", text)];
    // In the sandbox, and until a sender ID is approved, leave `from` out.
    if !from.is_empty() {
        fields.push(("from", from));
    }

    let response = client
        .post(url)
        .header("apiKey", api_key)
        .header("Accept", "application/json")
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body(form_encode(&fields))
        .send()
        .await
        .map_err(|e| classify_network_error("Africa's Talking", &e))?;

    let status = response.status();
    let wait = retry_after(response.headers());
    // A success status whose body we then fail to read: the SMS was probably
    // accepted, we just can't see the id. That's "uncertain", not "temporary".
    let text = match response.text().await {
        Ok(text) => text,
        Err(e) if status.is_success() => {
            return Err(SendError::uncertain(format!(
                "Africa's Talking reply lost: {e}"
            )))
        }
        Err(_) => String::new(),
    };
    if status.as_u16() == 401 {
        // Our API key is wrong. Retry (an operator must fix the key); don't refund yet.
        tracing::error!("Africa's Talking rejected our API key — check AFRICASTALKING_API_KEY");
        return Err(SendError::temporary(
            "Africa's Talking: authentication failed",
        ));
    }
    if status.as_u16() == 429 {
        return Err(SendError::throttled(
            wait,
            "Africa's Talking: too many requests",
        ));
    }
    if status.is_server_error() {
        return Err(SendError::temporary(format!(
            "Africa's Talking returned {status}"
        )));
    }
    let reply: Value = serde_json::from_str(&text).map_err(|_| {
        if status.is_success() {
            SendError::uncertain(format!(
                "Africa's Talking success reply not understood ({status})"
            ))
        } else {
            SendError::temporary(format!("Africa's Talking reply not understood ({status})"))
        }
    })?;
    interpret_africastalking_reply(&reply)
}

/// Turns Africa's Talking's reply into success or a classified failure.
/// Status codes: 100 Processed, 101 Sent, 102 Queued, 401 RiskHold,
/// 402 InvalidSenderId, 403 InvalidPhoneNumber, 405 InsufficientBalance,
/// 406 UserInBlacklist, 407 CouldNotRoute, 500 InternalServerError,
/// 501 GatewayError, 502 RejectedByGateway.
pub fn interpret_africastalking_reply(reply: &Value) -> Result<String, SendError> {
    let data = &reply["SMSMessageData"];
    let Some(recipient) = data["Recipients"].as_array().and_then(|r| r.first()) else {
        // No recipient accepted; `Message` says why (e.g. "InvalidSenderId").
        let why = data["Message"].as_str().unwrap_or("no recipients accepted");
        return Err(SendError::permanent(format!("Africa's Talking: {why}")));
    };
    let code = recipient["statusCode"].as_i64().unwrap_or(0);
    let status = recipient["status"].as_str().unwrap_or("unknown");
    match code {
        100..=102 => Ok(recipient["messageId"]
            .as_str()
            .unwrap_or("unknown")
            .to_string()),
        // Our Africa's Talking account ran out of money, or their side failed:
        // temporary. (405 also alerts us: someone must top up the AT account.)
        405 | 500 | 501 => {
            if code == 405 {
                tracing::error!("Africa's Talking account balance is too low — top it up");
            }
            Err(SendError::temporary(format!(
                "Africa's Talking: {status} ({code})"
            )))
        }
        // Bad number, blocked recipient, unapproved sender, no route, carrier rejected.
        _ => Err(SendError::permanent(format!(
            "Africa's Talking: {status} ({code})"
        ))),
    }
}

// ===========================================================================
// Email
// ===========================================================================

pub enum EmailProvider {
    Console,
    /// Always fails with this kind: for tests and staging drills.
    Failing {
        kind: FailureKind,
    },
    Ses {
        client: aws_sdk_sesv2::Client,
        from: String,
        configuration_set: Option<String>,
    },
    Http {
        client: reqwest::Client,
        url: String,
        api_key: String,
        from: String,
    },
}

impl EmailProvider {
    /// `async` because the SES client loads AWS credentials and region from
    /// the environment (AWS_ACCESS_KEY_ID / AWS_SECRET_ACCESS_KEY / AWS_REGION,
    /// or the server's IAM role — the safer option in production).
    pub async fn from_config(config: &Config) -> Self {
        match config.email_provider.as_str() {
            "ses" => {
                let aws = aws_config::load_from_env().await;
                EmailProvider::Ses {
                    client: aws_sdk_sesv2::Client::new(&aws),
                    from: config.email_from.clone(),
                    configuration_set: config.ses_configuration_set.clone(),
                }
            }
            "http" => EmailProvider::Http {
                client: http_client(),
                url: config.email_api_url.clone(),
                api_key: config.email_api_key.clone(),
                from: config.email_from.clone(),
            },
            "fail-temporary" => EmailProvider::Failing {
                kind: FailureKind::Temporary,
            },
            "fail-permanent" => EmailProvider::Failing {
                kind: FailureKind::Permanent,
            },
            "fail-throttled" => EmailProvider::Failing {
                kind: FailureKind::Throttled {
                    retry_after_seconds: None,
                },
            },
            "fail-uncertain" => EmailProvider::Failing {
                kind: FailureKind::Uncertain,
            },
            _ => EmailProvider::Console,
        }
    }

    /// Sends one email: a plain-text body, plus an optional HTML version.
    /// (Always sending text too helps deliverability and accessibility.)
    /// On success returns the provider's id for the message.
    pub async fn send(
        &self,
        to: &str,
        subject: &str,
        body_text: &str,
        body_html: Option<&str>,
    ) -> Result<String, SendError> {
        match self {
            EmailProvider::Console => {
                // Development only. The address is masked; the body isn't printed.
                tracing::info!(
                    "[CONSOLE EMAIL] to={} subject={subject:?} ({} characters{})",
                    crate::security::mask_recipient(to),
                    body_text.chars().count(),
                    if body_html.is_some() {
                        ", with HTML"
                    } else {
                        ""
                    }
                );
                Ok(format!("console-{}", Uuid::new_v4()))
            }
            EmailProvider::Failing { kind } => Err(simulated_failure(*kind)),
            EmailProvider::Ses {
                client,
                from,
                configuration_set,
            } => {
                send_ses(
                    client,
                    from,
                    configuration_set.as_deref(),
                    to,
                    subject,
                    body_text,
                    body_html,
                )
                .await
            }
            EmailProvider::Http {
                client,
                url,
                api_key,
                from,
            } => {
                // ADAPT THIS: change the field names to what your email provider expects.
                let body = json!({ "from": from, "to": to, "subject": subject, "text": body_text, "html": body_html });
                post_json(client, url, api_key, &body).await
            }
        }
    }
}

async fn send_ses(
    client: &aws_sdk_sesv2::Client,
    from: &str,
    configuration_set: Option<&str>,
    to: &str,
    subject: &str,
    body_text: &str,
    body_html: Option<&str>,
) -> Result<String, SendError> {
    let subject = Content::builder()
        .data(subject)
        .charset("UTF-8")
        .build()
        .map_err(|e| SendError::permanent(format!("invalid subject: {e}")))?;
    let text = Content::builder()
        .data(body_text)
        .charset("UTF-8")
        .build()
        .map_err(|e| SendError::permanent(format!("invalid body: {e}")))?;
    let html = match body_html {
        Some(html) => Some(
            Content::builder()
                .data(html)
                .charset("UTF-8")
                .build()
                .map_err(|e| SendError::permanent(format!("invalid HTML body: {e}")))?,
        ),
        None => None,
    };
    let body = Body::builder().text(text).set_html(html).build();
    let message = Message::builder().subject(subject).body(body).build();

    let result = client
        .send_email()
        .from_email_address(from)
        .destination(Destination::builder().to_addresses(to).build())
        .content(EmailContent::builder().simple(message).build())
        // A configuration set lets SES report deliveries, bounces and complaints.
        .set_configuration_set_name(configuration_set.map(String::from))
        .send()
        .await;

    match result {
        Ok(output) => Ok(output.message_id().unwrap_or("unknown").to_string()),
        Err(err) => Err(classify_ses_error(&err)),
    }
}

/// SES errors: throttling and outages are temporary; a rejected message
/// (e.g. unverified recipient while in the SES sandbox) is permanent.
fn classify_ses_error<E, R>(err: &SdkError<E, R>) -> SendError
where
    E: ProvideErrorMetadata + std::error::Error + Send + Sync + 'static,
    R: std::fmt::Debug,
{
    let message = format!("Amazon SES: {}", DisplayErrorContext(err));
    match err {
        // The request couldn't be sent at all (DNS, connection refused...).
        SdkError::DispatchFailure(_) => SendError::temporary(message),
        // Sent, but the reply timed out or couldn't be read: SES may have
        // accepted the email.
        SdkError::TimeoutError(_) | SdkError::ResponseError(_) => SendError::uncertain(message),
        SdkError::ServiceError(_) => match err.code() {
            Some(
                "TooManyRequestsException"
                | "LimitExceededException"
                | "ThrottlingException"
                | "Throttling",
            ) => SendError::throttled(None, message),
            Some(
                "InternalFailure"
                | "ServiceUnavailable"
                // Our whole account is paused: wait for an operator rather than refund at once.
                | "SendingPausedException"
                | "AccountSuspendedException",
            ) => SendError::temporary(message),
            _ => SendError::permanent(message),
        },
        _ => SendError::permanent(message),
    }
}

// ===========================================================================
// Shared helpers
// ===========================================================================

fn simulated_failure(kind: FailureKind) -> SendError {
    SendError::new(kind, format!("simulated {kind:?} failure"))
}

/// One reusable HTTP client: keeps connections open, which makes bulk sending much faster.
fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(15)) // never wait forever for a slow provider
        .build()
        .expect("failed to build HTTP client")
}

/// `application/x-www-form-urlencoded`: spaces become `+`, everything that
/// isn't a plain letter/digit becomes `%XX`.
pub fn form_encode(fields: &[(&str, &str)]) -> String {
    fn encode(text: &str) -> String {
        text.bytes()
            .map(|b| match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'*' => {
                    (b as char).to_string()
                }
                b' ' => "+".to_string(),
                _ => format!("%{b:02X}"),
            })
            .collect()
    }
    fields
        .iter()
        .map(|(k, v)| format!("{}={}", encode(k), encode(v)))
        .collect::<Vec<_>>()
        .join("&")
}

/// POSTs JSON to a generic provider and classifies the result.
async fn post_json(
    client: &reqwest::Client,
    url: &str,
    api_key: &str,
    body: &Value,
) -> Result<String, SendError> {
    let response = client
        .post(url)
        .bearer_auth(api_key) // ADAPT THIS if your provider uses a different auth header
        .json(body)
        .send()
        .await
        .map_err(|err| classify_network_error("provider", &err))?;

    let status = response.status();
    let wait = retry_after(response.headers());
    let text = response.text().await.unwrap_or_default();

    if status.is_success() {
        // ADAPT THIS: many providers return {"id": "..."}; read yours from their docs.
        let id = serde_json::from_str::<Value>(&text)
            .ok()
            .and_then(|json| json.get("id").and_then(|id| id.as_str()).map(String::from))
            .unwrap_or_else(|| "unknown".to_string());
        Ok(id)
    } else {
        let short_text: String = text.chars().take(300).collect();
        let message = format!("provider returned {status}: {short_text}");
        Err(if status.as_u16() == 429 {
            SendError::throttled(wait, message) // "slow down"
        } else if status.is_server_error() {
            SendError::temporary(message) // their server had a problem
        } else {
            SendError::permanent(message) // 4xx: our request was refused
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn africastalking_success_and_failures() {
        let sent = json!({"SMSMessageData":{"Message":"Sent to 1/1 Total Cost: KES 0.8000","Recipients":[
            {"number":"+254712345678","statusCode":101,"status":"Success","cost":"KES 0.8000","messageId":"ATXid_1"}]}});
        assert_eq!(interpret_africastalking_reply(&sent).unwrap(), "ATXid_1");

        let blacklisted = json!({"SMSMessageData":{"Message":"","Recipients":[
            {"number":"+254712345678","statusCode":406,"status":"UserInBlacklist","messageId":"None"}]}});
        assert!(!interpret_africastalking_reply(&blacklisted)
            .unwrap_err()
            .retryable());

        let low_balance = json!({"SMSMessageData":{"Recipients":[{"statusCode":405,"status":"InsufficientBalance"}]}});
        assert!(interpret_africastalking_reply(&low_balance)
            .unwrap_err()
            .retryable());

        let gateway =
            json!({"SMSMessageData":{"Recipients":[{"statusCode":501,"status":"GatewayError"}]}});
        assert!(interpret_africastalking_reply(&gateway)
            .unwrap_err()
            .retryable());

        let nobody = json!({"SMSMessageData":{"Message":"InvalidSenderId","Recipients":[]}});
        let err = interpret_africastalking_reply(&nobody).unwrap_err();
        assert!(!err.retryable());
        assert!(err.message.contains("InvalidSenderId"));
    }

    #[test]
    fn form_encoding() {
        assert_eq!(
            form_encode(&[("to", "+254712345678"), ("message", "Hi & bye 100%")]),
            "to=%2B254712345678&message=Hi+%26+bye+100%25"
        );
    }
}
