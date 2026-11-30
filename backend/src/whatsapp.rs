//! WhatsApp through Meta's WhatsApp Business Cloud API.
//!
//! Set up as a provider account (channel "whatsapp", kind "whatsapp_cloud"):
//!   settings: phone_number_id, waba_id (WhatsApp Business Account id),
//!             graph_version? (default v21.0)
//!   secret:   access_token (a long-lived system-user token),
//!             app_secret (checks Meta's webhook signatures),
//!             verify_token (any random text; Meta echoes it when you
//!             register the webhook URL)
//!
//! Business-initiated messages must use an APPROVED TEMPLATE. We send
//! `{"type": "template", "template": {"name", "language", "components":
//! [{"type": "body", "parameters": [...]}]}}` and get back a "wamid" id that
//! delivery reports refer to.

use std::time::Duration;

use serde_json::{json, Value};
use uuid::Uuid;

use crate::providers::{FailureKind, SendError};

pub const DEFAULT_GRAPH_VERSION: &str = "v21.0";

pub enum WhatsappProvider {
    /// No WhatsApp account set up: sends wait until staff add one.
    NotConfigured,
    /// Development and tests: pretends to send; templates are approved at once.
    Console,
    Failing {
        kind: FailureKind,
    },
    Cloud {
        http: reqwest::Client,
        /// e.g. https://graph.facebook.com/v21.0
        graph_url: String,
        phone_number_id: String,
        waba_id: String,
        access_token: String,
    },
}

/// What Meta says about a template.
#[derive(Debug, Clone, PartialEq)]
pub struct TemplateState {
    /// pending | approved | rejected | paused | disabled
    pub status: String,
    pub rejection_reason: Option<String>,
}

fn setting<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty())
}

/// Meta's template statuses, in our words.
pub fn map_template_status(meta: &str) -> &'static str {
    match meta.to_ascii_uppercase().as_str() {
        "APPROVED" => "approved",
        "REJECTED" => "rejected",
        "PAUSED" => "paused",
        "DISABLED" => "disabled",
        _ => "pending", // PENDING, IN_APPEAL, PENDING_DELETION...
    }
}

/// Turns a Cloud API error reply into one of our failure kinds.
/// https://developers.facebook.com/docs/whatsapp/cloud-api/support/error-codes
pub fn classify_meta_error(http_status: u16, reply: &Value) -> SendError {
    let code = reply["error"]["code"].as_i64().unwrap_or(0);
    let message = reply["error"]["message"]
        .as_str()
        .unwrap_or("no reason given");
    let text = format!("WhatsApp ({http_status}, code {code}): {message}");
    let kind = match (http_status, code) {
        // Rate limits: slow down, try again later.
        (429, _) | (_, 4 | 80007 | 130429 | 131048 | 131056) => FailureKind::Throttled {
            retry_after_seconds: None,
        },
        // Our token is wrong or expired: an operator must fix it; don't refund yet.
        (401, _) | (_, 190) => FailureKind::Temporary,
        (500..=599, _) | (_, 1 | 2 | 131000 | 131016) => FailureKind::Temporary,
        // Bad number, not on WhatsApp, template problems, policy blocks.
        _ => FailureKind::Permanent,
    };
    SendError {
        kind,
        message: text,
    }
}

impl WhatsappProvider {
    pub fn from_account(kind: &str, settings: &Value, secret: &Value) -> Result<Self, String> {
        Ok(match kind {
            "whatsapp_cloud" => {
                let version = setting(settings, "graph_version").unwrap_or(DEFAULT_GRAPH_VERSION);
                let valid_version = version.starts_with('v')
                    && version[1..].chars().all(|c| c.is_ascii_digit() || c == '.');
                if !valid_version {
                    return Err(format!(
                        "graph_version must look like v21.0 (got {version})"
                    ));
                }
                let need = |value: &Value, key: &str| {
                    setting(value, key)
                        .map(String::from)
                        .ok_or_else(|| format!("WhatsApp Cloud needs \"{key}\""))
                };
                WhatsappProvider::Cloud {
                    http: reqwest::Client::builder()
                        .timeout(Duration::from_secs(15))
                        .build()
                        .map_err(|e| e.to_string())?,
                    graph_url: format!("https://graph.facebook.com/{version}"),
                    phone_number_id: need(settings, "phone_number_id")?,
                    waba_id: need(settings, "waba_id")?,
                    access_token: need(secret, "access_token")?,
                }
            }
            "console" => WhatsappProvider::Console,
            "fail-temporary" => WhatsappProvider::Failing {
                kind: FailureKind::Temporary,
            },
            "fail-permanent" => WhatsappProvider::Failing {
                kind: FailureKind::Permanent,
            },
            other => return Err(format!("\"{other}\" can't send WhatsApp messages")),
        })
    }

    /// Sends one template message. `to` is +2547..., `params` fill {{1}}, {{2}}...
    pub async fn send_template(
        &self,
        to: &str,
        template: &str,
        language: &str,
        params: &[String],
    ) -> Result<String, SendError> {
        match self {
            WhatsappProvider::NotConfigured => Err(SendError::temporary(
                "no WhatsApp provider is set up: add one in the admin API (POST /admin/providers)",
            )),
            WhatsappProvider::Console => {
                tracing::info!(
                    "[CONSOLE WHATSAPP] template={template} to={} ({} values)",
                    crate::security::mask_recipient(to),
                    params.len()
                );
                Ok(format!("wamid.console-{}", Uuid::new_v4()))
            }
            WhatsappProvider::Failing { kind } => Err(crate::providers::simulated_failure(*kind)),
            WhatsappProvider::Cloud {
                http,
                graph_url,
                phone_number_id,
                access_token,
                ..
            } => {
                let parameters: Vec<Value> = params
                    .iter()
                    .map(|p| json!({ "type": "text", "text": p }))
                    .collect();
                let mut template_body =
                    json!({ "name": template, "language": { "code": language } });
                if !parameters.is_empty() {
                    template_body["components"] =
                        json!([{ "type": "body", "parameters": parameters }]);
                }
                let body = json!({
                    "messaging_product": "whatsapp",
                    // The Cloud API wants the number without "+".
                    "to": to.trim_start_matches('+'),
                    "type": "template",
                    "template": template_body,
                });
                let response = http
                    .post(format!("{graph_url}/{phone_number_id}/messages"))
                    .bearer_auth(access_token)
                    .json(&body)
                    .send()
                    .await
                    .map_err(|e| {
                        if e.is_connect() {
                            SendError::temporary(format!("WhatsApp unreachable: {e}"))
                        } else {
                            SendError::uncertain(format!("WhatsApp: no reply after sending ({e})"))
                        }
                    })?;
                let status = response.status().as_u16();
                let reply: Value = match response.json().await {
                    Ok(reply) => reply,
                    Err(e) if (200..300).contains(&status) => {
                        return Err(SendError::uncertain(format!(
                            "WhatsApp accepted but the reply was unreadable: {e}"
                        )))
                    }
                    Err(_) => Value::Null,
                };
                if (200..300).contains(&status) {
                    reply["messages"][0]["id"]
                        .as_str()
                        .map(String::from)
                        .ok_or_else(|| {
                            SendError::uncertain("WhatsApp accepted but sent no message id")
                        })
                } else {
                    Err(classify_meta_error(status, &reply))
                }
            }
        }
    }

    /// Registers a template with Meta. Returns Meta's id and its status.
    pub async fn submit_template(
        &self,
        meta_name: &str,
        language: &str,
        category: &str,
        body: &str,
        examples: &[String],
    ) -> Result<(String, TemplateState), String> {
        match self {
            WhatsappProvider::Console | WhatsappProvider::Failing { .. } => Ok((
                format!("sim-{meta_name}"),
                TemplateState {
                    status: "approved".into(),
                    rejection_reason: None,
                },
            )),
            WhatsappProvider::NotConfigured => {
                Err("no WhatsApp provider is set up yet; ask us to connect WhatsApp".into())
            }
            WhatsappProvider::Cloud {
                http,
                graph_url,
                waba_id,
                access_token,
                ..
            } => {
                let mut component = json!({ "type": "BODY", "text": body });
                if !examples.is_empty() {
                    component["example"] = json!({ "body_text": [examples] });
                }
                let request = json!({
                    "name": meta_name,
                    "language": language,
                    "category": category.to_ascii_uppercase(),
                    "components": [component],
                });
                let reply: Value = http
                    .post(format!("{graph_url}/{waba_id}/message_templates"))
                    .bearer_auth(access_token)
                    .json(&request)
                    .send()
                    .await
                    .map_err(|e| format!("WhatsApp unreachable: {e}"))?
                    .json()
                    .await
                    .map_err(|e| format!("WhatsApp reply unreadable: {e}"))?;
                match reply["id"].as_str() {
                    Some(id) => Ok((
                        id.to_string(),
                        TemplateState {
                            status: map_template_status(
                                reply["status"].as_str().unwrap_or("PENDING"),
                            )
                            .into(),
                            rejection_reason: None,
                        },
                    )),
                    None => Err(format!(
                        "Meta refused the template: {}",
                        reply["error"]["message"]
                            .as_str()
                            .unwrap_or("no reason given")
                    )),
                }
            }
        }
    }

    /// Asks Meta for a template's current status.
    pub async fn template_state(&self, template_id: &str) -> Result<TemplateState, String> {
        match self {
            WhatsappProvider::Console | WhatsappProvider::Failing { .. } => Ok(TemplateState {
                status: "approved".into(),
                rejection_reason: None,
            }),
            WhatsappProvider::NotConfigured => Err("no WhatsApp provider is set up".into()),
            WhatsappProvider::Cloud {
                http,
                graph_url,
                access_token,
                ..
            } => {
                let reply: Value = http
                    .get(format!(
                        "{graph_url}/{template_id}?fields=status,rejected_reason"
                    ))
                    .bearer_auth(access_token)
                    .send()
                    .await
                    .map_err(|e| format!("WhatsApp unreachable: {e}"))?
                    .json()
                    .await
                    .map_err(|e| format!("WhatsApp reply unreadable: {e}"))?;
                let status = reply["status"].as_str().ok_or_else(|| {
                    format!("no status in Meta's reply: {}", reply["error"]["message"])
                })?;
                Ok(TemplateState {
                    status: map_template_status(status).into(),
                    rejection_reason: reply["rejected_reason"]
                        .as_str()
                        .filter(|r| !r.is_empty() && *r != "NONE")
                        .map(String::from),
                })
            }
        }
    }
}

/// The numbered placeholders in a template body: "Hi {{1}}, order {{2}}" -> 2.
/// They must be {{1}}..{{n}} with none skipped. None if they aren't.
pub fn count_params(body: &str) -> Option<usize> {
    let mut seen = Vec::new();
    let mut rest = body;
    while let Some(start) = rest.find("{{") {
        let after = &rest[start + 2..];
        let end = after.find("}}")?;
        let n: usize = after[..end].trim().parse().ok()?;
        seen.push(n);
        rest = &after[end + 2..];
    }
    seen.sort_unstable();
    seen.dedup();
    let contiguous = seen.iter().enumerate().all(|(i, n)| *n == i + 1);
    contiguous.then_some(seen.len())
}

/// The template body with its values filled in (what the recipient reads).
pub fn render(body: &str, params: &[String]) -> String {
    let mut text = body.to_string();
    for (i, value) in params.iter().enumerate() {
        text = text.replace(&format!("{{{{{}}}}}", i + 1), value);
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placeholders_must_be_numbered_in_order() {
        assert_eq!(count_params("Hi {{1}}, your order {{2}} shipped"), Some(2));
        assert_eq!(count_params("No values"), Some(0));
        assert_eq!(count_params("Twice {{1}} and {{1}}"), Some(1));
        assert_eq!(count_params("Skips {{1}} {{3}}"), None);
        assert_eq!(count_params("Named {{name}}"), None);
        assert_eq!(count_params("Unclosed {{1"), None);
        assert_eq!(
            render("Hi {{1}}, order {{2}}", &["Jane".into(), "42".into()]),
            "Hi Jane, order 42"
        );
    }

    #[test]
    fn meta_errors_become_failure_kinds() {
        let reply = |code: i64| json!({ "error": { "code": code, "message": "x" } });
        assert!(matches!(
            classify_meta_error(400, &reply(131056)).kind,
            FailureKind::Throttled { .. }
        ));
        assert_eq!(
            classify_meta_error(401, &reply(190)).kind,
            FailureKind::Temporary
        );
        assert_eq!(
            classify_meta_error(500, &reply(0)).kind,
            FailureKind::Temporary
        );
        assert_eq!(
            classify_meta_error(400, &reply(131026)).kind,
            FailureKind::Permanent
        );
        assert_eq!(map_template_status("APPROVED"), "approved");
        assert_eq!(map_template_status("IN_APPEAL"), "pending");
    }

    #[test]
    fn cloud_accounts_need_their_ids_and_token() {
        let settings = json!({ "phone_number_id": "1", "waba_id": "2" });
        assert!(WhatsappProvider::from_account("whatsapp_cloud", &settings, &json!({})).is_err());
        assert!(WhatsappProvider::from_account(
            "whatsapp_cloud",
            &settings,
            &json!({ "access_token": "t" })
        )
        .is_ok());
        let bad = json!({ "phone_number_id": "1", "waba_id": "2", "graph_version": "21" });
        assert!(WhatsappProvider::from_account(
            "whatsapp_cloud",
            &bad,
            &json!({ "access_token": "t" })
        )
        .is_err());
    }
}
