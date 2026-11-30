//! Personalised messages: `Hi {{name}}, your balance is {{balance|0}}.`
//!
//! SYNTAX (deliberately tiny, so customers can't get it wrong):
//!   * `{{key}}`            -> the recipient's value for `key`, or "" if none
//!   * `{{key|fallback}}`   -> the value, or "fallback" if there is none
//!   * Keys: letters, digits, `_`, `-`, `.` (1-50 characters).
//!
//! Where values come from, first match wins:
//!   1. the recipient's contact: `name`, `first_name`, `phone`, `email`, and
//!      every key in the contact's `attributes`
//!   2. the `variables` sent with the request (same for everyone)
//!   3. the fallback written in the placeholder
//!
//! SECURITY: values come from contact lists, i.e. from outside. So:
//!   * in HTML emails every value is HTML-escaped (`<script>` arrives as text)
//!   * in email subjects line breaks are replaced, so a contact's name can't
//!     add extra email headers ("header injection")

use std::collections::HashMap;

const MAX_KEY_LEN: usize = 50;

#[derive(Debug, Clone, PartialEq)]
enum Part {
    Text(String),
    Var {
        key: String,
        fallback: Option<String>,
    },
}

/// A parsed template, ready to render for many recipients quickly.
#[derive(Debug, Clone, PartialEq)]
pub struct Template {
    parts: Vec<Part>,
}

/// How values are made safe for where they're inserted.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Escape {
    /// SMS and plain-text email bodies.
    None,
    /// HTML email bodies.
    Html,
    /// Email subjects: one line, no control characters.
    SingleLine,
}

impl Template {
    /// Checks the syntax. Errors are written for the customer to read.
    pub fn parse(source: &str) -> Result<Template, String> {
        let mut parts = Vec::new();
        let mut rest = source;
        while let Some(start) = rest.find("{{") {
            if start > 0 {
                parts.push(Part::Text(rest[..start].to_string()));
            }
            let after = &rest[start + 2..];
            let end = after
                .find("}}")
                .ok_or_else(|| "a placeholder starts with {{ but never ends with }}".to_string())?;
            let inner = &after[..end];
            let (key, fallback) = match inner.split_once('|') {
                Some((key, fallback)) => (key.trim(), Some(fallback.to_string())),
                None => (inner.trim(), None),
            };
            let valid_key = !key.is_empty()
                && key.len() <= MAX_KEY_LEN
                && key
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'));
            if !valid_key {
                return Err(format!(
                    "\"{{{{{inner}}}}}\" is not a valid placeholder: use letters, digits, _ - . (up to {MAX_KEY_LEN}), like {{{{name}}}} or {{{{name|Customer}}}}"
                ));
            }
            parts.push(Part::Var {
                key: key.to_string(),
                fallback,
            });
            rest = &after[end + 2..];
        }
        if !rest.is_empty() {
            parts.push(Part::Text(rest.to_string()));
        }
        Ok(Template { parts })
    }

    /// True if the text has at least one placeholder.
    pub fn has_placeholders(&self) -> bool {
        self.parts.iter().any(|p| matches!(p, Part::Var { .. }))
    }

    /// Fills in the placeholders. `lookup` returns a recipient's value for a key.
    pub fn render(&self, lookup: &dyn Fn(&str) -> Option<String>, escape: Escape) -> String {
        let mut out = String::new();
        for part in &self.parts {
            match part {
                Part::Text(text) => out.push_str(text),
                Part::Var { key, fallback } => {
                    let value = lookup(key).or_else(|| fallback.clone()).unwrap_or_default();
                    match escape {
                        Escape::None => out.push_str(&value),
                        Escape::Html => out.push_str(&escape_html(&value)),
                        Escape::SingleLine => {
                            out.extend(value.chars().map(|c| if c.is_control() { ' ' } else { c }))
                        }
                    }
                }
            }
        }
        out
    }
}

/// `<b>"Tom" & Jerry</b>` -> `&lt;b&gt;&quot;Tom&quot; &amp; Jerry&lt;/b&gt;`
pub fn escape_html(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

/// The values one recipient brings: their contact fields and attributes.
pub fn contact_values(
    name: &str,
    phone: Option<&str>,
    email: Option<&str>,
    attributes: &serde_json::Value,
) -> HashMap<String, String> {
    let mut values = HashMap::new();
    if let Some(object) = attributes.as_object() {
        for (key, value) in object {
            let text = match value {
                serde_json::Value::String(s) => s.clone(),
                serde_json::Value::Null => continue,
                other => other.to_string(),
            };
            values.insert(key.clone(), text);
        }
    }
    // Built-in fields win over attributes with the same name.
    if !name.is_empty() {
        values.insert("name".into(), name.to_string());
        let first = name.split_whitespace().next().unwrap_or(name);
        values.insert("first_name".into(), first.to_string());
    }
    if let Some(phone) = phone {
        values.insert("phone".into(), phone.to_string());
    }
    if let Some(email) = email {
        values.insert("email".into(), email.to_string());
    }
    values
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lookup_from(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |key| map.get(key).cloned()
    }

    #[test]
    fn renders_values_fallbacks_and_blanks() {
        let t = Template::parse("Hi {{ name }}, you owe {{balance|0}} {{currency}}.").unwrap();
        assert!(t.has_placeholders());
        let filled = t.render(
            &lookup_from(&[("name", "Wanjiku"), ("balance", "1,200")]),
            Escape::None,
        );
        assert_eq!(filled, "Hi Wanjiku, you owe 1,200 .");
        let empty = t.render(&lookup_from(&[]), Escape::None);
        assert_eq!(empty, "Hi , you owe 0 .");
        assert!(!Template::parse("No placeholders here")
            .unwrap()
            .has_placeholders());
    }

    #[test]
    fn rejects_bad_syntax() {
        assert!(Template::parse("Hi {{name").is_err());
        assert!(Template::parse("Hi {{}}").is_err());
        assert!(Template::parse("Hi {{first name}}").is_err());
        assert!(Template::parse("Hi {{<script>}}").is_err());
        assert!(Template::parse("Curly } and { alone are fine").is_ok());
    }

    #[test]
    fn values_are_made_safe_for_html_and_subjects() {
        let t = Template::parse("<p>Hi {{name}}</p>").unwrap();
        let html = t.render(
            &lookup_from(&[("name", "<script>alert(1)</script>")]),
            Escape::Html,
        );
        assert_eq!(html, "<p>Hi &lt;script&gt;alert(1)&lt;/script&gt;</p>");

        let subject = Template::parse("Hello {{name}}").unwrap();
        let line = subject.render(
            &lookup_from(&[("name", "Eve\r\nBcc: everyone@example.com")]),
            Escape::SingleLine,
        );
        assert!(!line.contains('\n') && !line.contains('\r'));
    }

    #[test]
    fn contact_values_include_first_name_and_attributes() {
        let attrs = serde_json::json!({ "balance": 1200, "school": "Moi", "name": "ignored" });
        let v = contact_values("Wanjiku Kamau", Some("+254712345678"), None, &attrs);
        assert_eq!(v["name"], "Wanjiku Kamau");
        assert_eq!(v["first_name"], "Wanjiku");
        assert_eq!(v["balance"], "1200");
        assert_eq!(v["school"], "Moi");
        assert_eq!(v["phone"], "+254712345678");
        assert!(!v.contains_key("email"));
    }
}
