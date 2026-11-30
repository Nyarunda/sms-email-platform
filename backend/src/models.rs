//! Shared types used across the app.

use serde::{Deserialize, Serialize};

/// The two kinds of message we sell.
///
/// An `enum` is a type that can be exactly one of a fixed list of values.
/// Using an enum instead of plain text like "sms" means the compiler stops
/// typos such as "smss" before the program ever runs.
///
/// `#[serde(rename_all = "lowercase")]` means in JSON it appears as "sms" / "email".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Channel {
    Sms,
    Email,
    /// Template messages through the WhatsApp Business (Cloud) API.
    Whatsapp,
}

impl Channel {
    /// The text we store in the database `channel` columns.
    pub fn as_str(self) -> &'static str {
        match self {
            Channel::Sms => "sms",
            Channel::Email => "email",
            Channel::Whatsapp => "whatsapp",
        }
    }

    // The functions below return COLUMN NAMES for this channel.
    //
    // We put these names into SQL with `format!`. That's only safe because
    // the names are fixed text written by us (`&'static str`), never anything
    // a user typed. NEVER put user input into SQL with `format!` — always use
    // `.bind(...)` for user values. Otherwise you get "SQL injection" attacks.

    /// The opposite of `as_str`: "sms" -> Channel::Sms.
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "sms" => Some(Channel::Sms),
            "email" => Some(Channel::Email),
            "whatsapp" => Some(Channel::Whatsapp),
            _ => None,
        }
    }

    pub fn credits_column(self) -> &'static str {
        match self {
            Channel::Sms => "sms_credits",
            Channel::Email => "email_credits",
            Channel::Whatsapp => "whatsapp_credits",
        }
    }

    pub fn alert_level_column(self) -> &'static str {
        match self {
            Channel::Sms => "sms_alert_level",
            Channel::Email => "email_alert_level",
            Channel::Whatsapp => "whatsapp_alert_level",
        }
    }

    pub fn warning_column(self) -> &'static str {
        match self {
            Channel::Sms => "sms_warning_at",
            Channel::Email => "email_warning_at",
            Channel::Whatsapp => "whatsapp_warning_at",
        }
    }
}
