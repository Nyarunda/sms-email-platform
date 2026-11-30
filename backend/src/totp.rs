//! Two-factor login codes (TOTP, RFC 6238) — the 6-digit codes that
//! Google Authenticator, Microsoft Authenticator, 1Password etc. show.
//!
//! HOW IT WORKS
//!   1. We create a random SECRET and show it to the staff member once (as a
//!      QR code / `otpauth://` link). Their phone app stores it.
//!   2. Every 30 seconds, both sides compute HMAC-SHA1(secret, time-step) and
//!      turn it into 6 digits. Same secret + same time = same code.
//!   3. At login, the code they type must match ours. A stolen password alone
//!      is no longer enough.
//!
//! Protections here:
//!   * we accept the previous, current and next 30-second step (phone clocks drift)
//!   * a code is accepted only for a step LATER than the last one used, so a
//!     code someone saw over your shoulder can't be used again

use hmac::{Hmac, Mac};
use sha1::Sha1;

pub const DIGITS: u32 = 6;
pub const PERIOD_SECONDS: u64 = 30;
/// How many steps either side of "now" we accept (1 = ±30 seconds).
pub const ALLOWED_DRIFT_STEPS: i64 = 1;

/// The one place that does the cryptography (from the audited `hmac` and `sha1` crates).
fn hmac_sha1(key: &[u8], message: &[u8]) -> [u8; 20] {
    let mut mac = Hmac::<Sha1>::new_from_slice(key).expect("HMAC accepts keys of any length");
    mac.update(message);
    mac.finalize().into_bytes().into()
}

/// The code for one 30-second step (RFC 4226 "dynamic truncation").
pub fn code_at_step(secret: &[u8], step: u64, digits: u32) -> u32 {
    let hash = hmac_sha1(secret, &step.to_be_bytes());
    // The last 4 bits pick where in the hash to read 4 bytes from.
    let offset = (hash[19] & 0x0f) as usize;
    let number = u32::from_be_bytes([
        hash[offset] & 0x7f,
        hash[offset + 1],
        hash[offset + 2],
        hash[offset + 3],
    ]);
    number % 10u32.pow(digits)
}

/// Checks a typed code. Returns the matched time step (to save as "last used")
/// or `None` if the code is wrong, too old, or already used.
pub fn verify(
    secret_base32: &str,
    typed: &str,
    unix_time: u64,
    last_used_step: i64,
) -> Option<i64> {
    let typed = typed.trim().replace(' ', "");
    if typed.len() != DIGITS as usize || !typed.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let typed: u32 = typed.parse().ok()?;
    let secret = base32_decode(secret_base32)?;
    let now_step = (unix_time / PERIOD_SECONDS) as i64;

    (-ALLOWED_DRIFT_STEPS..=ALLOWED_DRIFT_STEPS)
        .map(|drift| now_step + drift)
        .filter(|step| *step > last_used_step && *step >= 0)
        .find(|step| code_at_step(&secret, *step as u64, DIGITS) == typed)
}

/// A new random 160-bit secret, base32-encoded (what authenticator apps expect).
/// UUIDv4 bytes come from the operating system's secure random generator.
pub fn generate_secret() -> String {
    let a = uuid::Uuid::new_v4();
    let b = uuid::Uuid::new_v4();
    let mut bytes = Vec::with_capacity(20);
    bytes.extend_from_slice(a.as_bytes());
    bytes.extend_from_slice(&b.as_bytes()[..4]);
    base32_encode(&bytes)
}

/// The link an authenticator app understands (show it as a QR code).
pub fn otpauth_uri(issuer: &str, account: &str, secret_base32: &str) -> String {
    let issuer_enc = percent_encode(issuer);
    format!(
        "otpauth://totp/{issuer_enc}:{}?secret={secret_base32}&issuer={issuer_enc}&algorithm=SHA1&digits={DIGITS}&period={PERIOD_SECONDS}",
        percent_encode(account)
    )
}

// ---------------------------------------------------------------------------
// Small helpers: base32 (RFC 4648, no padding) and URL encoding
// ---------------------------------------------------------------------------

const BASE32_ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

pub fn base32_encode(data: &[u8]) -> String {
    let mut out = String::new();
    let mut buffer: u32 = 0;
    let mut bits = 0;
    for &byte in data {
        buffer = (buffer << 8) | byte as u32;
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(BASE32_ALPHABET[((buffer >> bits) & 31) as usize] as char);
        }
    }
    if bits > 0 {
        out.push(BASE32_ALPHABET[((buffer << (5 - bits)) & 31) as usize] as char);
    }
    out
}

pub fn base32_decode(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut buffer: u32 = 0;
    let mut bits = 0;
    for c in text.chars().filter(|c| *c != '=' && !c.is_whitespace()) {
        let value = BASE32_ALPHABET
            .iter()
            .position(|&a| a as char == c.to_ascii_uppercase())? as u32;
        buffer = (buffer << 5) | value;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push(((buffer >> bits) & 0xff) as u8);
        }
    }
    Some(out)
}

fn percent_encode(text: &str) -> String {
    text.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'@' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Official test values from RFC 6238, Appendix B (SHA-1, 8 digits).
    #[test]
    fn rfc6238_test_vectors() {
        let secret = b"12345678901234567890";
        for (time, expected) in [
            (59u64, 94287082u32),
            (1111111109, 7081804),
            (1111111111, 14050471),
            (1234567890, 89005924),
            (2000000000, 69279037),
            (20000000000, 65353130),
        ] {
            assert_eq!(code_at_step(secret, time / 30, 8), expected, "time {time}");
        }
    }

    #[test]
    fn verify_accepts_drift_and_blocks_replay() {
        let secret_b32 = base32_encode(b"12345678901234567890");
        let time = 1_111_111_111u64;
        let step = (time / 30) as i64;
        let code = format!(
            "{:06}",
            code_at_step(b"12345678901234567890", step as u64, 6)
        );

        assert_eq!(verify(&secret_b32, &code, time, 0), Some(step));
        assert_eq!(
            verify(&secret_b32, &code, time + 30, 0),
            Some(step),
            "previous step still ok"
        );
        assert_eq!(verify(&secret_b32, &code, time + 90, 0), None, "too old");
        assert_eq!(verify(&secret_b32, &code, time, step), None, "already used");
        assert_eq!(verify(&secret_b32, "12345", time, 0), None);
        assert_eq!(verify(&secret_b32, "abcdef", time, 0), None);
    }

    #[test]
    fn base32_round_trip() {
        // RFC 4648 test vectors (without padding).
        assert_eq!(base32_encode(b"foobar"), "MZXW6YTBOI");
        assert_eq!(base32_encode(b"f"), "MY");
        assert_eq!(base32_decode("MZXW6YTBOI").unwrap(), b"foobar");
        assert_eq!(base32_decode("mzxw6ytboi").unwrap(), b"foobar");
        assert!(base32_decode("not base32!").is_none());
        assert_eq!(generate_secret().len(), 32);
    }

    #[test]
    fn uri_format() {
        let uri = otpauth_uri("Stemic", "jane@stemic.co.ke", "ABC");
        assert_eq!(
            uri,
            "otpauth://totp/Stemic:jane@stemic.co.ke?secret=ABC&issuer=Stemic&algorithm=SHA1&digits=6&period=30"
        );
    }
}
