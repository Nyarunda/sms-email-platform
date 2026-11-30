//! Just enough MIME to turn an email from a mail library (Nodemailer,
//! PHPMailer, Laravel, Django, Rails, WordPress...) into what we send:
//! From, Subject, a plain-text body and an optional HTML body.
//!
//! Handles: folded headers, encoded-word subjects (=?UTF-8?B?..?= and ?Q?),
//! multipart/alternative, mixed and related (nested), quoted-printable,
//! base64, 7bit/8bit, and UTF-8 / Latin-1 / ASCII text.
//!
//! Attachments are REFUSED rather than dropped: the platform can't send them,
//! and silently removing someone's invoice PDF would be worse than an error.

use base64::Engine;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Email {
    pub from: Option<String>,
    pub subject: String,
    pub text: Option<String>,
    pub html: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MimeError {
    Attachment,
    Malformed(&'static str),
    UnsupportedCharset(String),
}

impl std::fmt::Display for MimeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MimeError::Attachment => write!(f, "attachments are not supported"),
            MimeError::Malformed(why) => write!(f, "malformed message: {why}"),
            MimeError::UnsupportedCharset(c) => write!(f, "unsupported charset {c}"),
        }
    }
}

/// Headers in order, names lower-cased, folded lines joined.
fn split_headers(raw: &str) -> (Vec<(String, String)>, &str) {
    let (head, body) = match raw.find("\r\n\r\n") {
        Some(i) => (&raw[..i], &raw[i + 4..]),
        None => match raw.find("\n\n") {
            Some(i) => (&raw[..i], &raw[i + 2..]),
            None => (raw, ""),
        },
    };
    let mut headers: Vec<(String, String)> = Vec::new();
    for line in head.lines() {
        if line.starts_with([' ', '\t']) {
            if let Some(last) = headers.last_mut() {
                last.1.push(' ');
                last.1.push_str(line.trim());
            }
        } else if let Some((name, value)) = line.split_once(':') {
            headers.push((name.trim().to_ascii_lowercase(), value.trim().to_string()));
        }
    }
    (headers, body)
}

fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(n, _)| n == name)
        .map(|(_, v)| v.as_str())
}

/// `text/plain; charset="utf-8"` -> ("text/plain", {charset: utf-8}).
fn parse_content_type(value: &str) -> (String, Vec<(String, String)>) {
    let mut parts = value.split(';');
    let kind = parts.next().unwrap_or("").trim().to_ascii_lowercase();
    let params = parts
        .filter_map(|p| p.split_once('='))
        .map(|(k, v)| {
            (
                k.trim().to_ascii_lowercase(),
                v.trim().trim_matches('"').to_string(),
            )
        })
        .collect();
    (kind, params)
}

fn param<'a>(params: &'a [(String, String)], name: &str) -> Option<&'a str> {
    params
        .iter()
        .find(|(n, _)| n == name)
        .map(|(_, v)| v.as_str())
}

fn decode_quoted_printable(input: &str) -> Vec<u8> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'=' if bytes.get(i + 1) == Some(&b'\r') && bytes.get(i + 2) == Some(&b'\n') => i += 3,
            b'=' if bytes.get(i + 1) == Some(&b'\n') => i += 2,
            b'=' => {
                let hex = bytes
                    .get(i + 1..i + 3)
                    .and_then(|h| std::str::from_utf8(h).ok());
                match hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                    Some(b) => {
                        out.push(b);
                        i += 3;
                    }
                    None => {
                        out.push(b'=');
                        i += 1;
                    }
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    out
}

fn to_text(bytes: Vec<u8>, charset: &str) -> Result<String, MimeError> {
    match charset.to_ascii_lowercase().as_str() {
        "" | "utf-8" | "utf8" | "us-ascii" | "ascii" => Ok(String::from_utf8(bytes)
            .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())),
        "iso-8859-1" | "latin1" | "windows-1252" => Ok(bytes.into_iter().map(char::from).collect()),
        other => Err(MimeError::UnsupportedCharset(other.to_string())),
    }
}

fn decode_body(body: &str, encoding: &str) -> Result<Vec<u8>, MimeError> {
    match encoding.to_ascii_lowercase().as_str() {
        "" | "7bit" | "8bit" | "binary" => Ok(body.as_bytes().to_vec()),
        "quoted-printable" => Ok(decode_quoted_printable(body)),
        "base64" => {
            let compact: String = body.chars().filter(|c| !c.is_whitespace()).collect();
            base64::engine::general_purpose::STANDARD
                .decode(compact)
                .map_err(|_| MimeError::Malformed("bad base64"))
        }
        _ => Err(MimeError::Malformed("unknown transfer encoding")),
    }
}

/// `=?UTF-8?B?SGk=?= there` -> "Hi there".
pub fn decode_words(value: &str) -> String {
    let mut out = String::new();
    let mut rest = value;
    let mut last_was_word = false;
    while let Some(start) = rest.find("=?") {
        let before = &rest[..start];
        // Whitespace between two encoded words is dropped (RFC 2047).
        if !(last_was_word && before.trim().is_empty()) {
            out.push_str(before);
        }
        let candidate = &rest[start + 2..];
        let decoded = (|| {
            let (charset, after) = candidate.split_once('?')?;
            let (kind, after) = after.split_once('?')?;
            let end = after.find("?=")?;
            let data = &after[..end];
            let bytes = match kind {
                "B" | "b" => base64::engine::general_purpose::STANDARD
                    .decode(data)
                    .ok()?,
                "Q" | "q" => decode_quoted_printable(&data.replace('_', " ")),
                _ => return None,
            };
            let text = to_text(bytes, charset.split('*').next().unwrap_or("")).ok()?;
            Some((text, start + 2 + charset.len() + kind.len() + 2 + end + 2))
        })();
        match decoded {
            Some((text, consumed)) => {
                out.push_str(&text);
                rest = &rest[consumed..];
                last_was_word = true;
            }
            None => {
                out.push_str("=?");
                rest = &rest[start + 2..];
                last_was_word = false;
            }
        }
    }
    out.push_str(rest);
    out
}

/// `"Acme" <billing@acme.co.ke>` -> billing@acme.co.ke
pub fn address_of(value: &str) -> Option<String> {
    let value = value.trim();
    let address = match (value.rfind('<'), value.rfind('>')) {
        (Some(open), Some(close)) if close > open => &value[open + 1..close],
        _ => value,
    };
    let address = address.trim();
    (address.contains('@') && !address.contains(char::is_whitespace)).then(|| address.to_string())
}

/// Collects text and HTML parts, refusing attachments. `depth` stops
/// pathological nesting.
fn walk(raw: &str, email: &mut Email, depth: u8) -> Result<(), MimeError> {
    if depth > 5 {
        return Err(MimeError::Malformed("too deeply nested"));
    }
    let (headers, body) = split_headers(raw);
    let (kind, params) =
        parse_content_type(header(&headers, "content-type").unwrap_or("text/plain"));
    let disposition = header(&headers, "content-disposition")
        .unwrap_or("")
        .to_ascii_lowercase();
    if disposition.starts_with("attachment") {
        return Err(MimeError::Attachment);
    }
    if kind.starts_with("multipart/") {
        let boundary = param(&params, "boundary")
            .ok_or(MimeError::Malformed("multipart without a boundary"))?;
        let delimiter = format!("--{boundary}");
        let mut sections = body.split(delimiter.as_str());
        sections.next(); // preamble
        for section in sections {
            if section.starts_with("--") {
                break; // closing delimiter
            }
            let section = section
                .strip_prefix("\r\n")
                .or_else(|| section.strip_prefix('\n'))
                .unwrap_or(section);
            walk(section, email, depth + 1)?;
        }
        return Ok(());
    }
    let encoding = header(&headers, "content-transfer-encoding").unwrap_or("");
    let charset = param(&params, "charset").unwrap_or("utf-8");
    match kind.as_str() {
        "text/plain" if email.text.is_none() => {
            email.text = Some(
                to_text(decode_body(body, encoding)?, charset)?
                    .trim_end()
                    .to_string(),
            );
        }
        "text/html" if email.html.is_none() => {
            email.html = Some(
                to_text(decode_body(body, encoding)?, charset)?
                    .trim_end()
                    .to_string(),
            );
        }
        // A second text part, or an inline image: treat like an attachment.
        _ => return Err(MimeError::Attachment),
    }
    Ok(())
}

/// Very plain text from HTML, for messages sent as HTML only (spam filters
/// and screen readers want a text version).
pub fn text_from_html(html: &str) -> String {
    let mut out = String::with_capacity(html.len() / 2);
    let mut in_tag = false;
    let lower = html.to_ascii_lowercase();
    let mut skip_until: Option<&str> = None;
    let mut i = 0;
    let bytes = html.as_bytes();
    while i < bytes.len() {
        if let Some(end) = skip_until {
            if lower[i..].starts_with(end) {
                skip_until = None;
                i += end.len();
            } else {
                // Whole characters only, so `i` stays on a character boundary.
                i += html[i..].chars().next().map_or(1, char::len_utf8);
            }
            continue;
        }
        if lower[i..].starts_with("<style") {
            skip_until = Some("</style>");
            continue;
        }
        if lower[i..].starts_with("<script") {
            skip_until = Some("</script>");
            continue;
        }
        let c = html[i..].chars().next().unwrap_or(' ');
        match c {
            '<' => {
                in_tag = true;
                if lower[i..].starts_with("<br")
                    || lower[i..].starts_with("<p")
                    || lower[i..].starts_with("</p")
                    || lower[i..].starts_with("<div")
                {
                    out.push('\n');
                }
            }
            '>' => in_tag = false,
            _ if !in_tag => out.push(c),
            _ => {}
        }
        i += c.len_utf8();
    }
    let out = out
        .replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'");
    out.lines()
        .map(str::trim)
        .collect::<Vec<_>>()
        .join("\n")
        .split("\n\n\n")
        .collect::<Vec<_>>()
        .join("\n\n")
        .trim()
        .to_string()
}

/// Reads a whole message (headers and body, CRLF line endings).
pub fn parse(raw: &str) -> Result<Email, MimeError> {
    let (headers, _) = split_headers(raw);
    let mut email = Email {
        from: header(&headers, "from").and_then(|f| address_of(&decode_words(f))),
        subject: decode_words(header(&headers, "subject").unwrap_or(""))
            .replace(['\r', '\n'], " ")
            .trim()
            .to_string(),
        text: None,
        html: None,
    };
    walk(raw, &mut email, 0)?;
    if email.text.is_none() {
        email.text = email.html.as_deref().map(text_from_html);
    }
    if email.text.as_deref().is_none_or(|t| t.trim().is_empty()) {
        return Err(MimeError::Malformed("the message has no text"));
    }
    Ok(email)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_message() {
        let raw = "From: \"Acme\" <billing@acme.co.ke>\r\nSubject: Your receipt\r\n\r\nThanks for paying.\r\n";
        assert_eq!(
            parse(raw).unwrap(),
            Email {
                from: Some("billing@acme.co.ke".into()),
                subject: "Your receipt".into(),
                text: Some("Thanks for paying.".into()),
                html: None
            }
        );
    }

    #[test]
    fn multipart_alternative_with_encodings() {
        let raw = concat!(
            "From: billing@acme.co.ke\r\n",
            "Subject: =?UTF-8?B?UmVjZWlwdCDinIU=?= =?UTF-8?Q?for_you?=\r\n",
            "MIME-Version: 1.0\r\n",
            "Content-Type: multipart/alternative;\r\n boundary=\"b1\"\r\n",
            "\r\n",
            "preamble\r\n",
            "--b1\r\n",
            "Content-Type: text/plain; charset=utf-8\r\n",
            "Content-Transfer-Encoding: quoted-printable\r\n",
            "\r\n",
            "Caf=C3=A9 receipt, a very long line that is soft=\r\n-wrapped\r\n",
            "--b1\r\n",
            "Content-Type: text/html; charset=utf-8\r\n",
            "Content-Transfer-Encoding: base64\r\n",
            "\r\n",
            "PHA+Q2Fmw6k8L3A+\r\n",
            "--b1--\r\n",
        );
        let email = parse(raw).unwrap();
        assert_eq!(email.subject, "Receipt ✅for you");
        assert_eq!(
            email.text.as_deref(),
            Some("Café receipt, a very long line that is soft-wrapped")
        );
        assert_eq!(email.html.as_deref(), Some("<p>Café</p>"));
    }

    #[test]
    fn attachments_and_html_only() {
        let raw = concat!(
            "From: a@b.co\r\nSubject: s\r\nContent-Type: multipart/mixed; boundary=x\r\n\r\n",
            "--x\r\nContent-Type: text/plain\r\n\r\nhi\r\n",
            "--x\r\nContent-Type: application/pdf\r\nContent-Disposition: attachment; filename=a.pdf\r\n\r\nJVBER\r\n",
            "--x--\r\n",
        );
        assert_eq!(parse(raw), Err(MimeError::Attachment));
        let html_only = "From: a@b.co\r\nSubject: s\r\nContent-Type: text/html\r\n\r\n<style>p{}</style><p>Hello &amp; welcome</p><p>Bye</p>";
        assert_eq!(
            parse(html_only).unwrap().text.as_deref(),
            Some("Hello & welcome\n\nBye")
        );
        assert!(parse("Subject: empty\r\n\r\n").is_err());
        let windows = "Subject: x\r\nContent-Type: text/plain; charset=koi8-r\r\n\r\nhi";
        assert_eq!(
            parse(windows),
            Err(MimeError::UnsupportedCharset("koi8-r".into()))
        );
    }

    #[test]
    fn addresses() {
        assert_eq!(address_of("Jane <jane@x.co>").as_deref(), Some("jane@x.co"));
        assert_eq!(address_of("jane@x.co").as_deref(), Some("jane@x.co"));
        assert_eq!(address_of("not an address"), None);
    }
}
