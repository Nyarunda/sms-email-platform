//! Encrypting secrets we must be able to read back (two-factor secrets).
//!
//! Passwords are HASHED (one-way): we never need them back. A 2FA secret is
//! different: we need it at every login to compute the expected code. So it
//! is ENCRYPTED with a key that lives outside the database
//! (SECRETS_ENCRYPTION_KEY). Someone who steals a database backup gets only
//! unreadable bytes.
//!
//! Algorithm: AES-256-GCM (authenticated encryption, from the audited
//! `aes-gcm` crate). A fresh random 96-bit nonce for every encryption.
//!
//! "Context" binding: each value is encrypted together with a label (the
//! staff member's id). Copying one person's encrypted secret onto another
//! person's row makes decryption FAIL instead of silently working.
//!
//! KEY ROTATION (changing the key without locking anyone out):
//!   1. Put the old key in SECRETS_ENCRYPTION_KEY_PREVIOUS and a new one in
//!      SECRETS_ENCRYPTION_KEY. Restart.
//!   2. New values use the new key. Old values still decrypt with the old
//!      key, and are re-encrypted with the new key the next time they're used
//!      (at each staff login).
//!   3. When everyone has logged in once, remove the previous key.
//!
//! Stored format: "v1:" + base64(nonce || ciphertext). The prefix is the
//! FORMAT version, so the algorithm can change later without guessing.

use aes_gcm::aead::{Aead, AeadCore, KeyInit, OsRng, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;

const PREFIX: &str = "v1:";
const NONCE_LEN: usize = 12;

pub struct SecretBox {
    current: Aes256Gcm,
    previous: Vec<Aes256Gcm>,
}

fn cipher_from_hex(hex_key: &str) -> Result<Aes256Gcm, String> {
    let bytes = hex::decode(hex_key.trim())
        .map_err(|_| "encryption keys must be hexadecimal".to_string())?;
    if bytes.len() != 32 {
        return Err(
            "encryption keys must be 64 hex characters (32 bytes): openssl rand -hex 32".into(),
        );
    }
    Aes256Gcm::new_from_slice(&bytes).map_err(|_| "invalid encryption key".to_string())
}

impl SecretBox {
    /// `current` encrypts and decrypts; each of `previous` only decrypts.
    pub fn new(current: &str, previous: &[String]) -> Result<Self, String> {
        Ok(SecretBox {
            current: cipher_from_hex(current)?,
            previous: previous
                .iter()
                .map(|k| cipher_from_hex(k))
                .collect::<Result<_, _>>()?,
        })
    }

    /// One key, no rotation in progress.
    pub fn from_hex_key(hex_key: &str) -> Result<Self, String> {
        Self::new(hex_key, &[])
    }

    pub fn encrypt(&self, plaintext: &str, context: &str) -> Result<String, String> {
        let nonce = Aes256Gcm::generate_nonce(&mut OsRng);
        let ciphertext = self
            .current
            .encrypt(
                &nonce,
                Payload {
                    msg: plaintext.as_bytes(),
                    aad: context.as_bytes(),
                },
            )
            .map_err(|_| "encryption failed".to_string())?;
        let mut combined = nonce.to_vec();
        combined.extend_from_slice(&ciphertext);
        Ok(format!("{PREFIX}{}", BASE64.encode(combined)))
    }

    /// `None` if the value is damaged, was encrypted with an unknown key, or
    /// was encrypted for a different context.
    pub fn decrypt(&self, stored: &str, context: &str) -> Option<String> {
        self.decrypt_with_rotation(stored, context)
            .map(|(plaintext, _)| plaintext)
    }

    /// Like `decrypt`, and also says whether the value was encrypted with an
    /// OLD key (so the caller should re-encrypt and save it).
    pub fn decrypt_with_rotation(&self, stored: &str, context: &str) -> Option<(String, bool)> {
        let combined = BASE64.decode(stored.strip_prefix(PREFIX)?).ok()?;
        if combined.len() <= NONCE_LEN {
            return None;
        }
        let (nonce, ciphertext) = combined.split_at(NONCE_LEN);
        let open = |cipher: &Aes256Gcm| {
            cipher
                .decrypt(
                    Nonce::from_slice(nonce),
                    Payload {
                        msg: ciphertext,
                        aad: context.as_bytes(),
                    },
                )
                .ok()
                .and_then(|bytes| String::from_utf8(bytes).ok())
        };
        if let Some(plaintext) = open(&self.current) {
            return Some((plaintext, false));
        }
        self.previous
            .iter()
            .find_map(open)
            .map(|plaintext| (plaintext, true))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";

    #[test]
    fn round_trip_and_tamper_detection() {
        let secrets = SecretBox::from_hex_key(KEY).unwrap();
        let stored = secrets.encrypt("JBSWY3DPEHPK3PXP", "staff-1").unwrap();
        assert!(stored.starts_with("v1:"));
        assert!(!stored.contains("JBSWY3DPEHPK3PXP"));
        assert_eq!(
            secrets.decrypt(&stored, "staff-1").as_deref(),
            Some("JBSWY3DPEHPK3PXP")
        );

        // Same plaintext twice gives different ciphertexts (fresh nonce).
        assert_ne!(
            stored,
            secrets.encrypt("JBSWY3DPEHPK3PXP", "staff-1").unwrap()
        );
        // Wrong context, wrong key, damaged data: all refused.
        assert_eq!(secrets.decrypt(&stored, "staff-2"), None);
        let other = SecretBox::from_hex_key(&"ab".repeat(32)).unwrap();
        assert_eq!(other.decrypt(&stored, "staff-1"), None);
        let mut damaged = stored.clone();
        damaged.pop();
        damaged.push(if stored.ends_with('A') { 'B' } else { 'A' });
        assert_eq!(secrets.decrypt(&damaged, "staff-1"), None);
        assert_eq!(secrets.decrypt("JBSWY3DPEHPK3PXP", "staff-1"), None);
    }

    #[test]
    fn key_rotation() {
        let old = SecretBox::from_hex_key(KEY).unwrap();
        let stored_with_old = old.encrypt("SECRET", "staff-1").unwrap();

        let new_key = "cd".repeat(32);
        let rotated = SecretBox::new(&new_key, &[KEY.to_string()]).unwrap();
        // Old values still open, and are flagged for re-encryption...
        assert_eq!(
            rotated.decrypt_with_rotation(&stored_with_old, "staff-1"),
            Some(("SECRET".into(), true))
        );
        // ...new values use the new key and need nothing.
        let stored_with_new = rotated.encrypt("SECRET", "staff-1").unwrap();
        assert_eq!(
            rotated.decrypt_with_rotation(&stored_with_new, "staff-1"),
            Some(("SECRET".into(), false))
        );
        // Once the old key is removed, only re-encrypted values open.
        let finished = SecretBox::from_hex_key(&new_key).unwrap();
        assert_eq!(finished.decrypt(&stored_with_old, "staff-1"), None);
        assert_eq!(
            finished.decrypt(&stored_with_new, "staff-1").as_deref(),
            Some("SECRET")
        );
    }

    #[test]
    fn key_validation() {
        assert!(SecretBox::from_hex_key("short").is_err());
        assert!(SecretBox::from_hex_key(&"zz".repeat(32)).is_err());
        assert!(SecretBox::new(KEY, &["bad".into()]).is_err());
        assert!(SecretBox::from_hex_key(KEY).is_ok());
    }
}
