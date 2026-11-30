//! The platform as a library.
//!
//! `main.rs` is tiny: it reads settings and starts things. Everything else
//! lives here, so the automated tests in `/tests` can build the exact same app
//! and call it without starting a real server.
//!
//! Read the files in this order to understand the project:
//!   models.rs -> error.rs -> auth.rs -> security.rs -> credits.rs
//!   -> routes/messages.rs -> worker.rs -> providers.rs -> alerts.rs

pub mod alerts;
pub mod audit;
pub mod auth;
pub mod config;
pub mod credits;
pub mod error;
pub mod flow;
pub mod models;
pub mod mpesa;
pub mod pacer;
pub mod passwords;
pub mod payments;
pub mod permissions;
pub mod pricing;
pub mod providers;
pub mod routes;
pub mod routing;
pub mod scheduler;
pub mod secrets;
pub mod security;
pub mod sending;
pub mod smpp;
pub mod sms_segments;
pub mod smtp;
pub mod templating;
pub mod timestamp;
pub mod totp;
pub mod validation;
pub mod webhooks;
pub mod whatsapp;
pub mod worker;

use std::sync::Arc;

use sqlx::PgPool;

use crate::config::Config;
use crate::mpesa::MpesaGateway;
use crate::pacer::Pacer;
use crate::providers::{EmailProvider, SmsProvider};
use crate::routing::ProviderRouter;
use crate::secrets::SecretBox;
use crate::security::SecurityState;

/// `AppState` is the bag of shared things every request handler and worker needs.
///
/// `#[derive(Clone)]` lets us copy it cheaply: `PgPool` and `Arc` are just
/// pointers to the same underlying object, so cloning does NOT duplicate the
/// database connections, providers or rate-limit counters.
#[derive(Clone)]
pub struct AppState {
    pub db: PgPool,
    pub config: Arc<Config>,
    /// The fallback providers from SMS_PROVIDER / EMAIL_PROVIDER. Senders
    /// should go through `providers` instead, which prefers the accounts
    /// staff set up in the admin API.
    pub sms: Arc<SmsProvider>,
    pub email: Arc<EmailProvider>,
    /// Picks the provider account for each send, with failover (routing.rs).
    pub providers: Arc<ProviderRouter>,
    pub security: Arc<SecurityState>,
    /// How we take M-Pesa payments (or a simulator in development and tests).
    pub mpesa: Arc<MpesaGateway>,
    /// Encrypts and decrypts secrets stored in the database (2FA secrets).
    pub secrets: Arc<SecretBox>,
    /// Keep sends under each provider's rate limit (shared by all workers
    /// on this server). See pacer.rs.
    pub sms_pacer: Arc<Pacer>,
    pub email_pacer: Arc<Pacer>,
    pub whatsapp_pacer: Arc<Pacer>,
    /// HTTP client for customer webhooks: no redirects, public addresses only.
    pub webhook_http: reqwest::Client,
}

impl AppState {
    /// Builds the state with the providers chosen in the config.
    /// (`async` because connecting to Amazon SES loads AWS credentials.)
    pub async fn new(db: PgPool, config: Config) -> Self {
        let sms = SmsProvider::from_config(&config);
        let email = EmailProvider::from_config(&config).await;
        Self::with_providers(db, config, sms, email)
    }

    /// Replaces the M-Pesa gateway (tests use this to simulate outcomes).
    pub fn with_mpesa(mut self, mpesa: MpesaGateway) -> Self {
        self.mpesa = Arc::new(mpesa);
        self
    }

    /// Builds the state with specific providers (tests use this to simulate failures).
    pub fn with_providers(
        db: PgPool,
        config: Config,
        sms: SmsProvider,
        email: EmailProvider,
    ) -> Self {
        let sms = Arc::new(sms);
        let email = Arc::new(email);
        AppState {
            db,
            security: Arc::new(SecurityState::from_config(&config)),
            mpesa: Arc::new(MpesaGateway::from_config(&config)),
            // The key was checked by Config::validate, so this can't fail at runtime.
            secrets: Arc::new(
                SecretBox::new(
                    &config.secrets_encryption_key,
                    &config.secrets_previous_keys,
                )
                .expect("SECRETS_ENCRYPTION_KEY(_PREVIOUS) were validated"),
            ),
            providers: Arc::new(ProviderRouter::new(
                sms.clone(),
                email.clone(),
                config.app_env != "production",
            )),
            sms,
            email,
            sms_pacer: Arc::new(Pacer::new(config.sms_rate_per_second)),
            email_pacer: Arc::new(Pacer::new(config.email_rate_per_second)),
            whatsapp_pacer: Arc::new(Pacer::new(config.whatsapp_rate_per_second)),
            webhook_http: crate::webhooks::http_client(config.webhook_allow_private_urls),
            config: Arc::new(config),
        }
    }
}
