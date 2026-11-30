//! How many credits does one SMS cost?
//!
//! SMS networks don't send messages of any length. They send "segments":
//!
//!   * Plain text (the GSM-7 alphabet: English letters, digits, common symbols)
//!       - fits 160 characters in ONE segment
//!       - longer messages are split into parts of 153 characters each
//!         (7 characters per part are used to glue the parts back together)
//!
//!   * Text with ANY other character (emoji 😀, Arabic, Chinese, curly quotes “ ”)
//!       - the whole message switches to "Unicode" (UCS-2)
//!       - fits only 70 characters in one segment, 67 per part when split
//!
//! Providers charge per segment, so we charge 1 credit per segment per recipient.
//! Example: a 200-character plain message to 100 people = 2 segments x 100 = 200 credits.

/// Characters that cost 1 unit in GSM-7.
const GSM_BASIC: &str = "@£$¥èéùìòÇ\nØø\rÅåΔ_ΦΓΛΩΠΨΣΘΞÆæßÉ !\"#¤%&'()*+,-./0123456789:;<=>?\
¡ABCDEFGHIJKLMNOPQRSTUVWXYZÄÖÑÜ§¿abcdefghijklmnopqrstuvwxyzäöñüà";

/// Characters that are allowed in GSM-7 but cost 2 units (an escape code + the char).
const GSM_EXTENDED: &str = "^{}\\[~]|€\u{000C}";

/// Returns how many segments (= credits per recipient) this text needs.
pub fn sms_segments(text: &str) -> i64 {
    let (length, single_limit, part_limit) = match gsm_length(text) {
        Some(units) => (units, 160, 153),
        // Not pure GSM: count UTF-16 units (an emoji counts as 2).
        None => (text.encode_utf16().count(), 70, 67),
    };

    if length <= single_limit {
        1
    } else {
        // Round UP: 154 chars / 153 per part = 2 parts, not 1.
        length.div_ceil(part_limit) as i64
    }
}

/// If every character is GSM-7, returns the length in GSM units. Otherwise `None`.
fn gsm_length(text: &str) -> Option<usize> {
    let mut units = 0;
    for ch in text.chars() {
        if GSM_BASIC.contains(ch) {
            units += 1;
        } else if GSM_EXTENDED.contains(ch) {
            units += 2;
        } else {
            return None;
        }
    }
    Some(units)
}

// Tests: run them with `cargo test`.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_plain_text_is_one_segment() {
        assert_eq!(sms_segments("Hello! Your order #123 has shipped."), 1);
        assert_eq!(sms_segments(&"a".repeat(160)), 1);
    }

    #[test]
    fn long_plain_text_is_split_into_153_char_parts() {
        assert_eq!(sms_segments(&"a".repeat(161)), 2);
        assert_eq!(sms_segments(&"a".repeat(306)), 2);
        assert_eq!(sms_segments(&"a".repeat(307)), 3);
    }

    #[test]
    fn extended_characters_count_double() {
        // 159 'a' + '€' (2 units) = 161 units -> 2 segments
        let text = format!("{}€", "a".repeat(159));
        assert_eq!(sms_segments(&text), 2);
    }

    #[test]
    fn emoji_switches_to_unicode_limits() {
        assert_eq!(sms_segments("Hi 😀"), 1);
        // 70 UTF-16 units fits; 71 doesn't.
        assert_eq!(sms_segments(&"ü".repeat(70)), 1); // ü is GSM -> still 1
        assert_eq!(sms_segments(&format!("{}😀", "a".repeat(68))), 1); // 68 + 2 = 70
        assert_eq!(sms_segments(&format!("{}😀", "a".repeat(69))), 2); // 69 + 2 = 71
    }
}
