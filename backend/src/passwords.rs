//! Password hashing for people who log in (staff and company users).
//!
//! WHY ARGON2?
//! Human passwords are short and guessable. If the database ever leaked, a
//! fast hash (like SHA-256) would let attackers try billions of guesses per
//! second. Argon2id is DELIBERATELY slow and memory-hungry, so each guess costs
//! real time and RAM. It's the current recommendation from OWASP.
//!
//! Because hashing takes ~50 ms of CPU on purpose, we run it on a separate
//! "blocking" thread so it doesn't freeze the async server for other requests.

use std::sync::OnceLock;

use argon2::password_hash::rand_core::OsRng;
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::Argon2;

use crate::error::AppError;

pub const MIN_PASSWORD_LENGTH: usize = 12;
pub const MAX_PASSWORD_LENGTH: usize = 128;

/// Checks a NEW password meets our rules. Length matters far more than
/// symbols, so we require 12+ characters and keep the rules simple.
pub fn validate_new_password(password: &str, email: &str) -> Result<(), AppError> {
    let length = password.chars().count();
    if length < MIN_PASSWORD_LENGTH {
        return Err(AppError::BadRequest(format!(
            "password must be at least {MIN_PASSWORD_LENGTH} characters"
        )));
    }
    if length > MAX_PASSWORD_LENGTH {
        return Err(AppError::BadRequest(format!(
            "password must be at most {MAX_PASSWORD_LENGTH} characters"
        )));
    }
    if password.eq_ignore_ascii_case(email) {
        return Err(AppError::BadRequest(
            "password must not be your email address".into(),
        ));
    }
    let first = password.chars().next().unwrap_or(' ');
    if password.chars().all(|c| c == first) {
        return Err(AppError::BadRequest("password is too simple".into()));
    }
    Ok(())
}

/// Hashes a password. The result contains the algorithm, settings and a
/// random "salt", so two users with the same password get different hashes.
pub async fn hash_password(password: String) -> Result<String, AppError> {
    tokio::task::spawn_blocking(move || {
        let salt = SaltString::generate(&mut OsRng);
        Argon2::default()
            .hash_password(password.as_bytes(), &salt)
            .map(|hash| hash.to_string())
            .map_err(|err| AppError::Internal(format!("password hashing failed: {err}")))
    })
    .await
    .map_err(|err| AppError::Internal(format!("hashing task failed: {err}")))?
}

/// Checks a password against a stored hash.
pub async fn verify_password(password: String, stored_hash: String) -> bool {
    tokio::task::spawn_blocking(move || {
        PasswordHash::new(&stored_hash)
            .map(|parsed| {
                Argon2::default()
                    .verify_password(password.as_bytes(), &parsed)
                    .is_ok()
            })
            .unwrap_or(false)
    })
    .await
    .unwrap_or(false)
}

/// A real hash of a random password, used when someone logs in with an email
/// that doesn't exist. We still run a full verification against it so the
/// response takes the same time either way. Otherwise attackers could
/// measure response times to discover which emails have accounts.
pub async fn dummy_hash() -> String {
    static DUMMY: OnceLock<String> = OnceLock::new();
    if let Some(hash) = DUMMY.get() {
        return hash.clone();
    }
    let hash = hash_password(uuid::Uuid::new_v4().to_string())
        .await
        .unwrap_or_default();
    DUMMY.get_or_init(|| hash).clone()
}

/// A random temporary password for new accounts (shown once).
pub fn generate_temporary_password() -> String {
    let raw = uuid::Uuid::new_v4().simple().to_string();
    format!("Tmp-{}", &raw[..20])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn password_rules() {
        assert!(validate_new_password("short", "a@b.com").is_err());
        assert!(validate_new_password("aaaaaaaaaaaaaaaa", "a@b.com").is_err());
        assert!(validate_new_password("jane@example.com", "jane@example.com").is_err());
        assert!(validate_new_password(&"x".repeat(129), "a@b.com").is_err());
        assert!(validate_new_password("correct horse battery", "a@b.com").is_ok());
    }

    #[tokio::test]
    async fn hash_and_verify() {
        let hash = hash_password("correct horse battery".into()).await.unwrap();
        assert!(hash.starts_with("$argon2id$"));
        assert!(verify_password("correct horse battery".into(), hash.clone()).await);
        assert!(!verify_password("wrong password!!".into(), hash).await);
        assert!(!verify_password("anything".into(), "not-a-hash".into()).await);
    }
}
