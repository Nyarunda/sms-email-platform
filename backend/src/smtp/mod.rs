//! SMTP submission server: existing software (WordPress, Laravel, Django,
//! Rails, PHPMailer, Nodemailer...) sends email through us by pasting a host,
//! a username and a password into its mail settings. No code needed.
//!
//!   Host:     SMTP_HOSTNAME, port SMTP_BIND_ADDRESS (normally 587)
//!   Security: STARTTLS (required before logging in)
//!   Username: apikey
//!   Password: any API key with the email:send scope
//!
//! Each message is handled exactly like POST /v1/email: one credit per
//! recipient, the From address must be on one of the company's verified
//! domains, opt-outs and bounces are skipped, the approval rule applies,
//! and delivery follows the same queue, retries and provider failover.
//!
//! SECURITY
//! - No login without TLS, and no TLS shortcuts: anything a client sends
//!   after STARTTLS but before the handshake is refused (that's the
//!   "STARTTLS command injection" attack).
//! - Wrong passwords count against the address like failed HTTP logins.
//! - Limits: line length, message size (SMTP_MAX_MESSAGE_BYTES), 100
//!   recipients per message, 2 minutes per command, 20 protocol errors per
//!   connection, 500 connections at once, and the company's usual
//!   request rate per message.
//! - We are a submission server, not a relay for the world: nothing is
//!   accepted without a valid key.

pub mod mime;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{watch, Semaphore};
use tokio_rustls::rustls::pki_types::pem::PemObject;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer};
use tokio_rustls::rustls::ServerConfig;
use tokio_rustls::TlsAcceptor;

use crate::auth::{api_key_principal, ClientPrincipal};
use crate::error::AppError;
use crate::models::Channel;
use crate::permissions::ClientPermission;
use crate::sending::{self, NewBatch, NewMessage};
use crate::AppState;

const COMMAND_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_LINE: u64 = 4096;
const MAX_RECIPIENTS: usize = 100;
const MAX_ERRORS: u32 = 20;
const MAX_CONNECTIONS: usize = 500;

#[derive(Clone)]
pub struct Settings {
    /// Our name in the greeting, e.g. smtp.stemic.co.ke.
    pub hostname: String,
    pub max_message_bytes: usize,
}

/// Loads the certificate chain and private key (PEM files) for STARTTLS.
pub fn load_tls(cert_path: &str, key_path: &str) -> Result<Arc<ServerConfig>, String> {
    let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_file_iter(cert_path)
        .map_err(|e| format!("SMTP_TLS_CERT_PATH {cert_path}: {e}"))?
        .collect::<Result<_, _>>()
        .map_err(|e| format!("SMTP_TLS_CERT_PATH {cert_path}: {e}"))?;
    if certs.is_empty() {
        return Err(format!(
            "SMTP_TLS_CERT_PATH {cert_path}: no certificate found"
        ));
    }
    let key = PrivateKeyDer::from_pem_file(key_path)
        .map_err(|e| format!("SMTP_TLS_KEY_PATH {key_path}: {e}"))?;
    tls_config(certs, key)
}

/// A TLS server configuration (TLS 1.2 and 1.3, ring as the crypto library).
pub fn tls_config(
    certs: Vec<CertificateDer<'static>>,
    key: PrivateKeyDer<'static>,
) -> Result<Arc<ServerConfig>, String> {
    let config = ServerConfig::builder_with_provider(Arc::new(
        tokio_rustls::rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(|e| e.to_string())?
    .with_no_client_auth()
    .with_single_cert(certs, key)
    .map_err(|e| format!("the TLS certificate and key don't work together: {e}"))?;
    Ok(Arc::new(config))
}

/// Accepts connections until `stop` turns true.
pub async fn serve(
    listener: TcpListener,
    state: AppState,
    tls: Arc<ServerConfig>,
    settings: Settings,
    mut stop: watch::Receiver<bool>,
) {
    let acceptor = TlsAcceptor::from(tls);
    let slots = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    if let Ok(address) = listener.local_addr() {
        tracing::info!("SMTP submission server on {address}");
    }
    loop {
        tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok((socket, peer)) => {
                    let Ok(permit) = slots.clone().try_acquire_owned() else {
                        // Full: say so and hang up (clients retry later).
                        tokio::spawn(async move {
                            let mut socket = socket;
                            let _ = socket.write_all(b"421 4.3.2 Too busy, try again later\r\n").await;
                        });
                        continue;
                    };
                    let session = Session::new(state.clone(), settings.clone(), acceptor.clone(), peer);
                    tokio::spawn(async move {
                        session.run(socket).await;
                        drop(permit);
                    });
                }
                Err(err) => {
                    tracing::warn!("SMTP accept failed: {err}");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            },
            _ = stop.changed() => break,
        }
    }
}

/// Anything we can read and write: the plain socket, then the TLS stream.
trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}

type Conn = BufReader<Box<dyn Io>>;

struct Session {
    state: AppState,
    settings: Settings,
    acceptor: TlsAcceptor,
    peer: SocketAddr,
    tls: bool,
    greeted: bool,
    who: Option<ClientPrincipal>,
    mail_from: Option<String>,
    recipients: Vec<String>,
    errors: u32,
}

/// One reply line or block, without the final CRLF.
fn reply(code: u16, text: &str) -> String {
    // Never let a CR or LF from an error message break the protocol.
    let clean: String = text
        .chars()
        .map(|c| if c == '\r' || c == '\n' { ' ' } else { c })
        .collect();
    format!("{code} {clean}\r\n")
}

/// `MAIL FROM:<a@b.co> SIZE=123` -> ("a@b.co", Some(123)).
fn path_and_size(rest: &str) -> Option<(String, Option<usize>)> {
    let rest = rest.trim();
    let open = rest.find('<')?;
    let close = rest[open..].find('>')? + open;
    let address = rest[open + 1..close].trim().to_string();
    let size = rest[close + 1..]
        .split_whitespace()
        .find_map(|p| p.strip_prefix("SIZE=").or_else(|| p.strip_prefix("size=")))
        .and_then(|s| s.parse().ok());
    Some((address, size))
}

enum Read {
    Line(String),
    TooLong,
    Closed,
}

async fn read_line(conn: &mut Conn) -> Read {
    let mut buf = Vec::new();
    let read = tokio::time::timeout(
        COMMAND_TIMEOUT,
        (&mut *conn).take(MAX_LINE).read_until(b'\n', &mut buf),
    )
    .await;
    match read {
        Ok(Ok(0)) | Ok(Err(_)) | Err(_) => Read::Closed,
        Ok(Ok(_)) if !buf.ends_with(b"\n") => Read::TooLong,
        Ok(Ok(_)) => Read::Line(
            String::from_utf8_lossy(&buf)
                .trim_end_matches(['\r', '\n'])
                .to_string(),
        ),
    }
}

async fn send(conn: &mut Conn, text: &str) -> bool {
    let stream = conn.get_mut();
    stream.write_all(text.as_bytes()).await.is_ok() && stream.flush().await.is_ok()
}

impl Session {
    fn new(state: AppState, settings: Settings, acceptor: TlsAcceptor, peer: SocketAddr) -> Self {
        Session {
            state,
            settings,
            acceptor,
            peer,
            tls: false,
            greeted: false,
            who: None,
            mail_from: None,
            recipients: Vec::new(),
            errors: 0,
        }
    }

    fn reset(&mut self) {
        self.mail_from = None;
        self.recipients.clear();
    }

    async fn run(mut self, socket: TcpStream) {
        let _ = socket.set_nodelay(true);
        let mut conn: Conn = BufReader::new(Box::new(socket));
        let greeting = format!("220 {} ESMTP Stemic\r\n", self.settings.hostname);
        if !send(&mut conn, &greeting).await {
            return;
        }
        loop {
            let line = match read_line(&mut conn).await {
                Read::Line(line) => line,
                Read::TooLong => {
                    let _ = send(&mut conn, &reply(500, "5.5.2 Line too long")).await;
                    return;
                }
                Read::Closed => return,
            };
            let (verb, rest) = match line.split_once(' ') {
                Some((v, r)) => (v.to_ascii_uppercase(), r.to_string()),
                None => (line.to_ascii_uppercase(), String::new()),
            };
            let answer = match verb.as_str() {
                "EHLO" => {
                    self.greeted = true;
                    self.reset();
                    self.ehlo()
                }
                "HELO" => {
                    self.greeted = true;
                    self.reset();
                    reply(250, &self.settings.hostname)
                }
                "STARTTLS" => {
                    if self.tls {
                        reply(503, "5.5.1 TLS is already on")
                    } else if !conn.buffer().is_empty() {
                        // Commands pipelined after STARTTLS would be read as
                        // if they came over TLS: refuse and hang up.
                        let _ = send(&mut conn, &reply(554, "5.5.1 Nothing may follow STARTTLS before the handshake")).await;
                        return;
                    } else {
                        if !send(&mut conn, &reply(220, "2.0.0 Ready to start TLS")).await {
                            return;
                        }
                        let plain = conn.into_inner();
                        match self.acceptor.accept(plain).await {
                            Ok(tls) => {
                                conn = BufReader::new(Box::new(tls));
                                // A fresh start: the client must EHLO again.
                                self.tls = true;
                                self.greeted = false;
                                self.who = None;
                                self.reset();
                                continue;
                            }
                            Err(err) => {
                                tracing::debug!("SMTP TLS handshake with {} failed: {err}", self.peer);
                                return;
                            }
                        }
                    }
                }
                "AUTH" => match self.auth(&mut conn, &rest).await {
                    Some(answer) => answer,
                    None => return,
                },
                "MAIL" => self.mail(&rest),
                "RCPT" => self.rcpt(&rest),
                "DATA" => {
                    if self.recipients.is_empty() {
                        reply(503, "5.5.1 Give at least one RCPT TO first")
                    } else {
                        if !send(&mut conn, &reply(354, "End data with <CR><LF>.<CR><LF>")).await {
                            return;
                        }
                        let Some(answer) = self.data(&mut conn).await else {
                            return;
                        };
                        self.reset();
                        answer
                    }
                }
                "RSET" => {
                    self.reset();
                    reply(250, "2.0.0 OK")
                }
                "NOOP" => reply(250, "2.0.0 OK"),
                "VRFY" => reply(252, "2.5.0 Cannot verify, but will accept the message"),
                "HELP" => reply(214, "2.0.0 STARTTLS, then AUTH PLAIN or LOGIN with user apikey and an API key as the password"),
                "QUIT" => {
                    let _ = send(&mut conn, &reply(221, "2.0.0 Bye")).await;
                    return;
                }
                _ => reply(500, "5.5.2 Command not recognised"),
            };
            // Count protocol mistakes and failed logins, not refused messages
            // (a company out of credits isn't misbehaving).
            if matches!(
                answer.get(..3),
                Some("500" | "501" | "502" | "503" | "504" | "530" | "535")
            ) {
                self.errors += 1;
            }
            if !send(&mut conn, &answer).await {
                return;
            }
            if self.errors >= MAX_ERRORS {
                let _ = send(&mut conn, &reply(421, "4.7.0 Too many errors, closing")).await;
                return;
            }
        }
    }

    fn ehlo(&self) -> String {
        let mut lines = vec![
            self.settings.hostname.clone(),
            format!("SIZE {}", self.settings.max_message_bytes),
            "8BITMIME".into(),
            "ENHANCEDSTATUSCODES".into(),
        ];
        if self.tls {
            lines.push("AUTH PLAIN LOGIN".into());
        } else {
            lines.push("STARTTLS".into());
        }
        let last = lines.len() - 1;
        lines
            .iter()
            .enumerate()
            .map(|(i, l)| format!("250{}{l}\r\n", if i == last { ' ' } else { '-' }))
            .collect()
    }

    /// Returns the reply, or None to hang up.
    async fn auth(&mut self, conn: &mut Conn, rest: &str) -> Option<String> {
        if !self.tls {
            return Some(reply(530, "5.7.0 Must issue a STARTTLS command first"));
        }
        if self.who.is_some() {
            return Some(reply(503, "5.5.1 Already logged in"));
        }
        let ip = self.peer.ip().to_string();
        let limiter = &self.state.security.failed_auth_limiter;
        if !limiter.has_tokens(&ip) {
            let _ = send(
                conn,
                &reply(421, "4.7.0 Too many failed logins, try again later"),
            )
            .await;
            return None;
        }
        let (mechanism, initial) = match rest.split_once(' ') {
            Some((m, i)) => (m.to_ascii_uppercase(), Some(i.trim().to_string())),
            None => (rest.trim().to_ascii_uppercase(), None),
        };
        let decode = |text: &str| {
            base64::engine::general_purpose::STANDARD
                .decode(text.trim())
                .ok()
        };
        let password = match mechanism.as_str() {
            "PLAIN" => {
                let encoded = match initial {
                    Some(i) => i,
                    None => {
                        if !send(conn, "334 \r\n").await {
                            return None;
                        }
                        match read_line(conn).await {
                            Read::Line(l) => l,
                            _ => return None,
                        }
                    }
                };
                if encoded == "*" {
                    return Some(reply(501, "5.0.0 Login cancelled"));
                }
                // authzid NUL username NUL password
                let Some(bytes) = decode(&encoded) else {
                    return Some(reply(501, "5.5.2 Not valid base64"));
                };
                let parts: Vec<&[u8]> = bytes.split(|b| *b == 0).collect();
                if parts.len() != 3 {
                    return Some(reply(501, "5.5.2 Expected authzid, username and password"));
                }
                String::from_utf8_lossy(parts[2]).into_owned()
            }
            "LOGIN" => {
                // Username (ignored: any value works, "apikey" by convention), then password.
                for prompt in ["334 VXNlcm5hbWU6\r\n", "334 UGFzc3dvcmQ6\r\n"] {
                    if prompt.contains("VXNlcm5hbWU6") && initial.is_some() {
                        continue;
                    }
                    if !send(conn, prompt).await {
                        return None;
                    }
                    let line = match read_line(conn).await {
                        Read::Line(l) => l,
                        _ => return None,
                    };
                    if line == "*" {
                        return Some(reply(501, "5.0.0 Login cancelled"));
                    }
                    if prompt.contains("UGFzc3dvcmQ6") {
                        let Some(bytes) = decode(&line) else {
                            return Some(reply(501, "5.5.2 Not valid base64"));
                        };
                        return Some(
                            self.login(&ip, String::from_utf8_lossy(&bytes).into_owned())
                                .await,
                        );
                    }
                }
                return Some(reply(501, "5.5.2 Login incomplete"));
            }
            _ => return Some(reply(504, "5.5.4 Use AUTH PLAIN or AUTH LOGIN")),
        };
        Some(self.login(&ip, password).await)
    }

    async fn login(&mut self, ip: &str, password: String) -> String {
        let found = api_key_principal(&self.state, password.trim())
            .await
            .ok()
            .flatten();
        match found {
            Some(principal)
                if principal.client_active && principal.has(ClientPermission::EmailSend) =>
            {
                self.who = Some(principal);
                reply(235, "2.7.0 Authentication successful")
            }
            _ => {
                let _ = crate::auth::record_failed_attempt(&self.state, ip);
                reply(
                    535,
                    "5.7.8 Authentication failed: use an API key with email:send as the password",
                )
            }
        }
    }

    fn mail(&mut self, rest: &str) -> String {
        if !self.greeted {
            return reply(503, "5.5.1 Say EHLO first");
        }
        if self.who.is_none() {
            return reply(530, "5.7.0 Authentication required");
        }
        if self.mail_from.is_some() {
            return reply(503, "5.5.1 Already have a sender; RSET to start again");
        }
        let Some(rest) = rest
            .strip_prefix("FROM:")
            .or_else(|| rest.strip_prefix("from:"))
            .or_else(|| rest.strip_prefix("From:"))
        else {
            return reply(501, "5.5.4 Use MAIL FROM:<address>");
        };
        let Some((address, size)) = path_and_size(rest) else {
            return reply(501, "5.5.4 Use MAIL FROM:<address>");
        };
        if size.is_some_and(|s| s > self.settings.max_message_bytes) {
            return reply(552, "5.3.4 Message too big");
        }
        self.mail_from = Some(address);
        reply(250, "2.1.0 OK")
    }

    fn rcpt(&mut self, rest: &str) -> String {
        if self.mail_from.is_none() {
            return reply(503, "5.5.1 Give MAIL FROM first");
        }
        let Some(rest) = rest
            .strip_prefix("TO:")
            .or_else(|| rest.strip_prefix("to:"))
            .or_else(|| rest.strip_prefix("To:"))
        else {
            return reply(501, "5.5.4 Use RCPT TO:<address>");
        };
        let Some(address) =
            path_and_size(rest).and_then(|(a, _)| crate::validation::normalize_email(&a))
        else {
            return reply(501, "5.1.3 Not a valid email address");
        };
        if self.recipients.len() >= MAX_RECIPIENTS {
            return reply(
                452,
                "4.5.3 Too many recipients; send the rest in another message",
            );
        }
        if !self.recipients.contains(&address) {
            self.recipients.push(address);
        }
        reply(250, "2.1.5 OK")
    }

    /// Reads the message up to the lone dot, then queues it. None = hang up.
    async fn data(&mut self, conn: &mut Conn) -> Option<String> {
        let mut message: Vec<u8> = Vec::new();
        let mut too_big = false;
        loop {
            let mut line = Vec::new();
            let read = tokio::time::timeout(
                COMMAND_TIMEOUT,
                (&mut *conn).take(MAX_LINE * 4).read_until(b'\n', &mut line),
            )
            .await;
            match read {
                Ok(Ok(0)) | Ok(Err(_)) | Err(_) => return None,
                Ok(Ok(_)) => {}
            }
            if line == b".\r\n" || line == b".\n" {
                break;
            }
            // Dot-stuffing: a line starting with "." was sent as "..".
            let content = if line.starts_with(b".") {
                &line[1..]
            } else {
                &line[..]
            };
            if message.len() + content.len() > self.settings.max_message_bytes {
                too_big = true; // keep reading to the end, then refuse
            } else {
                message.extend_from_slice(content);
            }
        }
        if too_big {
            return Some(reply(552, "5.3.4 Message too big"));
        }
        Some(self.queue(&message).await)
    }

    async fn queue(&mut self, raw: &[u8]) -> String {
        let Some(who) = self.who.clone() else {
            return reply(530, "5.7.0 Authentication required");
        };
        if !self
            .state
            .security
            .client_limiter
            .check(&who.client_id.to_string())
        {
            return reply(451, "4.7.0 Sending too fast, try again shortly");
        }
        let text = String::from_utf8_lossy(raw);
        let email = match mime::parse(&text) {
            Ok(email) => email,
            Err(mime::MimeError::Attachment) => {
                return reply(554, "5.6.1 Attachments are not supported")
            }
            Err(err) => return reply(554, &format!("5.6.0 {err}")),
        };
        let from = email
            .from
            .clone()
            .or_else(|| self.mail_from.clone())
            .unwrap_or_default();
        let from_address =
            match sending::email_from_for(&self.state, who.client_id, Some(&from)).await {
                Ok(address) => address,
                Err(AppError::BadRequest(why)) => return reply(550, &format!("5.7.1 {why}")),
                Err(_) => return reply(451, "4.3.0 Temporary problem, try again"),
            };
        let subject = if email.subject.is_empty() {
            "(no subject)".to_string()
        } else {
            email.subject.clone()
        };
        let body = email.text.clone().unwrap_or_default();
        if let Err(AppError::BadRequest(why)) =
            sending::check_content(Channel::Email, Some(&subject), &body, email.html.as_deref())
        {
            return reply(554, &format!("5.6.0 {why}"));
        }
        let hold = match crate::routes::approvals::hold_for(
            &self.state,
            &who,
            self.recipients.len(),
        )
        .await
        {
            Ok(hold) => hold,
            Err(_) => return reply(451, "4.3.0 Temporary problem, try again"),
        };
        let batch = NewBatch {
            channel: Channel::Email,
            sender_id: None,
            from_address,
            urgent: false,
            wa_template_id: None,
            wa_params: None,
            subject: Some(subject),
            body,
            body_html: email.html,
            messages: self
                .recipients
                .iter()
                .map(|r| NewMessage::plain(r.clone(), 1))
                .collect(),
            hold,
            premium: None,
        };
        match sending::queue_batch(&self.state, who.client_id, None, batch).await {
            Ok(response) => {
                let id = response["batch_id"].as_str().unwrap_or("?");
                let note = if response["status"] == "pending_approval" {
                    " (waiting for approval)"
                } else {
                    ""
                };
                reply(250, &format!("2.0.0 Queued as {id}{note}"))
            }
            Err(AppError::InsufficientCredits { .. }) => {
                reply(452, "4.3.1 Not enough email credits")
            }
            Err(AppError::BadRequest(why)) => reply(550, &format!("5.1.1 {why}")),
            Err(err) => {
                tracing::warn!("SMTP message not queued: {err:?}");
                reply(451, "4.3.0 Temporary problem, try again")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_and_replies() {
        assert_eq!(
            path_and_size("<a@b.co> SIZE=500"),
            Some(("a@b.co".into(), Some(500)))
        );
        assert_eq!(path_and_size(" <>"), Some((String::new(), None)));
        assert_eq!(path_and_size("a@b.co"), None);
        assert_eq!(reply(550, "bad\r\nRCPT TO:<x>"), "550 bad  RCPT TO:<x>\r\n");
    }
}
