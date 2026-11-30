//! Settings for the app, read from environment variables.
//!
//! Why environment variables? So the SAME compiled program can run on your
//! laptop, on a test server and in production — only the settings change.
//! Secrets (passwords, API keys) never get written into the code.

#[derive(Debug, Clone)]
pub struct Config {
    pub database_url: String,
    /// Public API (clients). Put this behind HTTPS.
    pub bind_address: String,
    /// Admin API. Defaults to 127.0.0.1 so it is NOT reachable from the internet.
    pub admin_bind_address: String,
    /// SMPP server address, e.g. 0.0.0.0:2775. Empty = SMPP off.
    pub smpp_bind_address: String,
    /// SMTP submission server, e.g. 0.0.0.0:587. Empty = off.
    pub smtp_bind_address: String,
    /// Our name in the SMTP greeting (the host customers type in).
    pub smtp_hostname: String,
    /// PEM certificate chain and private key for STARTTLS (required for SMTP).
    pub smtp_tls_cert_path: String,
    pub smtp_tls_key_path: String,
    pub smtp_max_message_bytes: usize,
    pub db_max_connections: u32,

    /// First-run only: if there are NO staff accounts yet, an owner is
    /// created with these details. Remove them from the environment afterwards.
    pub bootstrap_owner_email: Option<String>,
    pub bootstrap_owner_password: Option<String>,

    // ---- Security ----
    /// Requests per second each client may make (average)...
    pub rate_limit_per_second: f64,
    /// ...and how many they may make in a short burst.
    pub rate_limit_burst: f64,
    /// Wrong API keys allowed per IP address per minute before blocking.
    pub failed_auth_per_minute: f64,
    /// How long a checked API key is remembered (0 = never cache).
    pub auth_cache_seconds: u64,
    /// Only set true if the app is reachable ONLY through your load balancer.
    pub trust_proxy_headers: bool,
    /// Staff must set up two-factor login before they can do anything.
    pub require_staff_2fa: bool,
    /// Name shown in authenticator apps next to the 6-digit code.
    pub totp_issuer: String,
    /// 64 hex characters. Encrypts 2FA secrets in the database. Keep it in a
    /// secrets manager, never in the database or the code. Losing it means
    /// everyone sets up 2FA again; leaking it weakens 2FA to password-only.
    pub secrets_encryption_key: String,
    /// Old keys still accepted for DECRYPTING during a key rotation
    /// (comma-separated). Values are re-encrypted with the current key as used.
    pub secrets_previous_keys: Vec<String>,
    /// "development" or "production". Production refuses unsafe settings.
    pub app_env: String,

    // ---- Selling credits (M-Pesa) ----
    /// "disabled", "simulated" (local testing), "sandbox" or "production".
    pub mpesa_mode: String,
    pub mpesa_consumer_key: String,
    pub mpesa_consumer_secret: String,
    pub mpesa_shortcode: String,
    pub mpesa_passkey: String,
    /// "CustomerPayBillOnline" (Paybill) or "CustomerBuyGoodsOnline" (Till).
    pub mpesa_transaction_type: String,
    /// Public HTTPS base URL of this app, e.g. https://api.stemic.co.ke
    pub public_base_url: String,
    /// Secret part of the callback URL. Daraja callbacks are NOT signed, so this
    /// (plus re-checking every payment with Safaricom) is what stops fakes.
    pub mpesa_callback_secret: String,
    /// If set, M-Pesa callbacks (STK and Paybill) are only accepted from these
    /// IP addresses (Safaricom publishes its list). Empty = any address; the
    /// secret in the URL still protects them.
    pub mpesa_callback_allowed_ips: Vec<String>,
    /// Companies may sign up by themselves (POST /v1/signup).
    pub self_signup: bool,
    /// Free credits a self-signed-up company gets once it verifies its email.
    pub signup_free_sms_credits: i64,
    pub signup_free_email_credits: i64,
    pub mpesa_account_reference: String,
    /// Price of one credit in Kenyan cents (80 = KES 0.80).
    pub sms_price_cents: i64,
    pub email_price_cents: i64,
    /// Price of one WhatsApp credit, in cents.
    pub whatsapp_price_cents: i64,
    /// Credits per WhatsApp message, by template category (Meta charges
    /// marketing far more than utility or authentication).
    pub whatsapp_marketing_credits: i64,
    pub whatsapp_utility_credits: i64,
    pub whatsapp_authentication_credits: i64,
    /// SMS credits charged per USSD session (Mobile Sasa-style per-session billing).
    pub ussd_session_credits: i64,
    pub min_topup_kes: i64,
    pub max_topup_kes: i64,
    /// Settling a payment under review needs a second staff member's approval.
    pub require_two_person_approval: bool,
    /// Raw M-Pesa callbacks (with phone numbers) are blanked after this many days.
    pub callback_log_retention_days: i64,

    // ---- Queue behaviour ----
    /// Messages per second each company's queue is paced at (fairness).
    /// A company can be given its own rate by staff.
    pub client_send_rate: i64,
    /// What to do with a message whose worker stopped mid-send:
    /// "resend" (at-least-once: may duplicate) or "mark_unknown" (never duplicates).
    pub lease_expiry_policy: String,
    /// Secret in the delivery-report URLs (/webhooks/africastalking/<secret>,
    /// /webhooks/ses/<secret>). Empty = delivery reports switched off.
    pub delivery_webhook_secret: String,
    /// Only SNS messages from this topic are accepted (recommended).
    pub ses_sns_topic_arn: Option<String>,
    /// Let customer webhooks call private/loopback addresses. LOCAL TESTING ONLY.
    pub webhook_allow_private_urls: bool,

    // ---- Throughput ----
    pub workers_per_channel: usize,
    pub claim_batch_size: i64,
    pub sms_concurrency: usize,
    pub email_concurrency: usize,
    pub whatsapp_concurrency: usize,
    /// Most sends per second to each provider from THIS server (0 = no limit).
    pub sms_rate_per_second: f64,
    pub email_rate_per_second: f64,
    pub whatsapp_rate_per_second: f64,

    // ---- Providers ----
    /// "console", "http", "africastalking", "fail-temporary", "fail-permanent"
    pub sms_provider: String,
    pub africastalking_username: String,
    pub africastalking_api_key: String,
    pub africastalking_url: String,
    pub sms_api_url: String,
    pub sms_api_key: String,
    pub sms_default_sender: String,

    /// "console", "http", "ses", "fail-temporary", "fail-permanent"
    pub email_provider: String,
    /// Optional SES configuration set (for delivery/bounce events).
    pub ses_configuration_set: Option<String>,
    pub email_api_url: String,
    pub email_api_key: String,
    pub email_from: String,
}

impl Config {
    pub fn from_env() -> Result<Self, String> {
        let config = Config {
            database_url: required("DATABASE_URL")?,
            bind_address: optional("BIND_ADDRESS", "0.0.0.0:8080"),
            admin_bind_address: optional("ADMIN_BIND_ADDRESS", "127.0.0.1:8081"),
            smpp_bind_address: optional("SMPP_BIND_ADDRESS", ""),
            smtp_bind_address: optional("SMTP_BIND_ADDRESS", ""),
            smtp_hostname: optional("SMTP_HOSTNAME", "localhost"),
            smtp_tls_cert_path: optional("SMTP_TLS_CERT_PATH", ""),
            smtp_tls_key_path: optional("SMTP_TLS_KEY_PATH", ""),
            // Under the HTTP API's 2 MB body limit, like POST /v1/email.
            smtp_max_message_bytes: number::<usize>("SMTP_MAX_MESSAGE_BYTES", 1_000_000)?,
            bootstrap_owner_email: std::env::var("BOOTSTRAP_OWNER_EMAIL").ok(),
            bootstrap_owner_password: std::env::var("BOOTSTRAP_OWNER_PASSWORD").ok(),
            db_max_connections: number("DB_MAX_CONNECTIONS", 30)?,

            rate_limit_per_second: number("RATE_LIMIT_PER_SECOND", 50)? as f64,
            rate_limit_burst: number("RATE_LIMIT_BURST", 100)? as f64,
            failed_auth_per_minute: number("FAILED_AUTH_PER_MINUTE", 20)? as f64,
            auth_cache_seconds: number_or_zero("AUTH_CACHE_SECONDS", 10)?,
            trust_proxy_headers: optional("TRUST_PROXY_HEADERS", "false") == "true",
            // Secure by default: switch OFF only for local development.
            require_staff_2fa: optional("REQUIRE_STAFF_2FA", "true") != "false",
            totp_issuer: optional("TOTP_ISSUER", "Stemic"),
            secrets_encryption_key: required("SECRETS_ENCRYPTION_KEY")?,
            secrets_previous_keys: optional("SECRETS_ENCRYPTION_KEY_PREVIOUS", "")
                .split(',')
                .map(|k| k.trim().to_string())
                .filter(|k| !k.is_empty())
                .collect(),
            app_env: optional("APP_ENV", "development"),

            mpesa_mode: optional("MPESA_MODE", "disabled"),
            mpesa_consumer_key: optional("MPESA_CONSUMER_KEY", ""),
            mpesa_consumer_secret: optional("MPESA_CONSUMER_SECRET", ""),
            mpesa_shortcode: optional("MPESA_SHORTCODE", ""),
            mpesa_passkey: optional("MPESA_PASSKEY", ""),
            mpesa_transaction_type: optional("MPESA_TRANSACTION_TYPE", "CustomerPayBillOnline"),
            public_base_url: optional("PUBLIC_BASE_URL", ""),
            mpesa_callback_secret: optional("MPESA_CALLBACK_SECRET", ""),
            self_signup: optional("SELF_SIGNUP", "true") != "false",
            signup_free_sms_credits: number_or_zero("SIGNUP_FREE_SMS_CREDITS", 0)? as i64,
            signup_free_email_credits: number_or_zero("SIGNUP_FREE_EMAIL_CREDITS", 0)? as i64,
            mpesa_callback_allowed_ips: optional("MPESA_CALLBACK_ALLOWED_IPS", "")
                .split(',')
                .map(|ip| ip.trim().to_string())
                .filter(|ip| !ip.is_empty())
                .collect(),
            mpesa_account_reference: optional("MPESA_ACCOUNT_REFERENCE", "TOPUP"),
            sms_price_cents: number("SMS_PRICE_CENTS", 80)?,
            email_price_cents: number("EMAIL_PRICE_CENTS", 5)?,
            // With 80 cents a credit: marketing KES 4.00, utility and
            // authentication KES 0.80 (Mobile Sasa's published prices).
            whatsapp_price_cents: number("WHATSAPP_PRICE_CENTS", 80)?,
            whatsapp_marketing_credits: number("WHATSAPP_MARKETING_CREDITS", 5)?,
            whatsapp_utility_credits: number("WHATSAPP_UTILITY_CREDITS", 1)?,
            whatsapp_authentication_credits: number("WHATSAPP_AUTHENTICATION_CREDITS", 1)?,
            ussd_session_credits: number_or_zero("USSD_SESSION_CREDITS", 1)? as i64,
            min_topup_kes: number("MIN_TOPUP_KES", 10)?,
            max_topup_kes: number("MAX_TOPUP_KES", 150_000)?,
            require_two_person_approval: optional("REQUIRE_TWO_PERSON_APPROVAL", "true") != "false",
            callback_log_retention_days: number("CALLBACK_LOG_RETENTION_DAYS", 90)?,
            client_send_rate: number("CLIENT_SEND_RATE", 1000)?,
            lease_expiry_policy: optional("LEASE_EXPIRY_POLICY", "resend"),
            delivery_webhook_secret: optional("DELIVERY_WEBHOOK_SECRET", ""),
            ses_sns_topic_arn: std::env::var("SES_SNS_TOPIC_ARN")
                .ok()
                .filter(|v| !v.is_empty()),
            webhook_allow_private_urls: optional("WEBHOOK_ALLOW_PRIVATE_URLS", "false") == "true",

            workers_per_channel: number("WORKERS_PER_CHANNEL", 2)?,
            claim_batch_size: number("CLAIM_BATCH_SIZE", 500)?,
            sms_concurrency: number("SMS_CONCURRENCY", 100)?,
            email_concurrency: number("EMAIL_CONCURRENCY", 100)?,
            whatsapp_concurrency: number("WHATSAPP_CONCURRENCY", 50)?,
            sms_rate_per_second: number_or_zero("SMS_RATE_PER_SECOND", 0)? as f64,
            email_rate_per_second: number_or_zero("EMAIL_RATE_PER_SECOND", 0)? as f64,
            whatsapp_rate_per_second: number_or_zero("WHATSAPP_RATE_PER_SECOND", 0)? as f64,

            sms_provider: optional("SMS_PROVIDER", "console"),
            africastalking_username: optional("AFRICASTALKING_USERNAME", ""),
            africastalking_api_key: optional("AFRICASTALKING_API_KEY", ""),
            africastalking_url: optional(
                "AFRICASTALKING_URL",
                "https://api.africastalking.com/version1/messaging",
            ),
            sms_api_url: optional("SMS_API_URL", ""),
            sms_api_key: optional("SMS_API_KEY", ""),
            sms_default_sender: optional("SMS_DEFAULT_SENDER", "INFO"),

            email_provider: optional("EMAIL_PROVIDER", "console"),
            ses_configuration_set: std::env::var("SES_CONFIGURATION_SET")
                .ok()
                .filter(|s| !s.is_empty()),
            email_api_url: optional("EMAIL_API_URL", ""),
            email_api_key: optional("EMAIL_API_KEY", ""),
            email_from: optional("EMAIL_FROM", "no-reply@example.com"),
        };
        config.validate()?;
        Ok(config)
    }

    /// Catch dangerous mistakes at startup instead of in production later.
    pub fn validate(&self) -> Result<(), String> {
        crate::secrets::SecretBox::new(&self.secrets_encryption_key, &self.secrets_previous_keys)?;
        if !matches!(self.lease_expiry_policy.as_str(), "resend" | "mark_unknown") {
            return Err("LEASE_EXPIRY_POLICY must be resend or mark_unknown".into());
        }
        for (name, rate) in [
            ("SMS_RATE_PER_SECOND", self.sms_rate_per_second),
            ("EMAIL_RATE_PER_SECOND", self.email_rate_per_second),
            ("WHATSAPP_RATE_PER_SECOND", self.whatsapp_rate_per_second),
        ] {
            if !rate.is_finite() || rate < 0.0 {
                return Err(format!("{name} must be 0 (no limit) or a positive number"));
            }
        }
        if !(1..=1_000_000).contains(&self.client_send_rate) {
            return Err(
                "CLIENT_SEND_RATE must be between 1 and 1000000 messages per second".into(),
            );
        }
        if !(1..=3650).contains(&self.callback_log_retention_days) {
            return Err("CALLBACK_LOG_RETENTION_DAYS must be between 1 and 3650".into());
        }
        if !self.delivery_webhook_secret.is_empty() && self.delivery_webhook_secret.len() < 32 {
            return Err("DELIVERY_WEBHOOK_SECRET must be at least 32 characters (or empty to switch delivery reports off)".into());
        }

        // In production, refuse settings that are only safe on a laptop.
        match self.app_env.as_str() {
            "development" => {}
            "production" => {
                let unsafe_providers = [
                    "console",
                    "fail-temporary",
                    "fail-permanent",
                    "fail-throttled",
                    "fail-uncertain",
                ];
                if unsafe_providers.contains(&self.sms_provider.as_str()) {
                    return Err(format!(
                        "APP_ENV=production can't use SMS_PROVIDER={}",
                        self.sms_provider
                    ));
                }
                if unsafe_providers.contains(&self.email_provider.as_str()) {
                    return Err(format!(
                        "APP_ENV=production can't use EMAIL_PROVIDER={}",
                        self.email_provider
                    ));
                }
                if self.mpesa_mode == "simulated" || self.mpesa_mode == "sandbox" {
                    return Err(format!(
                        "APP_ENV=production can't use MPESA_MODE={}",
                        self.mpesa_mode
                    ));
                }
                if !self.require_staff_2fa {
                    return Err("APP_ENV=production requires REQUIRE_STAFF_2FA=true".into());
                }
                if self.webhook_allow_private_urls {
                    return Err(
                        "APP_ENV=production can't use WEBHOOK_ALLOW_PRIVATE_URLS=true".into(),
                    );
                }
            }
            other => {
                return Err(format!(
                    "APP_ENV must be development or production, not '{other}'"
                ))
            }
        }

        if self.bootstrap_owner_email.is_some() != self.bootstrap_owner_password.is_some() {
            return Err(
                "set both BOOTSTRAP_OWNER_EMAIL and BOOTSTRAP_OWNER_PASSWORD, or neither".into(),
            );
        }
        // A typo here used to fall back to "console" silently.
        let test_kinds = [
            "console",
            "fail-temporary",
            "fail-permanent",
            "fail-throttled",
            "fail-uncertain",
        ];
        for (name, value, real) in [
            (
                "SMS_PROVIDER",
                &self.sms_provider,
                ["database", "africastalking", "http"],
            ),
            (
                "EMAIL_PROVIDER",
                &self.email_provider,
                ["database", "ses", "http"],
            ),
        ] {
            if !real.contains(&value.as_str()) && !test_kinds.contains(&value.as_str()) {
                return Err(format!(
                    "{name} must be one of {}, {} (got '{value}')",
                    real.join(", "),
                    test_kinds.join(", ")
                ));
            }
        }
        for (name, url) in [("SMS", &self.sms_api_url), ("EMAIL", &self.email_api_url)] {
            let provider = if name == "SMS" {
                &self.sms_provider
            } else {
                &self.email_provider
            };
            if provider == "http" {
                if url.is_empty() {
                    return Err(format!(
                        "{name}_PROVIDER is 'http' but {name}_API_URL is empty"
                    ));
                }
                // Never send API keys and customer data over plain HTTP.
                if !url.starts_with("https://") {
                    return Err(format!("{name}_API_URL must start with https://"));
                }
            }
        }
        if self.sms_provider == "africastalking"
            && (self.africastalking_username.is_empty() || self.africastalking_api_key.is_empty())
        {
            return Err("SMS_PROVIDER is 'africastalking': set AFRICASTALKING_USERNAME and AFRICASTALKING_API_KEY".into());
        }
        match self.mpesa_mode.as_str() {
            "disabled" | "simulated" => {}
            "sandbox" | "production" => {
                for (name, value) in [
                    ("MPESA_CONSUMER_KEY", &self.mpesa_consumer_key),
                    ("MPESA_CONSUMER_SECRET", &self.mpesa_consumer_secret),
                    ("MPESA_SHORTCODE", &self.mpesa_shortcode),
                    ("MPESA_PASSKEY", &self.mpesa_passkey),
                ] {
                    if value.is_empty() {
                        return Err(format!(
                            "MPESA_MODE is '{}' but {name} is empty",
                            self.mpesa_mode
                        ));
                    }
                }
                if !self.public_base_url.starts_with("https://") {
                    return Err(
                        "PUBLIC_BASE_URL must be an https:// address for M-Pesa callbacks".into(),
                    );
                }
                if self.mpesa_callback_secret.len() < 32 {
                    return Err(
                        "MPESA_CALLBACK_SECRET must be at least 32 random characters".into(),
                    );
                }
            }
            other => {
                return Err(format!(
                    "MPESA_MODE '{other}' is not one of disabled, simulated, sandbox, production"
                ))
            }
        }
        if self.mpesa_account_reference.is_empty() || self.mpesa_account_reference.len() > 12 {
            return Err("MPESA_ACCOUNT_REFERENCE must be 1-12 characters (a Daraja limit)".into());
        }
        if self.min_topup_kes > self.max_topup_kes {
            return Err("MIN_TOPUP_KES can't be above MAX_TOPUP_KES".into());
        }
        if self.claim_batch_size > 5_000 {
            return Err("CLAIM_BATCH_SIZE should not be above 5000".into());
        }
        Ok(())
    }

    /// Settings for automated tests: console providers, generous limits.
    /// (Public so the tests in /tests can use it.)
    pub fn test_defaults() -> Self {
        Config {
            database_url: String::new(),
            bind_address: "127.0.0.1:0".into(),
            admin_bind_address: "127.0.0.1:0".into(),
            smpp_bind_address: String::new(),
            smtp_bind_address: String::new(),
            smtp_hostname: "localhost".into(),
            smtp_tls_cert_path: String::new(),
            smtp_tls_key_path: String::new(),
            smtp_max_message_bytes: 1_000_000,
            bootstrap_owner_email: None,
            bootstrap_owner_password: None,
            db_max_connections: 5,
            rate_limit_per_second: 10_000.0,
            rate_limit_burst: 10_000.0,
            failed_auth_per_minute: 10_000.0,
            auth_cache_seconds: 10,
            trust_proxy_headers: false,
            require_staff_2fa: false,
            totp_issuer: "Stemic Test".into(),
            secrets_encryption_key:
                "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f".into(),
            secrets_previous_keys: Vec::new(),
            app_env: "development".into(),
            mpesa_mode: "simulated".into(),
            mpesa_consumer_key: String::new(),
            mpesa_consumer_secret: String::new(),
            mpesa_shortcode: "174379".into(),
            mpesa_passkey: String::new(),
            mpesa_transaction_type: "CustomerPayBillOnline".into(),
            public_base_url: "https://example.test".into(),
            mpesa_callback_allowed_ips: Vec::new(),
            self_signup: true,
            signup_free_sms_credits: 0,
            signup_free_email_credits: 0,
            mpesa_callback_secret: "test-callback-secret-0123456789abcdef".into(),
            mpesa_account_reference: "TOPUP".into(),
            sms_price_cents: 80,
            email_price_cents: 5,
            whatsapp_price_cents: 80,
            whatsapp_marketing_credits: 5,
            whatsapp_utility_credits: 1,
            whatsapp_authentication_credits: 1,
            ussd_session_credits: 1,
            min_topup_kes: 10,
            max_topup_kes: 150_000,
            require_two_person_approval: true,
            callback_log_retention_days: 90,
            // So high it never delays anything in tests (fairness has its own test).
            client_send_rate: 1_000_000,
            lease_expiry_policy: "resend".into(),
            delivery_webhook_secret: "test-delivery-secret-0123456789abcdef".into(),
            ses_sns_topic_arn: Some("arn:aws:sns:eu-west-1:123456789012:ses-events".into()),
            // Tests run a webhook receiver on 127.0.0.1.
            webhook_allow_private_urls: true,
            workers_per_channel: 1,
            claim_batch_size: 500,
            sms_concurrency: 10,
            email_concurrency: 10,
            whatsapp_concurrency: 10,
            sms_rate_per_second: 0.0,
            email_rate_per_second: 0.0,
            whatsapp_rate_per_second: 0.0,
            sms_provider: "console".into(),
            africastalking_username: String::new(),
            africastalking_api_key: String::new(),
            africastalking_url: String::new(),
            sms_api_url: String::new(),
            sms_api_key: String::new(),
            sms_default_sender: "TEST".into(),
            email_provider: "console".into(),
            ses_configuration_set: None,
            email_api_url: String::new(),
            email_api_key: String::new(),
            email_from: "test@example.com".into(),
        }
    }
}

/// A setting that MUST exist. Missing = the app refuses to start.
fn required(name: &str) -> Result<String, String> {
    std::env::var(name).map_err(|_| format!("missing required setting: {name}"))
}

/// A setting with a sensible default.
fn optional(name: &str, default: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| default.to_string())
}

/// A setting that must be a positive whole number.
fn number<T: std::str::FromStr + PartialOrd + Default>(
    name: &str,
    default: T,
) -> Result<T, String> {
    match std::env::var(name) {
        Err(_) => Ok(default),
        Ok(value) => match value.parse::<T>() {
            Ok(n) if n > T::default() => Ok(n),
            _ => Err(format!("{name} must be a positive number, got '{value}'")),
        },
    }
}

/// Like `number`, but 0 is allowed.
fn number_or_zero(name: &str, default: u64) -> Result<u64, String> {
    match std::env::var(name) {
        Err(_) => Ok(default),
        Ok(value) => value
            .parse::<u64>()
            .map_err(|_| format!("{name} must be 0 or a positive number, got '{value}'")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn production_refuses_unsafe_settings() {
        let mut config = Config::test_defaults();
        assert!(config.validate().is_ok());

        config.app_env = "production".into();
        assert!(config
            .validate()
            .unwrap_err()
            .contains("SMS_PROVIDER=console"));

        config.sms_provider = "africastalking".into();
        config.africastalking_username = "acme".into();
        config.africastalking_api_key = "key".into();
        config.email_provider = "ses".into();
        assert!(config
            .validate()
            .unwrap_err()
            .contains("MPESA_MODE=simulated"));

        config.mpesa_mode = "disabled".into();
        assert!(config.validate().unwrap_err().contains("REQUIRE_STAFF_2FA"));

        config.require_staff_2fa = true;
        assert!(config
            .validate()
            .unwrap_err()
            .contains("WEBHOOK_ALLOW_PRIVATE_URLS"));

        config.webhook_allow_private_urls = false;
        assert!(config.validate().is_ok());

        // "database": rely only on provider accounts set up in the admin API.
        config.sms_provider = "database".into();
        config.email_provider = "database".into();
        assert!(config.validate().is_ok());
        // A typo is refused instead of quietly becoming "console".
        config.sms_provider = "africastalkng".into();
        assert!(config
            .validate()
            .unwrap_err()
            .contains("SMS_PROVIDER must be one of"));
        config.sms_provider = "database".into();

        config.delivery_webhook_secret = "too-short".into();
        assert!(config
            .validate()
            .unwrap_err()
            .contains("DELIVERY_WEBHOOK_SECRET"));
        config.delivery_webhook_secret = String::new();
        assert!(config.validate().is_ok(), "empty = delivery reports off");

        config.secrets_encryption_key = "not-a-key".into();
        assert!(config.validate().is_err());
    }
}
