//! M-Pesa (Safaricom Daraja) — "M-Pesa Express" / STK Push.
//!
//! HOW A TOP-UP WORKS
//!   1. A company user asks to buy credits. We ask Safaricom to send an
//!      "enter your M-Pesa PIN" prompt to their phone (STK Push).
//!   2. They enter their PIN. Safaricom POSTs the result to our CALLBACK URL.
//!   3. We CHECK the result with Safaricom ourselves (STK Query) before adding
//!      any credits, then add them exactly once.
//!
//! WHY STEP 3? Daraja callbacks are NOT signed. Anyone who learned the callback
//! URL could POST a fake "payment succeeded". So:
//!   * the callback URL contains a long secret (MPESA_CALLBACK_SECRET),
//!   * we only act on payments we can tie to one WE started,
//!   * and we confirm every result directly with Safaricom before acting.
//!
//! UNCERTAINTY IS NOT FAILURE. In payments, "we don't know" must never be
//! treated as "it failed": the customer may have paid. So:
//!   * only result codes known to be final count as failures,
//!   * a PIN prompt that timed out is kept open, not failed,
//!   * anything still unknown after 24 hours goes to staff ("needs_review").

use std::time::{Duration, Instant};

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use serde_json::{json, Value};
use tokio::sync::Mutex;

use crate::config::Config;

/// Result codes that mean the payment definitely did NOT happen.
/// Any other non-zero code is treated as "not known yet", never as failed.
///   1    insufficient M-Pesa balance        1032 cancelled by the customer
///   1001 another transaction in progress    1037 phone unreachable / no response
///   1019 transaction expired                2001 wrong PIN
///   1025, 9999 Safaricom couldn't send the prompt
pub const FINAL_FAILURE_CODES: &[&str] =
    &["1", "1001", "1019", "1025", "1032", "1037", "2001", "9999"];

/// What can go wrong talking to Safaricom.
#[derive(Debug)]
pub struct MpesaError {
    pub message: String,
    /// `true` = we can't tell whether Safaricom acted on the request (timeout,
    /// connection cut, server error, unreadable reply). For a PIN prompt this
    /// matters: the customer may have received it and paid.
    pub uncertain: bool,
}

impl MpesaError {
    fn rejected(message: impl Into<String>) -> Self {
        MpesaError {
            message: message.into(),
            uncertain: false,
        }
    }
    fn uncertain(message: impl Into<String>) -> Self {
        MpesaError {
            message: message.into(),
            uncertain: true,
        }
    }
}

impl std::fmt::Display for MpesaError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "M-Pesa: {}", self.message)
    }
}

/// Safaricom accepted the request and sent the PIN prompt.
#[derive(Debug, Clone)]
pub struct StkAccepted {
    pub merchant_request_id: String,
    pub checkout_request_id: String,
}

/// The real status of a payment, as Safaricom reports it.
#[derive(Debug, Clone, PartialEq)]
pub enum StkStatus {
    /// Not finished, or not known yet. Check again later.
    Pending,
    Succeeded,
    /// Definitely did not happen (one of FINAL_FAILURE_CODES).
    Failed {
        code: String,
        description: String,
    },
}

pub enum MpesaGateway {
    /// No M-Pesa configured: top-up requests are refused.
    Disabled,
    /// For local development and tests: no network. Every status check
    /// returns `verify_result`. With `push_uncertain`, every PIN prompt
    /// "times out", to test the lost-prompt recovery.
    Simulated {
        verify_result: StkStatus,
        push_uncertain: bool,
    },
    // Boxed: the real client is much bigger than the other variants, and
    // boxing keeps every MpesaGateway value small.
    Daraja(Box<DarajaClient>),
}

impl MpesaGateway {
    pub fn from_config(config: &Config) -> Self {
        match config.mpesa_mode.as_str() {
            "simulated" => MpesaGateway::simulated(StkStatus::Succeeded),
            "sandbox" | "production" => {
                MpesaGateway::Daraja(Box::new(DarajaClient::from_config(config)))
            }
            _ => MpesaGateway::Disabled,
        }
    }

    /// A simulator whose status checks answer `verify_result`.
    pub fn simulated(verify_result: StkStatus) -> Self {
        MpesaGateway::Simulated {
            verify_result,
            push_uncertain: false,
        }
    }

    /// A simulator whose PIN prompts all end in a timeout (outcome unknown).
    pub fn simulated_with_lost_pushes(verify_result: StkStatus) -> Self {
        MpesaGateway::Simulated {
            verify_result,
            push_uncertain: true,
        }
    }

    pub fn is_enabled(&self) -> bool {
        !matches!(self, MpesaGateway::Disabled)
    }

    pub async fn stk_push(
        &self,
        phone: &str,
        amount_kes: i64,
        description: &str,
    ) -> Result<StkAccepted, MpesaError> {
        match self {
            MpesaGateway::Disabled => Err(MpesaError::rejected("M-Pesa payments are not enabled")),
            MpesaGateway::Simulated {
                push_uncertain: true,
                ..
            } => Err(MpesaError::uncertain(
                "simulated timeout waiting for Safaricom",
            )),
            MpesaGateway::Simulated { .. } => {
                tracing::info!(
                    "[SIMULATED M-PESA] STK push KES {amount_kes} to {}",
                    crate::security::mask_recipient(phone)
                );
                let id = uuid::Uuid::new_v4().simple().to_string();
                Ok(StkAccepted {
                    merchant_request_id: format!("SIM-M-{id}"),
                    checkout_request_id: format!("ws_CO_SIM_{id}"),
                })
            }
            MpesaGateway::Daraja(client) => client.stk_push(phone, amount_kes, description).await,
        }
    }

    pub async fn stk_query(&self, checkout_request_id: &str) -> Result<StkStatus, MpesaError> {
        match self {
            MpesaGateway::Disabled => Err(MpesaError::rejected("M-Pesa payments are not enabled")),
            MpesaGateway::Simulated { verify_result, .. } => Ok(verify_result.clone()),
            MpesaGateway::Daraja(client) => client.stk_query(checkout_request_id).await,
        }
    }

    /// Tells Safaricom where to send Paybill (C2B) payments: the validation
    /// URL (may we accept this account number?) and the confirmation URL
    /// (a payment happened). Done once per shortcode, by an owner.
    pub async fn register_c2b_urls(
        &self,
        validation_url: &str,
        confirmation_url: &str,
    ) -> Result<String, MpesaError> {
        match self {
            MpesaGateway::Disabled => Err(MpesaError::rejected("M-Pesa payments are not enabled")),
            MpesaGateway::Simulated { .. } => Ok("simulated: URLs registered".into()),
            MpesaGateway::Daraja(client) => {
                client
                    .register_c2b_urls(validation_url, confirmation_url)
                    .await
            }
        }
    }

    /// The Paybill number customers pay to (empty when M-Pesa is off).
    pub fn shortcode(&self) -> &str {
        match self {
            MpesaGateway::Daraja(client) => &client.shortcode,
            MpesaGateway::Simulated { .. } => "000000",
            MpesaGateway::Disabled => "",
        }
    }
}

// ---------------------------------------------------------------------------
// The real Daraja client
// ---------------------------------------------------------------------------

pub struct DarajaClient {
    http: reqwest::Client,
    base_url: String,
    consumer_key: String,
    consumer_secret: String,
    shortcode: String,
    passkey: String,
    transaction_type: String,
    callback_url: String,
    account_reference: String,
    /// Access tokens last about an hour; we reuse one until shortly before it expires.
    token: Mutex<Option<(String, Instant)>>,
}

impl DarajaClient {
    pub fn from_config(config: &Config) -> Self {
        let base_url = if config.mpesa_mode == "production" {
            "https://api.safaricom.co.ke"
        } else {
            "https://sandbox.safaricom.co.ke"
        };
        DarajaClient {
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(30))
                .build()
                .expect("failed to build HTTP client"),
            base_url: base_url.to_string(),
            consumer_key: config.mpesa_consumer_key.clone(),
            consumer_secret: config.mpesa_consumer_secret.clone(),
            shortcode: config.mpesa_shortcode.clone(),
            passkey: config.mpesa_passkey.clone(),
            transaction_type: config.mpesa_transaction_type.clone(),
            callback_url: format!(
                "{}/webhooks/mpesa/{}",
                config.public_base_url.trim_end_matches('/'),
                config.mpesa_callback_secret
            ),
            account_reference: config.mpesa_account_reference.clone(),
            token: Mutex::new(None),
        }
    }

    /// Getting a token sends no PIN prompt, so failures here are never uncertain.
    async fn access_token(&self) -> Result<String, MpesaError> {
        let mut cached = self.token.lock().await;
        if let Some((token, expires)) = cached.as_ref() {
            if Instant::now() < *expires {
                return Ok(token.clone());
            }
        }
        let response = self
            .http
            .get(format!(
                "{}/oauth/v1/generate?grant_type=client_credentials",
                self.base_url
            ))
            .basic_auth(&self.consumer_key, Some(&self.consumer_secret))
            .send()
            .await
            .map_err(|e| MpesaError::rejected(format!("token request failed: {e}")))?;
        let status = response.status();
        let body: Value = response
            .json()
            .await
            .map_err(|e| MpesaError::rejected(format!("token response unreadable: {e}")))?;
        if !status.is_success() {
            return Err(MpesaError::rejected(format!(
                "token request refused ({status})"
            )));
        }
        let token = body["access_token"]
            .as_str()
            .ok_or_else(|| MpesaError::rejected("no access_token in response"))?;
        // `expires_in` arrives as a string ("3599"). Renew a minute early.
        let lifetime = value_as_i64(&body["expires_in"]).unwrap_or(3599).max(120) as u64;
        *cached = Some((
            token.to_string(),
            Instant::now() + Duration::from_secs(lifetime - 60),
        ));
        Ok(token.to_string())
    }

    async fn stk_push(
        &self,
        phone: &str,
        amount_kes: i64,
        description: &str,
    ) -> Result<StkAccepted, MpesaError> {
        let token = self.access_token().await?;
        let timestamp = nairobi_timestamp();
        let body = json!({
            "BusinessShortCode": self.shortcode,
            "Password": stk_password(&self.shortcode, &self.passkey, &timestamp),
            "Timestamp": timestamp,
            "TransactionType": self.transaction_type,
            "Amount": amount_kes,
            "PartyA": phone,
            "PartyB": self.shortcode,
            "PhoneNumber": phone,
            "CallBackURL": self.callback_url,
            "AccountReference": self.account_reference,
            "TransactionDesc": description.chars().take(13).collect::<String>(),
        });
        // From here on, Safaricom may have acted even if we get no clear answer.
        let response = self
            .http
            .post(format!("{}/mpesa/stkpush/v1/processrequest", self.base_url))
            .bearer_auth(token)
            .json(&body)
            .send()
            .await
            .map_err(|e| MpesaError::uncertain(format!("STK push: no reply ({e})")))?;
        let status = response.status();
        let reply: Value = response.json().await.map_err(|e| {
            MpesaError::uncertain(format!("STK push reply unreadable ({status}): {e}"))
        })?;

        if value_as_string(&reply["ResponseCode"]).as_deref() == Some("0") {
            let checkout_request_id =
                value_as_string(&reply["CheckoutRequestID"]).ok_or_else(|| {
                    MpesaError::uncertain("accepted, but no CheckoutRequestID in reply")
                })?;
            Ok(StkAccepted {
                merchant_request_id: value_as_string(&reply["MerchantRequestID"])
                    .unwrap_or_default(),
                checkout_request_id,
            })
        } else {
            let message = value_as_string(&reply["errorMessage"])
                .or_else(|| value_as_string(&reply["ResponseDescription"]))
                .unwrap_or_else(|| "request refused".into());
            // A server error on their side might still have sent the prompt.
            if status.is_server_error() {
                Err(MpesaError::uncertain(format!(
                    "STK push: {message} ({status})"
                )))
            } else {
                Err(MpesaError::rejected(message))
            }
        }
    }

    async fn register_c2b_urls(
        &self,
        validation_url: &str,
        confirmation_url: &str,
    ) -> Result<String, MpesaError> {
        let token = self.access_token().await?;
        let body = json!({
            "ShortCode": self.shortcode,
            // "Completed": if our validation URL can't be reached, Safaricom
            // completes the payment anyway (the customer isn't left stuck),
            // and the confirmation still reaches us.
            "ResponseType": "Completed",
            "ConfirmationURL": confirmation_url,
            "ValidationURL": validation_url,
        });
        let response = self
            .http
            .post(format!("{}/mpesa/c2b/v1/registerurl", self.base_url))
            .bearer_auth(token)
            .json(&body)
            .send()
            .await
            .map_err(|e| MpesaError::rejected(format!("register URLs: no reply ({e})")))?;
        let reply: Value = response
            .json()
            .await
            .map_err(|e| MpesaError::rejected(format!("register URLs: unreadable reply ({e})")))?;
        match value_as_string(&reply["ResponseCode"]).as_deref() {
            Some("0") | Some("00000000") => Ok(value_as_string(&reply["ResponseDescription"])
                .unwrap_or_else(|| "registered".into())),
            _ => Err(MpesaError::rejected(
                value_as_string(&reply["errorMessage"])
                    .or_else(|| value_as_string(&reply["ResponseDescription"]))
                    .unwrap_or_else(|| "Safaricom refused the URLs".into()),
            )),
        }
    }

    async fn stk_query(&self, checkout_request_id: &str) -> Result<StkStatus, MpesaError> {
        let token = self.access_token().await?;
        let timestamp = nairobi_timestamp();
        let body = json!({
            "BusinessShortCode": self.shortcode,
            "Password": stk_password(&self.shortcode, &self.passkey, &timestamp),
            "Timestamp": timestamp,
            "CheckoutRequestID": checkout_request_id,
        });
        let response = self
            .http
            .post(format!("{}/mpesa/stkpushquery/v1/query", self.base_url))
            .bearer_auth(token)
            .json(&body)
            .send()
            .await
            .map_err(|e| MpesaError::uncertain(format!("STK query failed: {e}")))?;
        let reply: Value = response
            .json()
            .await
            .map_err(|e| MpesaError::uncertain(format!("STK query reply unreadable: {e}")))?;
        Ok(interpret_query_reply(&reply))
    }
}

/// Turns an STK Query reply into a status. Only codes known to be final are
/// failures; anything else (still processing, unknown codes, errors such as
/// "the transaction is being processed") is Pending and gets checked again.
pub fn interpret_query_reply(reply: &Value) -> StkStatus {
    match value_as_string(&reply["ResultCode"]) {
        Some(code) if code == "0" => StkStatus::Succeeded,
        Some(code) if FINAL_FAILURE_CODES.contains(&code.as_str()) => StkStatus::Failed {
            description: value_as_string(&reply["ResultDesc"]).unwrap_or_default(),
            code,
        },
        Some(code) => {
            tracing::warn!(
                "M-Pesa query returned unrecognised ResultCode {code}; will check again"
            );
            StkStatus::Pending
        }
        None => StkStatus::Pending,
    }
}

// ---------------------------------------------------------------------------
// The callback Safaricom sends us
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct StkCallback {
    pub checkout_request_id: String,
    pub result_code: String,
    pub result_desc: String,
    pub amount: Option<i64>,
    pub receipt_number: Option<String>,
    /// Paying number, as 2547XXXXXXXX.
    pub phone: Option<String>,
}

/// Reads `{"Body":{"stkCallback":{...}}}`. Returns None if it isn't one.
pub fn parse_callback(body: &Value) -> Option<StkCallback> {
    let cb = &body["Body"]["stkCallback"];
    let checkout_request_id = value_as_string(&cb["CheckoutRequestID"])?;
    let result_code = value_as_string(&cb["ResultCode"])?;
    let items = cb["CallbackMetadata"]["Item"].as_array();
    let item = |name: &str| {
        items
            .and_then(|list| list.iter().find(|i| i["Name"] == name))
            .map(|i| &i["Value"])
    };

    Some(StkCallback {
        checkout_request_id,
        result_code,
        result_desc: value_as_string(&cb["ResultDesc"]).unwrap_or_default(),
        // Amount may arrive as 1 or 1.0; M-Pesa amounts are whole shillings.
        amount: item("Amount")
            .and_then(|v| v.as_f64())
            .map(|a| a.round() as i64),
        receipt_number: item("MpesaReceiptNumber").and_then(value_as_string),
        phone: item("PhoneNumber")
            .and_then(value_as_string)
            .and_then(|p| normalize_kenyan_phone(&p)),
    })
}

// ---------------------------------------------------------------------------
// Paybill (C2B) payments
// ---------------------------------------------------------------------------

/// A Paybill payment as Safaricom reports it (validation and confirmation
/// requests share this shape).
#[derive(Debug, Clone, PartialEq)]
pub struct C2bPayment {
    pub trans_id: String,
    pub trans_time: Option<String>,
    pub amount_kes: i64,
    /// What the customer typed as the account number.
    pub bill_ref: String,
    pub short_code: Option<String>,
    pub msisdn: Option<String>,
    pub payer_name: Option<String>,
}

/// Reads a C2B request body. None if a required field is missing.
pub fn parse_c2b(body: &Value) -> Option<C2bPayment> {
    let amount = match &body["TransAmount"] {
        Value::String(s) => s.trim().parse::<f64>().ok()?,
        Value::Number(n) => n.as_f64()?,
        _ => return None,
    };
    let name = [&body["FirstName"], &body["MiddleName"], &body["LastName"]]
        .into_iter()
        .filter_map(value_as_string)
        .map(|part| part.trim().to_string())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    Some(C2bPayment {
        trans_id: value_as_string(&body["TransID"]).filter(|t| !t.trim().is_empty())?,
        trans_time: value_as_string(&body["TransTime"]),
        amount_kes: amount.round() as i64,
        bill_ref: value_as_string(&body["BillRefNumber"]).unwrap_or_default(),
        short_code: value_as_string(&body["BusinessShortCode"]),
        msisdn: value_as_string(&body["MSISDN"]),
        payer_name: (!name.is_empty()).then_some(name),
    })
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Daraja wants the time in Kenya (UTC+3) as YYYYMMDDHHmmss.
fn nairobi_timestamp() -> String {
    // Kenya has no daylight saving, so UTC+3 all year round.
    let nairobi = time::UtcOffset::from_hms(3, 0, 0).expect("valid offset");
    format_daraja_timestamp(time::OffsetDateTime::now_utc().to_offset(nairobi))
}

/// YYYYMMDDHHmmss, e.g. 20261129211900. Split out so it can be tested.
fn format_daraja_timestamp(t: time::OffsetDateTime) -> String {
    format!(
        "{:04}{:02}{:02}{:02}{:02}{:02}",
        t.year(),
        u8::from(t.month()),
        t.day(),
        t.hour(),
        t.minute(),
        t.second()
    )
}

/// Password = base64(shortcode + passkey + timestamp), as Daraja specifies.
pub fn stk_password(shortcode: &str, passkey: &str, timestamp: &str) -> String {
    BASE64.encode(format!("{shortcode}{passkey}{timestamp}"))
}

/// Accepts 07XXXXXXXX, 01XXXXXXXX, +2547..., 2547... and returns 2547XXXXXXXX
/// (the format M-Pesa needs). Only Kenyan mobile numbers are valid.
pub fn normalize_kenyan_phone(raw: &str) -> Option<String> {
    let digits: String = raw
        .chars()
        .filter(|c| !matches!(c, ' ' | '-' | '(' | ')'))
        .collect();
    let digits = digits.strip_prefix('+').unwrap_or(&digits);
    let local = if let Some(rest) = digits.strip_prefix("254") {
        rest.to_string()
    } else {
        // `?` returns None (not a Kenyan number) if there's no leading 0 either.
        digits.strip_prefix('0')?.to_string()
    };
    let valid = local.len() == 9
        && (local.starts_with('7') || local.starts_with('1'))
        && local.chars().all(|c| c.is_ascii_digit());
    valid.then(|| format!("254{local}"))
}

/// Daraja sends some numbers as strings and others as numbers; accept both.
fn value_as_string(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn value_as_i64(value: &Value) -> Option<i64> {
    match value {
        Value::String(s) => s.parse().ok(),
        Value::Number(n) => n.as_i64(),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn c2b_payments_are_read_from_strings_or_numbers() {
        let body = serde_json::json!({
            "TransactionType": "Pay Bill", "TransID": "RKTQDM7W6S", "TransTime": "20261130103000",
            "TransAmount": "1000.00", "BusinessShortCode": "600638", "BillRefNumber": " st10001 ",
            "MSISDN": "2547 ***** 126", "FirstName": "Jane", "MiddleName": "", "LastName": "Doe"
        });
        let payment = parse_c2b(&body).unwrap();
        assert_eq!(payment.trans_id, "RKTQDM7W6S");
        assert_eq!(payment.amount_kes, 1000);
        assert_eq!(payment.bill_ref, " st10001 ");
        assert_eq!(payment.payer_name.as_deref(), Some("Jane Doe"));
        assert!(
            parse_c2b(&serde_json::json!({ "TransAmount": 5 })).is_none(),
            "no TransID"
        );
        let numeric =
            serde_json::json!({ "TransID": "X1", "TransAmount": 50, "BillRefNumber": "A" });
        assert_eq!(parse_c2b(&numeric).unwrap().amount_kes, 50);
    }

    use super::*;

    #[test]
    fn phones() {
        assert_eq!(
            normalize_kenyan_phone("0712345678").as_deref(),
            Some("254712345678")
        );
        assert_eq!(
            normalize_kenyan_phone("+254 712 345 678").as_deref(),
            Some("254712345678")
        );
        assert_eq!(
            normalize_kenyan_phone("254110000000").as_deref(),
            Some("254110000000")
        );
        assert_eq!(
            normalize_kenyan_phone("0112345678").as_deref(),
            Some("254112345678")
        );
        assert_eq!(normalize_kenyan_phone("+447700900123"), None);
        assert_eq!(normalize_kenyan_phone("071234567"), None);
        assert_eq!(normalize_kenyan_phone("0812345678"), None);
    }

    #[test]
    fn password() {
        assert_eq!(
            stk_password("174379", "key", "20260101120000"),
            BASE64.encode("174379key20260101120000")
        );
        assert_eq!(nairobi_timestamp().len(), 14);
        // 2026-11-29 18:19:00 UTC is 21:19:00 in Nairobi.
        let utc = time::OffsetDateTime::from_unix_timestamp(1_795_976_340).unwrap();
        let nairobi = utc.to_offset(time::UtcOffset::from_hms(3, 0, 0).unwrap());
        assert_eq!(format_daraja_timestamp(nairobi), "20261129211900");
    }

    #[test]
    fn callback_success_and_failure() {
        let ok = json!({
            "Body": {
                "stkCallback": {
                    "MerchantRequestID": "29115-34620561-1",
                    "CheckoutRequestID": "ws_CO_191220191020363925",
                    "ResultCode": 0,
                    "ResultDesc": "The service request is processed successfully.",
                    "CallbackMetadata": {
                        "Item": [
                            {
                                "Name": "Amount",
                                "Value": 1.00
                            },
                            {
                                "Name": "MpesaReceiptNumber",
                                "Value": "NLJ7RT61SV"
                            },
                            {
                                "Name": "TransactionDate",
                                "Value": 20191219102115i64
                            },
                            {
                                "Name": "PhoneNumber",
                                "Value": 254708374149u64
                            }
                        ]
                    }
                }
            }
        });

        let parsed = parse_callback(&ok).unwrap();

        assert_eq!(parsed.result_code, "0");
        assert_eq!(parsed.amount, Some(1));
        assert_eq!(parsed.receipt_number.as_deref(), Some("NLJ7RT61SV"));
        assert_eq!(parsed.phone.as_deref(), Some("254708374149"));

        let cancelled = json!({
            "Body": {
                "stkCallback": {
                    "MerchantRequestID": "1",
                    "CheckoutRequestID": "ws_CO_X",
                    "ResultCode": 1032,
                    "ResultDesc": "Request cancelled by user"
                }
            }
        });

        let parsed = parse_callback(&cancelled).unwrap();

        assert_eq!(parsed.result_code, "1032");
        assert_eq!(parsed.amount, None);

        assert!(parse_callback(&json!({"hello": "world"})).is_none());
    }

    #[test]
    fn only_known_codes_are_final() {
        assert_eq!(
            interpret_query_reply(&json!({"ResponseCode":"0","ResultCode":"0"})),
            StkStatus::Succeeded
        );
        assert_eq!(
            interpret_query_reply(
                &json!({"ResultCode":"1032","ResultDesc":"Request cancelled by user"})
            ),
            StkStatus::Failed {
                code: "1032".into(),
                description: "Request cancelled by user".into()
            }
        );
        // Still processing, unknown codes and "being processed" errors are NOT failures.
        assert_eq!(
            interpret_query_reply(&json!({"ResultCode":"4999"})),
            StkStatus::Pending
        );
        assert_eq!(
            interpret_query_reply(&json!({"ResultCode":"12345"})),
            StkStatus::Pending
        );
        assert_eq!(
            interpret_query_reply(
                &json!({"errorCode":"500.001.1001","errorMessage":"The transaction is being processed"})
            ),
            StkStatus::Pending
        );
    }
}
