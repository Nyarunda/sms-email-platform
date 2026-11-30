//! ============================================================================
//! AUTHENTICATION ("who are you?") and AUTHORISATION ("are you allowed?")
//!
//! Three kinds of token, recognisable by their first letters:
//!
//!   sk_...  API key         — used by a company's SOFTWARE. Has scopes.
//!   us_...  user session    — a company USER who logged in with a password.
//!   st_...  staff session   — platform STAFF who logged in (admin port only).
//!
//! Every token is ~244 random bits. We only ever store its SHA-256 hash.
//!
//! HOW HANDLERS USE THIS
//!   async fn send_sms(member: Member<perm::SmsSend>, ...)        // company side
//!   async fn top_up(staff: Staff<staff_perm::RecordTopUps>, ...) // staff side
//!
//! Before the handler runs, the extractor:
//!   1. blocks IPs that guessed wrong too often     (429)
//!   2. finds who owns the token (cache, then DB)   (401 if nobody)
//!   3. blocks suspended companies / deactivated people (403 / 401)
//!   4. applies the per-company rate limit          (429)
//!   5. checks the permission in the type           (403)
//!
//! Forgetting a check is impossible: a handler that asks for a `Member<P>`
//! simply cannot receive one unless every step passed.
//! ============================================================================

use std::marker::PhantomData;
use std::ops::Deref;

use crate::timestamp::Timestamp;
use axum::extract::FromRequestParts;
use axum::http::header::AUTHORIZATION;
use axum::http::request::Parts;
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use uuid::Uuid;

use crate::audit::Actor;
use crate::error::AppError;
use crate::permissions::{
    ClientPermission, ClientPermissionMarker, ClientRole, StaffPermissionMarker, StaffRole,
};
use crate::security::client_ip;
use crate::AppState;

/// How long a login lasts before the person must log in again.
pub const SESSION_HOURS: i32 = 12;

pub const API_KEY_PREFIX: &str = "sk";
pub const USER_SESSION_PREFIX: &str = "us";
pub const STAFF_SESSION_PREFIX: &str = "st";

/// Makes a new random token like "sk_3f9a...". Two UUIDv4s come from the
/// operating system's secure random generator: ~244 bits, impossible to guess.
pub fn generate_token(prefix: &str) -> String {
    format!(
        "{prefix}_{}{}",
        Uuid::new_v4().simple(),
        Uuid::new_v4().simple()
    )
}

/// One-way fingerprint of a token. Tokens are long and random, so a fast
/// hash is safe here (human passwords use slow Argon2 instead — see passwords.rs).
pub fn hash_token(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

/// Reads the token from `Authorization: Bearer <token>`.
fn bearer_token(parts: &Parts) -> Option<String> {
    let value = parts.headers.get(AUTHORIZATION)?.to_str().ok()?;
    let token = value.strip_prefix("Bearer ")?.trim();
    if token.is_empty() || token.len() > 200 {
        return None;
    }
    Some(token.to_string())
}

/// Compares two secrets in a way that always takes the same time.
///
/// A normal `==` stops at the first different character. Attackers can
/// measure that tiny time difference and guess a secret letter by letter
/// (a "timing attack"). This version always checks every byte.
pub(crate) fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter()
        .zip(b.iter())
        .fold(0u8, |diff, (x, y)| diff | (x ^ y))
        == 0
}

/// Counts a failed attempt against an IP. Returns 401, or 429 once over the limit.
pub fn record_failed_attempt(state: &AppState, ip: &str) -> AppError {
    tracing::warn!("failed authentication from {ip}");
    if state.security.failed_auth_limiter.check(ip) {
        AppError::Unauthorized
    } else {
        AppError::TooManyRequests
    }
}

// ===========================================================================
// COMPANY SIDE
// ===========================================================================

/// Who is acting for a company: a logged-in person, or an API key.
#[derive(Debug, Clone)]
pub enum ClientActor {
    User {
        id: Uuid,
        role: ClientRole,
        is_active: bool,
        /// Still on the temporary password they were given.
        must_change_password: bool,
    },
    ApiKey {
        id: Uuid,
        scopes: Vec<ClientPermission>,
    },
}

/// Everything we know about a company-side caller.
#[derive(Debug, Clone)]
pub struct ClientPrincipal {
    pub client_id: Uuid,
    pub client_name: String,
    pub sender_id: Option<String>,
    pub client_active: bool,
    pub actor: ClientActor,
    /// Hash of the token used, so logout/revoke can forget it.
    pub token_hash: String,
}

impl ClientPrincipal {
    /// THE permission check for the company side.
    pub fn has(&self, permission: ClientPermission) -> bool {
        match &self.actor {
            ClientActor::User { role, .. } => role.allows(permission),
            // A key needs the scope AND the permission must be one keys may ever hold.
            ClientActor::ApiKey { scopes, .. } => {
                permission.allowed_for_api_keys() && scopes.contains(&permission)
            }
        }
    }

    /// The logged-in user's id and role (None for API keys).
    pub fn user(&self) -> Option<(Uuid, ClientRole)> {
        match &self.actor {
            ClientActor::User { id, role, .. } => Some((*id, *role)),
            ClientActor::ApiKey { .. } => None,
        }
    }

    /// For the audit log.
    pub fn audit_actor(&self) -> Actor {
        match &self.actor {
            ClientActor::User { id, .. } => Actor::ClientUser(*id),
            ClientActor::ApiKey { id, .. } => Actor::ApiKey(*id),
        }
    }

    /// For endpoints whose permission depends on the request (e.g. "send"
    /// needs sms:send or email:send depending on the channel). Applies the
    /// same rules as the `Member<P>` extractor, at run time.
    pub fn require(&self, permission: ClientPermission) -> Result<(), AppError> {
        if let ClientActor::User {
            must_change_password: true,
            ..
        } = self.actor
        {
            return Err(AppError::Forbidden(
                "change your temporary password first: POST /v1/auth/change-password".into(),
            ));
        }
        if self.has(permission) {
            Ok(())
        } else {
            Err(AppError::Forbidden(format!(
                "you don't have the '{}' permission",
                permission.as_str()
            )))
        }
    }

    /// All permissions this caller has.
    pub fn permissions(&self) -> Vec<ClientPermission> {
        ClientPermission::ALL
            .into_iter()
            .filter(|p| self.has(*p))
            .collect()
    }
}

/// Who owns an API key, for non-HTTP doors (SMTP). Only API keys, never a
/// person's session token. Uses the same cache and lookup as the HTTP API.
pub(crate) async fn api_key_principal(
    state: &AppState,
    key: &str,
) -> Result<Option<ClientPrincipal>, AppError> {
    if !key.starts_with("sk_") {
        return Ok(None);
    }
    let token_hash = hash_token(key);
    if let Some(cached) = state.security.client_cache.get(&token_hash) {
        return Ok(Some(cached));
    }
    let found = lookup_client_principal(&state.db, key, &token_hash).await?;
    if let Some(principal) = &found {
        state
            .security
            .client_cache
            .insert(token_hash, principal.clone());
    }
    Ok(found)
}

/// One API-key row: key id, scopes, company id, name, sender id, active.
type ApiKeyRow = (Uuid, Vec<String>, Uuid, String, Option<String>, bool);

/// Finds who owns a company-side token. `None` = nobody (wrong/expired/revoked).
async fn lookup_client_principal(
    db: &PgPool,
    token: &str,
    token_hash: &str,
) -> Result<Option<ClientPrincipal>, AppError> {
    if token.starts_with("sk_") {
        let row: Option<ApiKeyRow> = sqlx::query_as(
            "SELECT k.id, k.scopes, c.id, c.name, c.sender_id, c.is_active
             FROM api_keys k JOIN clients c ON c.id = k.client_id
             WHERE k.key_hash = $1 AND k.revoked_at IS NULL",
        )
        .bind(token_hash)
        .fetch_optional(db)
        .await?;

        Ok(row.map(
            |(key_id, scopes, client_id, client_name, sender_id, client_active)| ClientPrincipal {
                client_id,
                client_name,
                sender_id,
                client_active,
                actor: ClientActor::ApiKey {
                    id: key_id,
                    // Unknown scope names are ignored rather than trusted.
                    scopes: scopes
                        .iter()
                        .filter_map(|s| ClientPermission::parse(s))
                        .collect(),
                },
                token_hash: token_hash.to_string(),
            },
        ))
    } else if token.starts_with("us_") {
        #[allow(clippy::type_complexity)]
        let row: Option<(Uuid, String, bool, bool, Uuid, String, Option<String>, bool)> = sqlx::query_as(
            "SELECT u.id, u.role, u.is_active, u.must_change_password, c.id, c.name, c.sender_id, c.is_active
             FROM user_sessions s
             JOIN client_users u ON u.id = s.user_id
             JOIN clients c ON c.id = u.client_id
             WHERE s.token_hash = $1 AND s.expires_at > now()",
        )
        .bind(token_hash)
        .fetch_optional(db)
        .await?;

        Ok(row.and_then(
            |(
                user_id,
                role,
                is_active,
                must_change_password,
                client_id,
                client_name,
                sender_id,
                client_active,
            )| {
                // An unknown role in the database means "no access", never "full access".
                let role = ClientRole::parse(&role)?;
                Some(ClientPrincipal {
                    client_id,
                    client_name,
                    sender_id,
                    client_active,
                    actor: ClientActor::User {
                        id: user_id,
                        role,
                        is_active,
                        must_change_password,
                    },
                    token_hash: token_hash.to_string(),
                })
            },
        ))
    } else {
        Ok(None)
    }
}

/// Any authenticated company caller (no specific permission needed).
pub struct ClientSession(pub ClientPrincipal);

impl FromRequestParts<AppState> for ClientSession {
    type Rejection = AppError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let security = &state.security;
        let ip = client_ip(parts, state.config.trust_proxy_headers);

        // 1. Locked out for guessing? Reject before any database work.
        if !security.failed_auth_limiter.has_tokens(&ip) {
            return Err(AppError::TooManyRequests);
        }

        let Some(token) = bearer_token(parts) else {
            return Err(record_failed_attempt(state, &ip));
        };
        let token_hash = hash_token(&token);

        // 2. Who is it? Cache first, then the database.
        let principal = match security.client_cache.get(&token_hash) {
            Some(cached) => Some(cached),
            None => {
                let found = lookup_client_principal(&state.db, &token, &token_hash).await?;
                if let Some(principal) = &found {
                    security
                        .client_cache
                        .insert(token_hash.clone(), principal.clone());
                }
                found
            }
        };
        let Some(principal) = principal else {
            return Err(record_failed_attempt(state, &ip));
        };

        // 3. Suspended company / deactivated person.
        if !principal.client_active {
            return Err(AppError::Forbidden(
                "this account is suspended — please contact support".into(),
            ));
        }
        if let ClientActor::User {
            is_active: false, ..
        } = principal.actor
        {
            return Err(AppError::Unauthorized);
        }

        // 4. Per-company rate limit (shared by all of a company's users and keys).
        if !security
            .client_limiter
            .check(&principal.client_id.to_string())
        {
            return Err(AppError::TooManyRequests);
        }

        Ok(ClientSession(principal))
    }
}

/// An authenticated company caller who HAS permission `P`.
///
/// `PhantomData<fn() -> P>` stores the permission in the type without storing
/// any data. (The `fn() -> P` form keeps `Member` thread-safe whatever `P` is.)
pub struct Member<P> {
    principal: ClientPrincipal,
    _permission: PhantomData<fn() -> P>,
}

/// Lets handlers write `member.client_id` instead of `member.principal.client_id`.
impl<P> Deref for Member<P> {
    type Target = ClientPrincipal;
    fn deref(&self) -> &ClientPrincipal {
        &self.principal
    }
}

impl<P: ClientPermissionMarker> FromRequestParts<AppState> for Member<P> {
    type Rejection = AppError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let ClientSession(principal) = ClientSession::from_request_parts(parts, state).await?;
        // A temporary password only lets you log in and change it.
        if let ClientActor::User {
            must_change_password: true,
            ..
        } = principal.actor
        {
            return Err(AppError::Forbidden(
                "change your temporary password first: POST /v1/auth/change-password".into(),
            ));
        }
        if !principal.has(P::PERMISSION) {
            return Err(AppError::Forbidden(format!(
                "you don't have the '{}' permission",
                P::PERMISSION.as_str()
            )));
        }
        Ok(Member {
            principal,
            _permission: PhantomData,
        })
    }
}

/// Creates a login session for a company user. Returns (token, expiry).
pub async fn create_user_session(
    db: &PgPool,
    user_id: Uuid,
) -> Result<(String, Timestamp), AppError> {
    let token = generate_token(USER_SESSION_PREFIX);
    let expires_at: Timestamp = sqlx::query_scalar(
        "INSERT INTO user_sessions (token_hash, user_id, expires_at)
         VALUES ($1, $2, now() + make_interval(hours => $3)) RETURNING expires_at",
    )
    .bind(hash_token(&token))
    .bind(user_id)
    .bind(SESSION_HOURS)
    .fetch_one(db)
    .await?;
    Ok((token, expires_at))
}

// ===========================================================================
// STAFF SIDE
// ===========================================================================

#[derive(Debug, Clone)]
pub struct StaffPrincipal {
    pub id: Uuid,
    pub email: String,
    pub name: String,
    pub role: StaffRole,
    pub two_factor_enabled: bool,
    pub must_change_password: bool,
    pub token_hash: String,
}

impl StaffPrincipal {
    /// Account managers may only touch companies assigned to them.
    /// We answer 404 (not 403) for other companies, so they can't even
    /// confirm that a company exists.
    pub async fn ensure_client_access(&self, db: &PgPool, client_id: Uuid) -> Result<(), AppError> {
        if self.role.sees_all_clients() {
            return Ok(());
        }
        let assigned: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM account_manager_clients WHERE staff_id = $1 AND client_id = $2)",
        )
        .bind(self.id)
        .bind(client_id)
        .fetch_one(db)
        .await?;
        if assigned {
            Ok(())
        } else {
            Err(AppError::NotFound("client not found".into()))
        }
    }

    pub fn audit_actor(&self) -> Actor {
        Actor::Staff(self.id)
    }
}

async fn lookup_staff_principal(
    db: &PgPool,
    token: &str,
    token_hash: &str,
) -> Result<Option<StaffPrincipal>, AppError> {
    if !token.starts_with("st_") {
        return Ok(None);
    }
    let row: Option<(Uuid, String, String, String, bool, bool)> = sqlx::query_as(
        "SELECT u.id, u.email, u.name, u.role, u.totp_enabled, u.must_change_password
         FROM staff_sessions s JOIN staff_users u ON u.id = s.staff_id
         WHERE s.token_hash = $1 AND s.expires_at > now() AND u.is_active",
    )
    .bind(token_hash)
    .fetch_optional(db)
    .await?;

    Ok(row.and_then(
        |(id, email, name, role, two_factor_enabled, must_change_password)| {
            Some(StaffPrincipal {
                id,
                email,
                name,
                role: StaffRole::parse(&role)?,
                two_factor_enabled,
                must_change_password,
                token_hash: token_hash.to_string(),
            })
        },
    ))
}

/// Any logged-in staff member.
pub struct StaffSession(pub StaffPrincipal);

impl FromRequestParts<AppState> for StaffSession {
    type Rejection = AppError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let security = &state.security;
        let ip = client_ip(parts, state.config.trust_proxy_headers);
        if !security.failed_auth_limiter.has_tokens(&ip) {
            return Err(AppError::TooManyRequests);
        }
        let Some(token) = bearer_token(parts) else {
            return Err(record_failed_attempt(state, &ip));
        };
        let token_hash = hash_token(&token);

        let principal = match security.staff_cache.get(&token_hash) {
            Some(cached) => Some(cached),
            None => {
                let found = lookup_staff_principal(&state.db, &token, &token_hash).await?;
                if let Some(principal) = &found {
                    security
                        .staff_cache
                        .insert(token_hash.clone(), principal.clone());
                }
                found
            }
        };
        match principal {
            Some(principal) => Ok(StaffSession(principal)),
            None => Err(record_failed_attempt(state, &ip)),
        }
    }
}

/// A logged-in staff member who HAS permission `P`.
pub struct Staff<P> {
    principal: StaffPrincipal,
    _permission: PhantomData<fn() -> P>,
}

impl<P> Deref for Staff<P> {
    type Target = StaffPrincipal;
    fn deref(&self) -> &StaffPrincipal {
        &self.principal
    }
}

impl<P: StaffPermissionMarker> FromRequestParts<AppState> for Staff<P> {
    type Rejection = AppError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let StaffSession(principal) = StaffSession::from_request_parts(parts, state).await?;
        // Until these are done, staff can only log in, set up 2FA and change their password.
        if principal.must_change_password {
            return Err(AppError::Forbidden(
                "change your temporary password first: POST /admin/auth/change-password".into(),
            ));
        }
        if state.config.require_staff_2fa && !principal.two_factor_enabled {
            return Err(AppError::Forbidden(
                "set up two-factor login first: POST /admin/auth/2fa/setup".into(),
            ));
        }
        if !principal.role.allows(P::PERMISSION) {
            return Err(AppError::Forbidden(
                "your role doesn't allow this action".into(),
            ));
        }
        Ok(Staff {
            principal,
            _permission: PhantomData,
        })
    }
}

/// Creates a login session for a staff member. Returns (token, expiry).
pub async fn create_staff_session(
    db: &PgPool,
    staff_id: Uuid,
) -> Result<(String, Timestamp), AppError> {
    let token = generate_token(STAFF_SESSION_PREFIX);
    let expires_at: Timestamp = sqlx::query_scalar(
        "INSERT INTO staff_sessions (token_hash, staff_id, expires_at)
         VALUES ($1, $2, now() + make_interval(hours => $3)) RETURNING expires_at",
    )
    .bind(hash_token(&token))
    .bind(staff_id)
    .bind(SESSION_HOURS)
    .fetch_one(db)
    .await?;
    Ok((token, expires_at))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn principal(actor: ClientActor) -> ClientPrincipal {
        ClientPrincipal {
            client_id: Uuid::new_v4(),
            client_name: "A".into(),
            sender_id: None,
            client_active: true,
            actor,
            token_hash: String::new(),
        }
    }

    #[test]
    fn constant_time_compare_works() {
        assert!(constant_time_eq(b"secret", b"secret"));
        assert!(!constant_time_eq(b"secret", b"secreT"));
        assert!(!constant_time_eq(b"secret", b"secret2"));
    }

    #[test]
    fn tokens() {
        let t = generate_token("sk");
        assert!(t.starts_with("sk_"));
        assert_eq!(t.len(), 67);
        assert_ne!(generate_token("sk"), generate_token("sk"));
        assert_eq!(hash_token("x"), hash_token("x"));
        assert_eq!(hash_token("x").len(), 64);
    }

    #[test]
    fn api_key_scopes_are_enforced() {
        let key = principal(ClientActor::ApiKey {
            id: Uuid::new_v4(),
            // Even if UsersManage somehow got into the database, it's ignored.
            scopes: vec![ClientPermission::SmsSend, ClientPermission::UsersManage],
        });
        assert!(key.has(ClientPermission::SmsSend));
        assert!(!key.has(ClientPermission::EmailSend));
        assert!(!key.has(ClientPermission::UsersManage));
    }

    #[test]
    fn user_permissions_come_from_role() {
        let viewer = principal(ClientActor::User {
            id: Uuid::new_v4(),
            role: ClientRole::Viewer,
            is_active: true,
            must_change_password: false,
        });
        assert!(viewer.has(ClientPermission::BatchesRead));
        assert!(!viewer.has(ClientPermission::SmsSend));
    }
}
