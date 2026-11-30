//! Provider accounts: which outside services deliver SMS and email.
//! Staff set these up while the system runs; no redeploy needed.
//!
//!   GET   /admin/providers             list, with each account's health
//!   POST  /admin/providers             add an account
//!   PATCH /admin/providers/{id}        change settings, credentials, priority, on/off
//!   POST  /admin/providers/{id}/test   send one real test message through it
//!
//! Viewing: owners and sub-admins. Changing: owners only, because these
//! credentials send every customer's messages.
//!
//! CREDENTIALS are write-only: they go in `secret`, are encrypted before they
//! touch the database, and are never returned or logged. The list shows only
//! WHICH credential fields are set (e.g. ["api_key"]).
//!
//! What each kind needs (`settings` are visible, `secret` is hidden):
//!   africastalking (sms) settings: username, sender?, url? (default: live API)
//!                        secret:   api_key
//!   http (sms)           settings: url (https), sender?      secret: api_key
//!   ses (email)          settings: region, from, configuration_set?
//!                        secret:   access_key_id + secret_access_key, or none
//!                                  to use the server's IAM role
//!   http (email)         settings: url (https), from         secret: api_key
//!   whatsapp_cloud       settings: phone_number_id, waba_id, graph_version?
//!                        secret:   access_token, app_secret, verify_token
//!   console, fail-temporary, fail-permanent: test kinds, refused in production

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use uuid::Uuid;

use crate::audit;
use crate::auth::Staff;
use crate::error::{is_unique_violation, AppError};
use crate::models::Channel;
use crate::payments::CardGateway;
use crate::permissions::staff_perm;
use crate::providers::{EmailProvider, SmsProvider};
use crate::routing::{decrypt_secret, is_test_kind, secret_context};
use crate::timestamp::Timestamp;
use crate::validation::{normalize_email, normalize_phone};
use crate::AppState;

/// Setting names that look like credentials: they belong in `secret`.
const SECRET_LOOKING: [&str; 6] = ["key", "secret", "password", "token", "pass", "auth"];

#[derive(sqlx::FromRow)]
struct AccountRow {
    id: Uuid,
    name: String,
    channel: String,
    kind: String,
    settings: Value,
    secret_encrypted: Option<String>,
    priority: i32,
    is_enabled: bool,
    created_at: Timestamp,
    updated_at: Timestamp,
}

const ACCOUNT_COLUMNS: &str = "id, name, channel, kind, settings, secret_encrypted, priority, is_enabled, created_at, updated_at";

#[derive(Serialize)]
pub struct AccountView {
    id: Uuid,
    name: String,
    channel: String,
    kind: String,
    settings: Value,
    /// Names of the credential fields that are set — never their values.
    secret_fields: Vec<String>,
    priority: i32,
    is_enabled: bool,
    /// Position in the channel's current sending order (1 = tried first);
    /// None if it isn't being used (off, or misconfigured).
    sending_order: Option<usize>,
    health: crate::routing::AccountHealth,
    created_at: Timestamp,
    updated_at: Timestamp,
}

/// What a provider account is for.
#[derive(Clone, Copy, PartialEq)]
enum Purpose {
    Send(Channel),
    Payments,
}

impl Purpose {
    fn as_str(self) -> &'static str {
        match self {
            Purpose::Send(channel) => channel.as_str(),
            Purpose::Payments => "payments",
        }
    }
}

fn channel_of(text: &str) -> Result<Purpose, AppError> {
    match text {
        "payments" => Ok(Purpose::Payments),
        other => Channel::parse(other)
            .map(Purpose::Send)
            .ok_or_else(|| AppError::BadRequest("channel must be sms, email or payments".into())),
    }
}

/// Which kinds can serve which purpose.
fn kind_fits(purpose: Purpose, kind: &str) -> bool {
    match purpose {
        Purpose::Send(Channel::Sms) => {
            matches!(kind, "africastalking" | "http") || is_test_kind(kind)
        }
        Purpose::Send(Channel::Email) => matches!(kind, "ses" | "http") || is_test_kind(kind),
        Purpose::Send(Channel::Whatsapp) => kind == "whatsapp_cloud" || is_test_kind(kind),
        Purpose::Payments => matches!(kind, "pesapal" | "console" | "fail-permanent"),
    }
}

fn check_name(name: &str) -> Result<String, AppError> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 100 {
        return Err(AppError::BadRequest("name must be 1-100 characters".into()));
    }
    Ok(name.to_string())
}

/// Settings and secrets are flat objects of text values.
fn flat_text_object(value: Value, what: &str) -> Result<Map<String, Value>, AppError> {
    let Value::Object(map) = value else {
        return Err(AppError::BadRequest(format!("{what} must be an object")));
    };
    if map.len() > 20 {
        return Err(AppError::BadRequest(format!("{what} has too many fields")));
    }
    for (key, value) in &map {
        let ok = value.as_str().is_some_and(|v| v.len() <= 2000);
        if key.is_empty() || key.len() > 50 || !ok {
            return Err(AppError::BadRequest(format!(
                "{what}.{key} must be text (up to 2,000 characters)"
            )));
        }
    }
    Ok(map)
}

fn check_settings(settings: Value) -> Result<Value, AppError> {
    let map = flat_text_object(settings, "settings")?;
    if let Some(key) = map.keys().find(|k| {
        let k = k.to_ascii_lowercase();
        SECRET_LOOKING.iter().any(|word| k.contains(word))
    }) {
        return Err(AppError::BadRequest(format!(
            "settings.{key} looks like a credential: put it in \"secret\", which is encrypted and never shown"
        )));
    }
    Ok(Value::Object(map))
}

/// Builds the provider exactly as the router will, so a bad setup is caught
/// now (with a helpful message) instead of when messages start failing.
async fn check_builds(
    purpose: Purpose,
    kind: &str,
    settings: &Value,
    secret: &Value,
) -> Result<(), AppError> {
    let built = match purpose {
        Purpose::Send(Channel::Sms) => {
            SmsProvider::from_account(kind, settings, secret).map(|_| ())
        }
        Purpose::Send(Channel::Email) => EmailProvider::from_account(kind, settings, secret)
            .await
            .map(|_| ()),
        Purpose::Send(Channel::Whatsapp) => {
            crate::whatsapp::WhatsappProvider::from_account(kind, settings, secret).map(|_| ())
        }
        Purpose::Payments => CardGateway::from_account(kind, settings, secret).map(|_| ()),
    };
    built.map_err(AppError::BadRequest)
}

fn check_kind_allowed(state: &AppState, purpose: Purpose, kind: &str) -> Result<(), AppError> {
    if !kind_fits(purpose, kind) {
        return Err(AppError::BadRequest(format!(
            "\"{kind}\" can't be used for {}",
            purpose.as_str()
        )));
    }
    if is_test_kind(kind) && !state.providers.allows_test_kinds() {
        return Err(AppError::BadRequest(format!(
            "\"{kind}\" is a test kind and can't be used in production"
        )));
    }
    Ok(())
}

fn secret_fields(state: &AppState, row: &AccountRow) -> Vec<String> {
    match decrypt_secret(&state.secrets, row.id, row.secret_encrypted.as_deref()) {
        // ipn_secret is generated by us, not entered by staff: not listed.
        Ok(Value::Object(map)) => map.keys().filter(|k| *k != "ipn_secret").cloned().collect(),
        _ => Vec::new(),
    }
}

/// The payment provider used for NEW payments: the first enabled one.
pub(crate) async fn first_payment_account(state: &AppState) -> Result<Option<Uuid>, AppError> {
    Ok(sqlx::query_scalar(
        "SELECT id FROM provider_accounts WHERE channel = 'payments' AND is_enabled
         ORDER BY priority, created_at LIMIT 1",
    )
    .fetch_optional(&state.db)
    .await?)
}

async fn view(state: &AppState, row: AccountRow) -> AccountView {
    let (health, sending_order) = match Channel::parse(&row.channel) {
        Some(channel) => {
            let health = state
                .providers
                .health(&state.db, &state.secrets, row.id, row.is_enabled)
                .await;
            let order = state
                .providers
                .active_order(&state.db, &state.secrets, channel)
                .await
                .iter()
                .position(|id| *id == row.id)
                .map(|i| i + 1);
            (health, order)
        }
        // Payment accounts: no circuit breaker; "in use" = the first enabled one.
        None => {
            let problem =
                match decrypt_secret(&state.secrets, row.id, row.secret_encrypted.as_deref()) {
                    Ok(secret) => {
                        CardGateway::from_account(&row.kind, &row.settings, &secret).err()
                    }
                    Err(problem) => Some(problem),
                };
            let in_use = first_payment_account(state).await.ok().flatten() == Some(row.id);
            let health = crate::routing::AccountHealth {
                state: if !row.is_enabled {
                    "disabled"
                } else if problem.is_some() {
                    "misconfigured"
                } else {
                    "active"
                },
                consecutive_failures: 0,
                paused_for_seconds: None,
                last_error: None,
                problem,
            };
            (health, (in_use && row.is_enabled).then_some(1))
        }
    };
    AccountView {
        secret_fields: secret_fields(state, &row),
        id: row.id,
        name: row.name,
        channel: row.channel,
        kind: row.kind,
        settings: row.settings,
        priority: row.priority,
        is_enabled: row.is_enabled,
        sending_order,
        health,
        created_at: row.created_at,
        updated_at: row.updated_at,
    }
}

async fn load(state: &AppState, id: Uuid) -> Result<AccountRow, AppError> {
    let sql = format!("SELECT {ACCOUNT_COLUMNS} FROM provider_accounts WHERE id = $1");
    sqlx::query_as::<_, AccountRow>(&sql)
        .bind(id)
        .fetch_optional(&state.db)
        .await?
        .ok_or_else(|| AppError::NotFound("provider account not found".into()))
}

// ---------------------------------------------------------------------------
// GET /admin/providers
// ---------------------------------------------------------------------------

pub async fn list_providers(
    State(state): State<AppState>,
    _staff: Staff<staff_perm::ViewProviders>,
) -> Result<Json<Value>, AppError> {
    let sql = format!(
        "SELECT {ACCOUNT_COLUMNS} FROM provider_accounts ORDER BY channel, priority, created_at"
    );
    let rows = sqlx::query_as::<_, AccountRow>(&sql)
        .fetch_all(&state.db)
        .await?;
    let mut accounts = Vec::with_capacity(rows.len());
    for row in rows {
        accounts.push(view(&state, row).await);
    }
    // When a channel has no working account, the environment fallback is used.
    let fallback = |channel: &str, env: &str| {
        let in_use = !accounts
            .iter()
            .any(|a| a.channel == channel && a.sending_order.is_some());
        json!({ "provider": env, "in_use": in_use })
    };
    let fallbacks = json!({
        "sms": fallback("sms", &state.config.sms_provider),
        "email": fallback("email", &state.config.email_provider),
    });
    Ok(Json(json!({ "accounts": accounts, "fallback": fallbacks })))
}

// ---------------------------------------------------------------------------
// POST /admin/providers
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateProvider {
    name: String,
    channel: String,
    kind: String,
    #[serde(default = "empty_object")]
    settings: Value,
    #[serde(default = "empty_object")]
    secret: Value,
    priority: Option<i32>,
    is_enabled: Option<bool>,
}

fn empty_object() -> Value {
    Value::Object(Map::new())
}

fn check_priority(priority: i32) -> Result<i32, AppError> {
    if (0..=10_000).contains(&priority) {
        Ok(priority)
    } else {
        Err(AppError::BadRequest(
            "priority must be 0-10000 (lower is tried first)".into(),
        ))
    }
}

/// Encrypts a secret for this account; an empty secret is stored as NULL.
fn seal(
    state: &AppState,
    id: Uuid,
    secret: &Map<String, Value>,
) -> Result<Option<String>, AppError> {
    if secret.is_empty() {
        return Ok(None);
    }
    let plaintext = Value::Object(secret.clone()).to_string();
    state
        .secrets
        .encrypt(&plaintext, &secret_context(id))
        .map(Some)
        .map_err(AppError::Internal)
}

pub async fn create_provider(
    State(state): State<AppState>,
    staff: Staff<staff_perm::ManageProviders>,
    Json(req): Json<CreateProvider>,
) -> Result<(StatusCode, Json<AccountView>), AppError> {
    let name = check_name(&req.name)?;
    let channel = channel_of(&req.channel)?;
    let kind = req.kind.trim().to_string();
    check_kind_allowed(&state, channel, &kind)?;
    let settings = check_settings(req.settings)?;
    let secret = flat_text_object(req.secret, "secret")?;
    let priority = check_priority(req.priority.unwrap_or(100))?;
    check_builds(channel, &kind, &settings, &Value::Object(secret.clone())).await?;

    let id = Uuid::new_v4();
    let sealed = seal(&state, id, &secret)?;
    let secret_names: Vec<&String> = secret.keys().collect();

    let mut tx = state.db.begin().await?;
    sqlx::query(
        "INSERT INTO provider_accounts
             (id, name, channel, kind, settings, secret_encrypted, priority, is_enabled, created_by)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
    )
    .bind(id)
    .bind(&name)
    .bind(channel.as_str())
    .bind(&kind)
    .bind(&settings)
    .bind(&sealed)
    .bind(priority)
    .bind(req.is_enabled.unwrap_or(true))
    .bind(staff.id)
    .execute(&mut *tx)
    .await
    .map_err(|err| {
        if is_unique_violation(&err) {
            AppError::Conflict("a provider account with this name already exists".into())
        } else {
            err.into()
        }
    })?;
    // Never the secret's values: only which fields were given.
    audit::record(
        &mut *tx,
        staff.audit_actor(),
        None,
        "provider.create",
        json!({ "provider_id": id, "name": name, "channel": channel.as_str(), "kind": kind,
                "settings": settings, "secret_fields": secret_names, "priority": priority }),
    )
    .await?;
    tx.commit().await?;

    state.providers.invalidate();
    let row = load(&state, id).await?;
    Ok((StatusCode::CREATED, Json(view(&state, row).await)))
}

// ---------------------------------------------------------------------------
// PATCH /admin/providers/{id}
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateProvider {
    name: Option<String>,
    /// Replaces ALL settings.
    settings: Option<Value>,
    /// Replaces ALL credentials (`{}` removes them). Leave out to keep them.
    secret: Option<Value>,
    priority: Option<i32>,
    is_enabled: Option<bool>,
}

pub async fn update_provider(
    State(state): State<AppState>,
    staff: Staff<staff_perm::ManageProviders>,
    Path(id): Path<Uuid>,
    Json(req): Json<UpdateProvider>,
) -> Result<Json<AccountView>, AppError> {
    let current = load(&state, id).await?;
    let channel = channel_of(&current.channel)?;
    check_kind_allowed(&state, channel, &current.kind)?;

    let name = req.name.as_deref().map(check_name).transpose()?;
    let settings = match req.settings {
        Some(settings) => check_settings(settings)?,
        None => current.settings.clone(),
    };
    let (secret, sealed, secret_changed) = match req.secret {
        Some(secret) => {
            let mut secret = flat_text_object(secret, "secret")?;
            // Keep the IPN secret we generated: the provider calls a URL with it.
            if let Ok(Value::Object(old)) =
                decrypt_secret(&state.secrets, id, current.secret_encrypted.as_deref())
            {
                if let (Some(ipn), false) =
                    (old.get("ipn_secret"), secret.contains_key("ipn_secret"))
                {
                    secret.insert("ipn_secret".into(), ipn.clone());
                }
            }
            let sealed = seal(&state, id, &secret)?;
            (Value::Object(secret), sealed, true)
        }
        None => {
            let secret = decrypt_secret(&state.secrets, id, current.secret_encrypted.as_deref())
                .map_err(|problem| {
                    AppError::BadRequest(format!(
                        "this account's saved credentials can't be used ({problem}); send new ones in \"secret\""
                    ))
                })?;
            (secret, current.secret_encrypted.clone(), false)
        }
    };
    let priority = req.priority.map(check_priority).transpose()?;
    check_builds(channel, &current.kind, &settings, &secret).await?;

    let mut tx = state.db.begin().await?;
    sqlx::query(
        "UPDATE provider_accounts
         SET name = COALESCE($2, name), settings = $3, secret_encrypted = $4,
             priority = COALESCE($5, priority), is_enabled = COALESCE($6, is_enabled),
             updated_at = now()
         WHERE id = $1",
    )
    .bind(id)
    .bind(&name)
    .bind(&settings)
    .bind(&sealed)
    .bind(priority)
    .bind(req.is_enabled)
    .execute(&mut *tx)
    .await
    .map_err(|err| {
        if is_unique_violation(&err) {
            AppError::Conflict("a provider account with this name already exists".into())
        } else {
            err.into()
        }
    })?;
    audit::record(
        &mut *tx,
        staff.audit_actor(),
        None,
        "provider.update",
        json!({ "provider_id": id, "name": name, "settings": settings,
                "credentials_replaced": secret_changed, "priority": priority,
                "is_enabled": req.is_enabled }),
    )
    .await?;
    tx.commit().await?;

    state.providers.invalidate();
    let row = load(&state, id).await?;
    Ok(Json(view(&state, row).await))
}

// ---------------------------------------------------------------------------
// POST /admin/providers/{id}/test
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TestSend {
    /// A phone number (SMS accounts) or email address (email accounts) you
    /// own. Payment accounts need none: their test only checks credentials.
    to: Option<String>,
}

/// Sends one real message through THIS account (whatever its priority, even
/// if switched off), so staff can check new credentials before going live.
/// Not charged to any company; recorded in the audit log.
pub async fn test_provider(
    State(state): State<AppState>,
    staff: Staff<staff_perm::ManageProviders>,
    Path(id): Path<Uuid>,
    Json(req): Json<TestSend>,
) -> Result<Json<Value>, AppError> {
    let row = load(&state, id).await?;
    let channel = channel_of(&row.channel)?;
    check_kind_allowed(&state, channel, &row.kind)?;
    let secret = decrypt_secret(&state.secrets, id, row.secret_encrypted.as_deref())
        .map_err(AppError::BadRequest)?;
    let text = "Stemic test message: this provider account works.";

    let channel = match channel {
        Purpose::Send(channel) => channel,
        Purpose::Payments => {
            // Payment accounts: check the credentials work. No money moves.
            let gateway = CardGateway::from_account(&row.kind, &row.settings, &secret)
                .map_err(AppError::BadRequest)?;
            let result = gateway.check_credentials().await;
            audit::record(
                &state.db,
                staff.audit_actor(),
                None,
                "provider.test",
                json!({ "provider_id": id, "credentials_ok": result.is_ok() }),
            )
            .await?;
            return Ok(Json(match result {
                Ok(()) => json!({ "credentials_ok": true }),
                Err(err) => json!({ "credentials_ok": false, "error": err.0 }),
            }));
        }
    };
    let to = req.to.as_deref().unwrap_or("");
    let result = match channel {
        Channel::Sms => {
            let to = normalize_phone(to)
                .ok_or_else(|| AppError::BadRequest("to must be a phone number".into()))?;
            let provider = SmsProvider::from_account(&row.kind, &row.settings, &secret)
                .map_err(AppError::BadRequest)?;
            provider.send(&to, text, None).await
        }
        Channel::Email => {
            let to = normalize_email(to)
                .ok_or_else(|| AppError::BadRequest("to must be an email address".into()))?;
            let provider = EmailProvider::from_account(&row.kind, &row.settings, &secret)
                .await
                .map_err(AppError::BadRequest)?;
            provider.send(&to, "Stemic provider test", text, None).await
        }
        Channel::Whatsapp => {
            let to = normalize_phone(to)
                .ok_or_else(|| AppError::BadRequest("to must be a phone number".into()))?;
            let provider =
                crate::whatsapp::WhatsappProvider::from_account(&row.kind, &row.settings, &secret)
                    .map_err(AppError::BadRequest)?;
            // Meta gives every business the "hello_world" template for tests.
            provider
                .send_template(&to, "hello_world", "en_US", &[])
                .await
        }
    };

    let reply = match &result {
        Ok(provider_message_id) => {
            json!({ "sent": true, "provider_message_id": provider_message_id })
        }
        Err(err) => {
            json!({ "sent": false, "failure": format!("{:?}", err.kind), "error": err.message })
        }
    };
    audit::record(
        &state.db,
        staff.audit_actor(),
        None,
        "provider.test",
        json!({ "provider_id": id, "sent": result.is_ok(),
                "to": crate::security::mask_recipient(to) }),
    )
    .await?;
    Ok(Json(reply))
}

// ---------------------------------------------------------------------------
// POST /admin/providers/{id}/register-ipn  (payment accounts)
// ---------------------------------------------------------------------------

/// Tells the payment provider where to send payment notifications. The URL
/// carries a random secret we generate and keep (encrypted) with the
/// account's credentials. Safe to run again: the same secret is reused.
pub async fn register_ipn(
    State(state): State<AppState>,
    staff: Staff<staff_perm::ManageProviders>,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, AppError> {
    let row = load(&state, id).await?;
    if channel_of(&row.channel)? != Purpose::Payments {
        return Err(AppError::BadRequest(
            "only payment accounts have an IPN".into(),
        ));
    }
    let base = state.config.public_base_url.trim_end_matches('/');
    if base.is_empty() {
        return Err(AppError::BadRequest(
            "set PUBLIC_BASE_URL first: the provider must be able to reach us".into(),
        ));
    }
    let mut secret = match decrypt_secret(&state.secrets, id, row.secret_encrypted.as_deref())
        .map_err(AppError::BadRequest)?
    {
        Value::Object(map) => map,
        _ => Map::new(),
    };
    let ipn_secret = match secret.get("ipn_secret").and_then(Value::as_str) {
        Some(existing) => existing.to_string(),
        None => crate::auth::generate_token("ipn"),
    };
    let gateway =
        CardGateway::from_account(&row.kind, &row.settings, &Value::Object(secret.clone()))
            .map_err(AppError::BadRequest)?;
    let url = format!("{base}/webhooks/pesapal/{id}/{ipn_secret}");
    let ipn_id = gateway
        .register_ipn(&url)
        .await
        .map_err(|err| AppError::BadRequest(err.0))?;

    secret.insert("ipn_secret".into(), Value::String(ipn_secret));
    let sealed = seal(&state, id, &secret)?;
    let mut settings = match row.settings {
        Value::Object(map) => map,
        _ => Map::new(),
    };
    settings.insert("ipn_id".into(), Value::String(ipn_id.clone()));

    let mut tx = state.db.begin().await?;
    sqlx::query(
        "UPDATE provider_accounts SET settings = $2, secret_encrypted = $3, updated_at = now() WHERE id = $1",
    )
    .bind(id)
    .bind(Value::Object(settings))
    .bind(&sealed)
    .execute(&mut *tx)
    .await?;
    audit::record(
        &mut *tx,
        staff.audit_actor(),
        None,
        "provider.register_ipn",
        json!({ "provider_id": id, "ipn_id": ipn_id }),
    )
    .await?;
    tx.commit().await?;
    Ok(Json(json!({ "registered": true, "ipn_id": ipn_id })))
}
