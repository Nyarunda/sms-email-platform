//! Checking user input BEFORE we spend money on it.
//!
//! Rule of thumb: never trust input from outside. A typo in a phone number
//! still costs us money at the SMS provider, so we reject it early.

use std::collections::HashSet;

/// Cleans a phone number and returns it in international (E.164) format.
///
/// Accepts:  "+44 7700 900123", "+1 (415) 555-0123"
/// Returns:  Some("+447700900123"), Some("+14155550123")
/// Kenyan numbers may also be typed the local way, as most customers do:
///           "0712 345 678", "0110345678", "254712345678" -> "+254712345678"
/// Rejects:  "0612345678" (no country code, not a Kenyan mobile), "+12"
///           (too short), "hello"
pub fn normalize_phone(raw: &str) -> Option<String> {
    // Remove spaces, dashes and brackets people often type.
    let cleaned: String = raw
        .chars()
        .filter(|c| !matches!(c, ' ' | '-' | '(' | ')' | '.'))
        .collect();

    let kenyan;
    let digits = match cleaned.strip_prefix('+') {
        Some(digits) => digits,
        None => {
            kenyan = kenyan_mobile(&cleaned)?;
            kenyan.as_str()
        }
    };

    let right_length = (8..=15).contains(&digits.len());
    let only_digits = digits.chars().all(|c| c.is_ascii_digit());
    let no_leading_zero = !digits.starts_with('0'); // country codes never start with 0

    if right_length && only_digits && no_leading_zero {
        Some(format!("+{digits}"))
    } else {
        None
    }
}

/// "07XXXXXXXX" / "01XXXXXXXX" (local) or "2547XXXXXXXX" / "2541XXXXXXXX"
/// (no plus) -> "2547XXXXXXXX". Only Kenyan mobile ranges, so a local number
/// from anywhere else is still refused rather than guessed.
fn kenyan_mobile(digits: &str) -> Option<String> {
    let local = match (
        digits.len(),
        digits.strip_prefix('0'),
        digits.strip_prefix("254"),
    ) {
        (10, Some(rest), _) | (12, _, Some(rest)) => rest,
        _ => return None,
    };
    let mobile = (local.starts_with('7') || local.starts_with('1'))
        && local.chars().all(|c| c.is_ascii_digit());
    mobile.then(|| format!("254{local}"))
}

/// A simple email check. It won't catch every bad address (only sending can
/// prove that), but it catches typos like "john.gmail.com" or "john@".
pub fn normalize_email(raw: &str) -> Option<String> {
    let email = raw.trim().to_lowercase();
    let (local, domain) = email.split_once('@')?;

    let ok = !local.is_empty()
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
        && !domain.contains('@')
        && !email.contains(char::is_whitespace)
        && email.len() <= 254;

    if ok {
        Some(email)
    } else {
        None
    }
}

/// Removes duplicates but keeps the original order.
/// Stops a client being charged twice for the same recipient by accident.
/// Works for any type that can be compared and copied (texts, ids...).
pub fn dedupe<T: Eq + std::hash::Hash + Clone>(items: Vec<T>) -> Vec<T> {
    let mut seen = HashSet::new();
    items
        .into_iter()
        .filter(|item| seen.insert(item.clone()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phones() {
        assert_eq!(
            normalize_phone("+44 7700 900123").as_deref(),
            Some("+447700900123")
        );
        assert_eq!(
            normalize_phone("+1 (415) 555-0123").as_deref(),
            Some("+14155550123")
        );
        // Kenyan numbers typed the local way.
        for local in ["0712345678", "0712 345 678", "254712345678", "0712-345-678"] {
            assert_eq!(
                normalize_phone(local).as_deref(),
                Some("+254712345678"),
                "{local}"
            );
        }
        assert_eq!(
            normalize_phone("0110345678").as_deref(),
            Some("+254110345678")
        );
        // Not a Kenyan mobile, and no country code: refused, not guessed.
        assert_eq!(normalize_phone("0612345678"), None);
        assert_eq!(normalize_phone("071234567"), None);
        assert_eq!(normalize_phone("447700900123"), None);
        assert_eq!(normalize_phone("2546123456789"), None);
        assert_eq!(normalize_phone("+12"), None);
        assert_eq!(normalize_phone("+0123456789"), None);
        assert_eq!(normalize_phone("+44abc900123"), None);
    }

    #[test]
    fn emails() {
        assert_eq!(
            normalize_email(" Jane@Example.com ").as_deref(),
            Some("jane@example.com")
        );
        assert_eq!(normalize_email("jane.example.com"), None);
        assert_eq!(normalize_email("jane@"), None);
        assert_eq!(normalize_email("@example.com"), None);
        assert_eq!(normalize_email("jane@example"), None);
    }

    #[test]
    fn dedupe_keeps_order() {
        let input = vec!["b".to_string(), "a".to_string(), "b".to_string()];
        assert_eq!(dedupe(input), vec!["b".to_string(), "a".to_string()]);
    }
}
