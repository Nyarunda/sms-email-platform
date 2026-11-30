//! One timestamp type for the whole app.
//!
//! WHY THIS EXISTS: we used the `chrono` crate for dates, but chrono is no
//! longer maintained (RUSTSEC-2026-0543), so we moved to the `time` crate.
//! `time` is excellent, but by default it turns dates into JSON in its own
//! format, not the RFC 3339 format ("2026-11-29T18:19:00.123456Z") that every
//! API client of ours already receives. Changing that silently would break
//! customers' code.
//!
//! So every timestamp goes through this small wrapper. It:
//!   * reads and writes PostgreSQL `TIMESTAMPTZ` columns exactly like the
//!     inner type (`#[sqlx(transparent)]`), and
//!   * always turns into RFC 3339 text in JSON, with "Z" for UTC.
//!
//! Using `Timestamp` instead of `OffsetDateTime` in a struct is all it takes.

use serde::{Serialize, Serializer};
use time::format_description::well_known::Rfc3339;
use time::{OffsetDateTime, UtcOffset};

/// A moment in time, in UTC, that serializes as RFC 3339.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, sqlx::Type)]
#[sqlx(transparent)]
pub struct Timestamp(pub OffsetDateTime);

impl Timestamp {
    pub fn now() -> Self {
        Timestamp(OffsetDateTime::now_utc())
    }

    /// Reads RFC 3339 text like "2026-12-01T08:00:00+03:00". `None` if invalid.
    pub fn parse_rfc3339(text: &str) -> Option<Self> {
        OffsetDateTime::parse(text.trim(), &Rfc3339)
            .ok()
            .map(Timestamp)
    }

    /// RFC 3339 text, e.g. "2026-11-29T18:19:00.123456Z".
    pub fn to_rfc3339(&self) -> String {
        self.0
            .to_offset(UtcOffset::UTC)
            .format(&Rfc3339)
            // Only fails for years outside 0000-9999, which PostgreSQL
            // timestamps from this app never reach.
            .unwrap_or_else(|_| self.0.unix_timestamp().to_string())
    }
}

impl Serialize for Timestamp {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_rfc3339())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serializes_as_rfc3339_utc() {
        // 2026-11-29 18:19:00.123456 UTC
        let t = Timestamp(
            OffsetDateTime::from_unix_timestamp_nanos(1_795_976_340_123_456_000).unwrap(),
        );
        let json = serde_json::to_string(&t).unwrap();
        assert_eq!(json, "\"2026-11-29T18:19:00.123456Z\"");

        // A time with another offset is shown in UTC.
        let nairobi = t.0.to_offset(UtcOffset::from_hms(3, 0, 0).unwrap());
        assert_eq!(
            Timestamp(nairobi).to_rfc3339(),
            "2026-11-29T18:19:00.123456Z"
        );

        // And reads back, whatever the offset.
        let parsed = Timestamp::parse_rfc3339("2026-11-29T21:19:00.123456+03:00").unwrap();
        assert_eq!(parsed, t);
        assert_eq!(Timestamp::parse_rfc3339("29/11/2026"), None);

        // Options serialize as the string or null.
        let none: Option<Timestamp> = None;
        assert_eq!(serde_json::to_string(&none).unwrap(), "null");
    }
}
