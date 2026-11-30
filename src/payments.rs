//! Card and bank payments through a payment provider (PesaPal API 3.0).
//!
//! We never see card numbers. The flow:
//!   1. We place an ORDER with the provider (amount, our reference) and get
//!      back a REDIRECT URL to the provider's secure payment page.
//!   2. The customer pays there by card, bank or mobile money.
//!   3. The provider calls our IPN URL ("instant payment notification").
//!   4. Like M-Pesa callbacks, that call is only a HINT: we ask the provider
//!      for the order's real status before adding credits.
//!
//! The provider is a provider account (channel "payments") that staff set up
//! in the admin. Kinds:
//!   pesapal   settings: environment ("sandbox" or "live"), ipn_id (set by
//!                       POST /admin/providers/{id}/register-ipn)
//!             secret:   consumer_key, consumer_secret
//!   console / fail-permanent   test kinds: every order succeeds / fails.

use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tokio::sync::Mutex;

pub const PESAPAL_SANDBOX: &str = "https://cybqa.pesapal.com/pesapalv3";
pub const PESAPAL_LIVE: &str = "https://pay.pesapal.com/v3";

/// Why a call to the payment provider failed.
#[derive(Debug)]
pub struct PaymentError(pub String);

impl std::fmt::Display for PaymentError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// An order the provider accepted.
#[derive(Debug, Clone)]
pub struct Order {
    pub tracking_id: String,
    pub redirect_url: String,
}

/// What the provider says about an order.
#[derive(Debug, Clone, PartialEq)]
pub enum OrderStatus {
    /// Not paid (yet). Customers often open the page and walk away.
    Pending,
    Completed {
        amount_kes: i64,
        method: String,
        confirmation_code: String,
    },
    Failed {
        description: String,
    },
    /// Paid, then reversed by the provider (e.g. a card chargeback).
    Reversed,
}

pub enum CardGateway {
    PesaPal(PesaPalClient),
    /// Test kinds: `Some(status)` is what every order ends as.
    Simulated(OrderStatus),
}

pub struct PesaPalClient {
    http: reqwest::Client,
    base_url: String,
    consumer_key: String,
    consumer_secret: String,
    ipn_id: Option<String>,
    /// Tokens last 5 minutes; reuse one until shortly before it expires.
    token: Mutex<Option<(String, Instant)>>,
}

fn setting<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty())
}

impl CardGateway {
    pub fn from_account(kind: &str, settings: &Value, secret: &Value) -> Result<Self, String> {
        match kind {
            "pesapal" => {
                let base_url = match setting(settings, "environment").unwrap_or("sandbox") {
                    "sandbox" => PESAPAL_SANDBOX,
                    "live" => PESAPAL_LIVE,
                    other => {
                        return Err(format!("environment must be sandbox or live (got {other})"))
                    }
                };
                let need = |key: &str| {
                    setting(secret, key)
                        .map(String::from)
                        .ok_or_else(|| format!("PesaPal needs \"{key}\""))
                };
                Ok(CardGateway::PesaPal(PesaPalClient {
                    http: reqwest::Client::builder()
                        .timeout(Duration::from_secs(30))
                        .build()
                        .map_err(|e| e.to_string())?,
                    base_url: base_url.to_string(),
                    consumer_key: need("consumer_key")?,
                    consumer_secret: need("consumer_secret")?,
                    ipn_id: setting(settings, "ipn_id").map(String::from),
                    token: Mutex::new(None),
                }))
            }
            "console" => Ok(CardGateway::Simulated(OrderStatus::Completed {
                amount_kes: 0, // replaced by the order's amount, see `status`
                method: "Simulated".into(),
                confirmation_code: "SIMULATED".into(),
            })),
            "fail-permanent" => Ok(CardGateway::Simulated(OrderStatus::Failed {
                description: "simulated failure".into(),
            })),
            other => Err(format!("\"{other}\" can't take payments")),
        }
    }

    /// Checks the credentials work (gets a token). Sends no payment.
    pub async fn check_credentials(&self) -> Result<(), PaymentError> {
        match self {
            CardGateway::PesaPal(client) => client.token().await.map(|_| ()),
            CardGateway::Simulated(_) => Ok(()),
        }
    }

    /// Registers our IPN URL with the provider; returns the provider's IPN id.
    pub async fn register_ipn(&self, url: &str) -> Result<String, PaymentError> {
        match self {
            CardGateway::PesaPal(client) => client.register_ipn(url).await,
            CardGateway::Simulated(_) => Ok("simulated-ipn".into()),
        }
    }

    pub async fn submit_order(
        &self,
        merchant_reference: &str,
        amount_kes: i64,
        description: &str,
        callback_url: &str,
        email: Option<&str>,
        phone: Option<&str>,
    ) -> Result<Order, PaymentError> {
        match self {
            CardGateway::PesaPal(client) => {
                client
                    .submit_order(
                        merchant_reference,
                        amount_kes,
                        description,
                        callback_url,
                        email,
                        phone,
                    )
                    .await
            }
            CardGateway::Simulated(_) => Ok(Order {
                tracking_id: format!("sim-{merchant_reference}"),
                redirect_url: format!("https://payments.example.test/pay/{merchant_reference}"),
            }),
        }
    }

    /// The order's real status. `expected_amount_kes` only fills in the
    /// simulated provider's answer.
    pub async fn status(
        &self,
        tracking_id: &str,
        expected_amount_kes: i64,
    ) -> Result<OrderStatus, PaymentError> {
        match self {
            CardGateway::PesaPal(client) => client.status(tracking_id).await,
            CardGateway::Simulated(OrderStatus::Completed {
                method,
                confirmation_code,
                ..
            }) => Ok(OrderStatus::Completed {
                amount_kes: expected_amount_kes,
                method: method.clone(),
                confirmation_code: confirmation_code.clone(),
            }),
            CardGateway::Simulated(other) => Ok(other.clone()),
        }
    }
}

impl PesaPalClient {
    async fn token(&self) -> Result<String, PaymentError> {
        let mut cached = self.token.lock().await;
        if let Some((token, expires)) = cached.as_ref() {
            if Instant::now() < *expires {
                return Ok(token.clone());
            }
        }
        let reply = self
            .http
            .post(format!("{}/api/Auth/RequestToken", self.base_url))
            .header("Accept", "application/json")
            .json(&json!({ "consumer_key": self.consumer_key, "consumer_secret": self.consumer_secret }))
            .send()
            .await
            .map_err(|e| PaymentError(format!("PesaPal unreachable: {e}")))?
            .json::<Value>()
            .await
            .map_err(|e| PaymentError(format!("PesaPal token reply unreadable: {e}")))?;
        let token = reply["token"]
            .as_str()
            .filter(|t| !t.is_empty())
            .ok_or_else(|| {
                PaymentError(format!(
                    "PesaPal refused the credentials: {}",
                    error_text(&reply)
                ))
            })?;
        // Tokens last 5 minutes: renew after 4.
        *cached = Some((token.to_string(), Instant::now() + Duration::from_secs(240)));
        Ok(token.to_string())
    }

    async fn register_ipn(&self, url: &str) -> Result<String, PaymentError> {
        let token = self.token().await?;
        let reply: Value = self
            .http
            .post(format!("{}/api/URLSetup/RegisterIPN", self.base_url))
            .bearer_auth(token)
            .header("Accept", "application/json")
            .json(&json!({ "url": url, "ipn_notification_type": "GET" }))
            .send()
            .await
            .map_err(|e| PaymentError(format!("PesaPal unreachable: {e}")))?
            .json()
            .await
            .map_err(|e| PaymentError(format!("PesaPal reply unreadable: {e}")))?;
        reply["ipn_id"].as_str().map(String::from).ok_or_else(|| {
            PaymentError(format!(
                "PesaPal didn't register the IPN: {}",
                error_text(&reply)
            ))
        })
    }

    async fn submit_order(
        &self,
        merchant_reference: &str,
        amount_kes: i64,
        description: &str,
        callback_url: &str,
        email: Option<&str>,
        phone: Option<&str>,
    ) -> Result<Order, PaymentError> {
        let ipn_id = self.ipn_id.as_deref().ok_or_else(|| {
            PaymentError("register the IPN first: POST /admin/providers/{id}/register-ipn".into())
        })?;
        let token = self.token().await?;
        let body = json!({
            "id": merchant_reference,
            "currency": "KES",
            "amount": amount_kes,
            "description": description.chars().take(100).collect::<String>(),
            "callback_url": callback_url,
            "notification_id": ipn_id,
            "billing_address": {
                "email_address": email.unwrap_or(""),
                "phone_number": phone.unwrap_or(""),
                "country_code": "KE",
            },
        });
        let reply: Value = self
            .http
            .post(format!(
                "{}/api/Transactions/SubmitOrderRequest",
                self.base_url
            ))
            .bearer_auth(token)
            .header("Accept", "application/json")
            .json(&body)
            .send()
            .await
            .map_err(|e| PaymentError(format!("PesaPal unreachable: {e}")))?
            .json()
            .await
            .map_err(|e| PaymentError(format!("PesaPal reply unreadable: {e}")))?;
        match (
            reply["order_tracking_id"].as_str(),
            reply["redirect_url"].as_str(),
        ) {
            (Some(tracking_id), Some(redirect_url)) if !tracking_id.is_empty() => Ok(Order {
                tracking_id: tracking_id.to_string(),
                redirect_url: redirect_url.to_string(),
            }),
            _ => Err(PaymentError(format!(
                "PesaPal refused the order: {}",
                error_text(&reply)
            ))),
        }
    }

    async fn status(&self, tracking_id: &str) -> Result<OrderStatus, PaymentError> {
        let token = self.token().await?;
        let reply: Value = self
            .http
            .get(format!(
                "{}/api/Transactions/GetTransactionStatus?{}",
                self.base_url,
                crate::providers::form_encode(&[("orderTrackingId", tracking_id)])
            ))
            .bearer_auth(token)
            .header("Accept", "application/json")
            .send()
            .await
            .map_err(|e| PaymentError(format!("PesaPal unreachable: {e}")))?
            .json()
            .await
            .map_err(|e| PaymentError(format!("PesaPal reply unreadable: {e}")))?;
        Ok(interpret_pesapal_status(&reply))
    }
}

/// PesaPal's status_code: 1 COMPLETED, 2 FAILED, 3 REVERSED, 0 INVALID
/// (not paid yet / abandoned). Anything unexpected is treated as not paid.
pub fn interpret_pesapal_status(reply: &Value) -> OrderStatus {
    let code = reply["status_code"].as_i64().unwrap_or(0);
    match code {
        1 => OrderStatus::Completed {
            // Amounts come as numbers like 1000.0; we only sell whole shillings.
            amount_kes: reply["amount"]
                .as_f64()
                .map(|a| a.round() as i64)
                .unwrap_or(0),
            method: reply["payment_method"].as_str().unwrap_or("").to_string(),
            confirmation_code: reply["confirmation_code"]
                .as_str()
                .unwrap_or("")
                .to_string(),
        },
        2 => OrderStatus::Failed {
            description: reply["description"]
                .as_str()
                .or(reply["payment_status_description"].as_str())
                .unwrap_or("payment failed")
                .to_string(),
        },
        3 => OrderStatus::Reversed,
        _ => OrderStatus::Pending,
    }
}

fn error_text(reply: &Value) -> String {
    reply["error"]["message"]
        .as_str()
        .or(reply["message"].as_str())
        .unwrap_or("no reason given")
        .chars()
        .take(200)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pesapal_statuses() {
        let paid = json!({ "status_code": 1, "amount": 1000.0, "payment_method": "Visa", "confirmation_code": "ABC" });
        assert_eq!(
            interpret_pesapal_status(&paid),
            OrderStatus::Completed {
                amount_kes: 1000,
                method: "Visa".into(),
                confirmation_code: "ABC".into()
            }
        );
        assert!(matches!(
            interpret_pesapal_status(&json!({ "status_code": 2, "description": "Declined" })),
            OrderStatus::Failed { .. }
        ));
        assert_eq!(
            interpret_pesapal_status(&json!({ "status_code": 3 })),
            OrderStatus::Reversed
        );
        assert_eq!(
            interpret_pesapal_status(&json!({ "status_code": 0 })),
            OrderStatus::Pending
        );
        assert_eq!(interpret_pesapal_status(&json!({})), OrderStatus::Pending);
    }

    #[test]
    fn pesapal_accounts_need_credentials() {
        let settings = json!({ "environment": "sandbox" });
        assert!(CardGateway::from_account("pesapal", &settings, &json!({})).is_err());
        let secret = json!({ "consumer_key": "k", "consumer_secret": "s" });
        assert!(CardGateway::from_account("pesapal", &settings, &secret).is_ok());
        let bad_env = json!({ "environment": "prod" });
        assert!(CardGateway::from_account("pesapal", &bad_env, &secret).is_err());
        assert!(CardGateway::from_account("ses", &settings, &secret).is_err());
    }
}
