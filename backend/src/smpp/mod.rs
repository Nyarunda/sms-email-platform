//! SMPP 3.4 server: companies whose software speaks SMPP (most SMS
//! gateways and many enterprise systems) can send through us without HTTP.
//!
//! WHAT IS SUPPORTED
//! - bind_transmitter / bind_receiver / bind_transceiver with an SMPP
//!   account's system_id and password (POST /v1/smpp-accounts).
//! - submit_sm to one number: charged and queued exactly like POST /v1/sms
//!   (same sender ID rules, opt-outs, fair queue, failover). Long messages
//!   via the message_payload TLV or UDH-concatenated parts (put back
//!   together here; the message id answered for the LAST part is the one
//!   delivery receipts refer to).
//! - Delivery receipts as deliver_sm (esm_class 0x04) to receiver and
//!   transceiver binds, for messages submitted with registered_delivery.
//! - enquire_link, unbind, generic_nack.
//!
//! SECURITY
//! - SMPP is plain TCP and 3.4 passwords are at most 8 characters, so:
//!   run it behind TLS (stunnel/HAProxy) or a VPN, use the per-account
//!   address allowlist, and failed binds are limited per address (5 per 15
//!   minutes). Off unless SMPP_BIND_ADDRESS is set.
//! - Every account has a bind limit and a messages-per-second limit
//!   (answered with ESME_RTHROTTLED, which clients slow down for).
//! - Idle connections are closed (30 s to bind, then 90 s without traffic;
//!   clients send enquire_link to stay connected). Deactivating the account
//!   or resetting its password ends its sessions within 30 s.

pub mod pdu;

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use time::OffsetDateTime;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch};
use uuid::Uuid;

use crate::error::AppError;
use crate::models::Channel;
use crate::sending::{self, NewBatch, NewMessage};
use crate::sms_segments::sms_segments;
use crate::validation::normalize_phone;
use crate::AppState;
use pdu::{command, status, tag};

const BIND_TIMEOUT: Duration = Duration::from_secs(30);
const IDLE_TIMEOUT: Duration = Duration::from_secs(90);
const RECHECK_EVERY: Duration = Duration::from_secs(30);
const DLR_POLL: Duration = Duration::from_secs(1);
const MAX_FAILED_BINDS: u32 = 5;
const FAILED_BIND_WINDOW: Duration = Duration::from_secs(15 * 60);
const MAX_PARTS: u8 = 10;
const MAX_PENDING_GROUPS: usize = 50;
const PART_TIMEOUT: Duration = Duration::from_secs(120);

/// State shared by every connection.
#[derive(Default)]
struct Shared {
    /// Open binds per account.
    binds: Mutex<HashMap<Uuid, usize>>,
    /// Failed binds per address: (count, first failure).
    failures: Mutex<HashMap<IpAddr, (u32, Instant)>>,
    /// Messages this second per account: (second, count).
    rate: Mutex<HashMap<Uuid, (u64, u32)>>,
    started: Option<Instant>,
}

impl Shared {
    fn blocked(&self, ip: IpAddr) -> bool {
        let mut failures = self.failures.lock().unwrap_or_else(|e| e.into_inner());
        match failures.get(&ip) {
            Some((_, since)) if since.elapsed() > FAILED_BIND_WINDOW => {
                failures.remove(&ip);
                false
            }
            Some((count, _)) => *count >= MAX_FAILED_BINDS,
            None => false,
        }
    }

    fn failed(&self, ip: IpAddr) {
        let mut failures = self.failures.lock().unwrap_or_else(|e| e.into_inner());
        let entry = failures.entry(ip).or_insert((0, Instant::now()));
        entry.0 += 1;
    }

    /// One more message for this account this second, if under its limit.
    fn take_rate(&self, account: Uuid, per_second: u32) -> bool {
        let second = self.started.map(|s| s.elapsed().as_secs()).unwrap_or(0);
        let mut rate = self.rate.lock().unwrap_or_else(|e| e.into_inner());
        let entry = rate.entry(account).or_insert((second, 0));
        if entry.0 != second {
            *entry = (second, 0);
        }
        if entry.1 >= per_second {
            return false;
        }
        entry.1 += 1;
        true
    }
}

/// Accepts connections until `stop` turns true.
pub async fn serve(listener: TcpListener, state: AppState, mut stop: watch::Receiver<bool>) {
    let shared = Arc::new(Shared {
        started: Some(Instant::now()),
        ..Shared::default()
    });
    if let Ok(address) = listener.local_addr() {
        tracing::info!("SMPP server on {address} (put TLS in front of it)");
    }
    loop {
        tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok((socket, peer)) => {
                    let session = Session::new(state.clone(), shared.clone(), peer);
                    tokio::spawn(session.run(socket, stop.clone()));
                }
                Err(err) => {
                    tracing::warn!("SMPP accept failed: {err}");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            },
            _ = stop.changed() => break,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Transmitter,
    Receiver,
    Transceiver,
}

struct Bound {
    account_id: Uuid,
    client_id: Uuid,
    mode: Mode,
    per_second: u32,
    /// The password hash at bind time: a reset ends the session.
    password_hash: String,
}

/// A long message arriving in parts.
struct Parts {
    parts: Vec<Option<Vec<u8>>>,
    first_seen: Instant,
}

struct Session {
    state: AppState,
    shared: Arc<Shared>,
    peer: SocketAddr,
    bound: Option<Bound>,
    /// Long messages being put back together: (destination, reference).
    pending: HashMap<(String, u16), Parts>,
    /// deliver_sm we sent and await an answer for: sequence -> message id.
    awaiting: Arc<Mutex<HashMap<u32, i64>>>,
    /// Sequence numbers for PDUs WE start (receipts).
    sequence: Arc<AtomicU32>,
}

/// Decrements the bind count when a session ends, however it ends.
struct BindGuard {
    shared: Arc<Shared>,
    account: Uuid,
}

impl Drop for BindGuard {
    fn drop(&mut self) {
        let mut binds = self.shared.binds.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(count) = binds.get_mut(&self.account) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                binds.remove(&self.account);
            }
        }
    }
}

/// What the reader loop should do after a PDU.
enum Next {
    Continue,
    Close,
}

impl Session {
    fn new(state: AppState, shared: Arc<Shared>, peer: SocketAddr) -> Self {
        Session {
            state,
            shared,
            peer,
            bound: None,
            pending: HashMap::new(),
            awaiting: Arc::new(Mutex::new(HashMap::new())),
            sequence: Arc::new(AtomicU32::new(1)),
        }
    }

    async fn run(mut self, socket: TcpStream, mut stop: watch::Receiver<bool>) {
        let _ = socket.set_nodelay(true);
        let (mut reader, mut writer) = socket.into_split();
        // Reading happens in its own task: a half-read PDU must never be
        // abandoned (as `select!` would do when a timer fires), or the
        // stream falls out of step. Channel receives are safe to abandon.
        let (inbox_tx, mut inbox) = mpsc::channel::<Result<(pdu::Header, Vec<u8>), ReadError>>(16);
        let reader_task = tokio::spawn(async move {
            loop {
                let result = read_pdu(&mut reader).await;
                let failed = result.is_err();
                if inbox_tx.send(result).await.is_err() || failed {
                    break;
                }
            }
        });
        // Everything we write goes through one task, so responses and
        // receipts never interleave mid-PDU.
        let (out, mut outbox) = mpsc::channel::<Vec<u8>>(256);
        let writer_task = tokio::spawn(async move {
            while let Some(bytes) = outbox.recv().await {
                if writer.write_all(&bytes).await.is_err() {
                    break;
                }
            }
            let _ = writer.shutdown().await;
        });
        let mut guard: Option<BindGuard> = None;
        let mut receipts: Option<tokio::task::JoinHandle<()>> = None;
        let mut recheck = tokio::time::interval(RECHECK_EVERY);
        recheck.tick().await;

        loop {
            let timeout = if self.bound.is_some() {
                IDLE_TIMEOUT
            } else {
                BIND_TIMEOUT
            };
            let pdu = tokio::select! {
                read = tokio::time::timeout(timeout, inbox.recv()) => match read {
                    Ok(Some(Ok(pdu))) => pdu,
                    Ok(Some(Err(ReadError::TooLong(sequence)))) => {
                        let _ = out
                            .send(pdu::encode(command::GENERIC_NACK, status::INVALID_COMMAND_LENGTH, sequence, &[]))
                            .await;
                        break;
                    }
                    Ok(Some(Err(ReadError::Closed))) | Ok(None) | Err(_) => break,
                },
                _ = recheck.tick() => {
                    if !self.still_allowed().await {
                        let sequence = self.next_sequence();
                        let _ = out.send(pdu::encode(command::UNBIND, 0, sequence, &[])).await;
                        break;
                    }
                    continue;
                }
                _ = stop.changed() => {
                    // Shutting down: ask the client to unbind politely.
                    let sequence = self.next_sequence();
                    let _ = out.send(pdu::encode(command::UNBIND, 0, sequence, &[])).await;
                    break;
                }
            };
            let was_bound = self.bound.is_some();
            let next = self.handle(pdu, &out).await;
            if !was_bound {
                if let Some(bound) = &self.bound {
                    guard = Some(BindGuard {
                        shared: self.shared.clone(),
                        account: bound.account_id,
                    });
                    if bound.mode != Mode::Transmitter {
                        receipts = Some(tokio::spawn(send_receipts(
                            self.state.clone(),
                            bound.account_id,
                            out.clone(),
                            self.awaiting.clone(),
                            self.sequence.clone(),
                        )));
                    }
                }
            }
            if matches!(next, Next::Close) {
                break;
            }
        }
        if let Some(task) = receipts {
            task.abort();
        }
        reader_task.abort();
        drop(guard);
        drop(out);
        let _ = writer_task.await;
    }

    fn next_sequence(&self) -> u32 {
        // Sequence numbers run 1..=0x7FFFFFFF.
        self.sequence.fetch_add(1, Ordering::Relaxed) % 0x7FFF_FFFF + 1
    }

    /// Is the account still active, its company too, and the password unchanged?
    async fn still_allowed(&self) -> bool {
        let Some(bound) = &self.bound else {
            return true;
        };
        let row: Result<Option<(bool, String)>, _> = sqlx::query_as(
            "SELECT a.is_active AND c.is_active, a.password_hash
             FROM smpp_accounts a JOIN clients c ON c.id = a.client_id WHERE a.id = $1",
        )
        .bind(bound.account_id)
        .fetch_optional(&self.state.db)
        .await;
        match row {
            Ok(Some((active, hash))) => active && hash == bound.password_hash,
            Ok(None) => false,
            Err(_) => true, // database hiccup: don't drop working sessions
        }
    }

    async fn handle(
        &mut self,
        (header, body): (pdu::Header, Vec<u8>),
        out: &mpsc::Sender<Vec<u8>>,
    ) -> Next {
        let respond = |status: u32, body: Vec<u8>| {
            pdu::encode(
                header.command_id | command::RESPONSE,
                status,
                header.sequence,
                &body,
            )
        };
        let reply = match header.command_id {
            command::BIND_TRANSMITTER | command::BIND_RECEIVER | command::BIND_TRANSCEIVER => {
                let status = self.bind(header.command_id, &body).await;
                let body = if status == status::OK {
                    pdu::Writer::default()
                        .cstring("STEMIC")
                        .tlv(tag::SC_INTERFACE_VERSION, &[0x34])
                        .bytes
                } else {
                    Vec::new()
                };
                let reply = respond(status, body);
                if status != status::OK && status != status::ALREADY_BOUND {
                    let _ = out.send(reply).await;
                    return Next::Close;
                }
                reply
            }
            command::ENQUIRE_LINK => respond(status::OK, Vec::new()),
            command::UNBIND => {
                let _ = out.send(respond(status::OK, Vec::new())).await;
                return Next::Close;
            }
            command::SUBMIT_SM => {
                let (status, message_id) = self.submit(&body).await;
                respond(status, pdu::Writer::default().cstring(&message_id).bytes)
            }
            id if id == (command::DELIVER_SM | command::RESPONSE) => {
                let message_id = self
                    .awaiting
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&header.sequence);
                if let (Some(id), status::OK) = (message_id, header.status) {
                    let _ =
                        sqlx::query("UPDATE messages SET smpp_dlr_sent_at = now() WHERE id = $1")
                            .bind(id)
                            .execute(&self.state.db)
                            .await;
                }
                return Next::Continue;
            }
            // Answers to our enquire_link/unbind, and nacks: nothing to do.
            id if id & command::RESPONSE != 0 => return Next::Continue,
            _ => pdu::encode(
                command::GENERIC_NACK,
                status::INVALID_COMMAND_ID,
                header.sequence,
                &[],
            ),
        };
        if out.send(reply).await.is_err() {
            return Next::Close;
        }
        Next::Continue
    }

    async fn bind(&mut self, command_id: u32, body: &[u8]) -> u32 {
        if self.bound.is_some() {
            return status::ALREADY_BOUND;
        }
        let ip = self.peer.ip();
        if self.shared.blocked(ip) {
            return status::BIND_FAILED;
        }
        let Some(request) = pdu::parse_bind(body) else {
            self.shared.failed(ip);
            return status::BIND_FAILED;
        };
        type AccountRow = (Uuid, Uuid, String, Vec<String>, i32, i32, bool);
        let row: Option<AccountRow> = match sqlx::query_as(
            "SELECT a.id, a.client_id, a.password_hash, a.allowed_ips, a.max_binds,
                    a.throughput_per_second, a.is_active AND c.is_active
             FROM smpp_accounts a JOIN clients c ON c.id = a.client_id
             WHERE a.system_id = $1",
        )
        .bind(&request.system_id)
        .fetch_optional(&self.state.db)
        .await
        {
            Ok(row) => row,
            Err(_) => return status::SYSTEM_ERROR,
        };
        // Same work and the same answer whether or not the account exists.
        let hash = match &row {
            Some(row) => row.2.clone(),
            None => crate::passwords::dummy_hash().await,
        };
        let password_ok = crate::passwords::verify_password(request.password, hash).await;
        let Some((
            account_id,
            client_id,
            password_hash,
            allowed_ips,
            max_binds,
            per_second,
            active,
        )) = row
        else {
            self.shared.failed(ip);
            return status::BIND_FAILED;
        };
        if !password_ok || !active {
            self.shared.failed(ip);
            return status::BIND_FAILED;
        }
        if !allowed_ips.is_empty()
            && !allowed_ips
                .iter()
                .any(|a| a.parse::<IpAddr>().ok() == Some(ip))
        {
            tracing::warn!(
                "SMPP bind for {} from a non-allowed address",
                request.system_id
            );
            return status::BIND_FAILED;
        }
        {
            let mut binds = self.shared.binds.lock().unwrap_or_else(|e| e.into_inner());
            let count = binds.entry(account_id).or_insert(0);
            if *count >= max_binds.max(1) as usize {
                return status::BIND_FAILED;
            }
            *count += 1;
        }
        let _ = sqlx::query("UPDATE smpp_accounts SET last_bind_at = now() WHERE id = $1")
            .bind(account_id)
            .execute(&self.state.db)
            .await;
        self.bound = Some(Bound {
            account_id,
            client_id,
            mode: match command_id {
                command::BIND_TRANSMITTER => Mode::Transmitter,
                command::BIND_RECEIVER => Mode::Receiver,
                _ => Mode::Transceiver,
            },
            per_second: per_second.max(1) as u32,
            password_hash,
        });
        status::OK
    }

    /// Returns (status, message id).
    async fn submit(&mut self, body: &[u8]) -> (u32, String) {
        let Some(bound) = &self.bound else {
            return (status::INCORRECT_BIND_STATUS, String::new());
        };
        if bound.mode == Mode::Receiver {
            return (status::INCORRECT_BIND_STATUS, String::new());
        }
        let (account_id, client_id, per_second) =
            (bound.account_id, bound.client_id, bound.per_second);
        if !self.shared.take_rate(account_id, per_second) {
            return (status::THROTTLED, String::new());
        }
        let Some(submit) = pdu::parse_submit(body) else {
            return (status::INVALID_MSG_LENGTH, String::new());
        };
        let digits = submit.destination.trim_start_matches('+');
        let destination = if digits.is_empty() || !digits.chars().all(|c| c.is_ascii_digit()) {
            None
        } else {
            normalize_phone(&format!("+{digits}"))
        };
        let Some(destination) = destination else {
            return (status::INVALID_DESTINATION, String::new());
        };

        // Parts of a long message: keep them until all have arrived.
        let bytes = if submit.has_udh() {
            let Some((reference, total, part, rest)) = pdu::split_udh(&submit.message) else {
                return (status::INVALID_MSG_LENGTH, String::new());
            };
            if total == 0 || total > MAX_PARTS || part == 0 || part > total {
                return (status::INVALID_MSG_LENGTH, String::new());
            }
            self.pending
                .retain(|_, p| p.first_seen.elapsed() < PART_TIMEOUT);
            let key = (destination.clone(), reference);
            if !self.pending.contains_key(&key) && self.pending.len() >= MAX_PENDING_GROUPS {
                return (status::THROTTLED, String::new());
            }
            let group = self.pending.entry(key.clone()).or_insert_with(|| Parts {
                parts: vec![None; total as usize],
                first_seen: Instant::now(),
            });
            if group.parts.len() != total as usize {
                return (status::INVALID_MSG_LENGTH, String::new());
            }
            group.parts[part as usize - 1] = Some(rest.to_vec());
            if group.parts.iter().any(Option::is_none) {
                // Not complete yet: acknowledge this part.
                return (status::OK, format!("part-{}", Uuid::new_v4().simple()));
            }
            let group = self.pending.remove(&key).unwrap_or(Parts {
                parts: Vec::new(),
                first_seen: Instant::now(),
            });
            group.parts.into_iter().flatten().flatten().collect()
        } else {
            submit.message.clone()
        };
        let Some(text) = pdu::decode_text(submit.data_coding, &bytes) else {
            return (status::SUBMIT_FAILED, String::new());
        };
        // The sender ID: one of the company's active ones, or its default.
        let source = submit.source.trim();
        let from = if source.is_empty() {
            None
        } else {
            Some(source)
        };
        let sender = match sending::sender_for(&self.state, client_id, from).await {
            Ok(sender) => sender,
            Err(AppError::BadRequest(_)) => return (status::INVALID_SOURCE, String::new()),
            Err(_) => return (status::SYSTEM_ERROR, String::new()),
        };
        match self
            .queue(client_id, account_id, &submit, sender, destination, text)
            .await
        {
            Ok(id) => (status::OK, id.to_string()),
            Err(AppError::InsufficientCredits { .. }) | Err(AppError::BadRequest(_)) => {
                (status::SUBMIT_FAILED, String::new())
            }
            Err(err) => {
                tracing::warn!("SMPP submit failed: {err:?}");
                (status::SYSTEM_ERROR, String::new())
            }
        }
    }

    async fn queue(
        &self,
        client_id: Uuid,
        account_id: Uuid,
        submit: &pdu::Submit,
        sender: Option<String>,
        destination: String,
        text: String,
    ) -> Result<i64, AppError> {
        sending::check_content(Channel::Sms, None, &text, None)?;
        let credits = sms_segments(&text);
        let batch = NewBatch {
            channel: Channel::Sms,
            sender_id: sender,
            from_address: None,
            urgent: false,
            wa_template_id: None,
            wa_params: None,
            subject: None,
            body: text,
            body_html: None,
            messages: vec![NewMessage::plain(destination, credits)],
            hold: None,
            premium: None,
        };
        let response = sending::queue_batch(&self.state, client_id, None, batch).await?;
        let batch_id = response["batch_id"]
            .as_str()
            .and_then(|s| Uuid::parse_str(s).ok())
            .ok_or_else(|| AppError::Internal("queue_batch returned no batch id".into()))?;
        let id: i64 = sqlx::query_scalar(
            "UPDATE messages SET smpp_account_id = CASE WHEN $2 THEN $3 END
             WHERE batch_id = $1 RETURNING id",
        )
        .bind(batch_id)
        .bind(submit.wants_receipt())
        .bind(account_id)
        .fetch_one(&self.state.db)
        .await?;
        Ok(id)
    }
}

enum ReadError {
    Closed,
    /// Length out of range; the sequence number, to nack it.
    TooLong(u32),
}

async fn read_pdu(
    reader: &mut tokio::net::tcp::OwnedReadHalf,
) -> Result<(pdu::Header, Vec<u8>), ReadError> {
    let mut head = [0u8; 16];
    reader
        .read_exact(&mut head)
        .await
        .map_err(|_| ReadError::Closed)?;
    let header = pdu::Header::parse(&head);
    if header.length < 16 || header.length > pdu::MAX_PDU {
        return Err(ReadError::TooLong(header.sequence));
    }
    let mut body = vec![0u8; header.length as usize - 16];
    reader
        .read_exact(&mut body)
        .await
        .map_err(|_| ReadError::Closed)?;
    Ok((header, body))
}

/// The receipt fields for a message's final state: (stat, message_state).
pub fn receipt_state(status: &str, delivery_status: Option<&str>) -> (&'static str, u8) {
    match (delivery_status, status) {
        (Some("delivered") | Some("complained"), _) => ("DELIVRD", 2),
        (Some(_), _) => ("UNDELIV", 5),
        (None, "failed") => ("REJECTD", 8),
        (None, "cancelled") => ("DELETED", 4),
        _ => ("UNKNOWN", 7),
    }
}

/// "yyMMddHHmm", as receipts write dates.
fn receipt_date(at: OffsetDateTime) -> String {
    format!(
        "{:02}{:02}{:02}{:02}{:02}",
        at.year().rem_euclid(100),
        u8::from(at.month()),
        at.day(),
        at.hour(),
        at.minute()
    )
}

/// The standard receipt text most clients parse.
pub fn receipt_text(
    id: i64,
    stat: &str,
    submitted: OffsetDateTime,
    done: OffsetDateTime,
) -> String {
    let delivered = if stat == "DELIVRD" { "001" } else { "000" };
    format!(
        "id:{id} sub:001 dlvrd:{delivered} submit date:{} done date:{} stat:{stat} err:000 text:",
        receipt_date(submitted),
        receipt_date(done)
    )
}

#[derive(sqlx::FromRow)]
struct Receipt {
    id: i64,
    recipient: String,
    sender_id: Option<String>,
    status: String,
    delivery_status: Option<String>,
    created_at: OffsetDateTime,
    done_at: OffsetDateTime,
}

/// While a receiver/transceiver is bound: sends receipts for this account's
/// finished messages. Unacknowledged ones are tried again after a minute.
async fn send_receipts(
    state: AppState,
    account_id: Uuid,
    out: mpsc::Sender<Vec<u8>>,
    awaiting: Arc<Mutex<HashMap<u32, i64>>>,
    sequence: Arc<AtomicU32>,
) {
    loop {
        match due_receipts(&state, account_id).await {
            Ok(receipts) => {
                for r in receipts {
                    let (stat, state_code) = receipt_state(&r.status, r.delivery_status.as_deref());
                    let text = receipt_text(r.id, stat, r.created_at, r.done_at);
                    let deliver = pdu::Submit {
                        source_ton: 1,
                        source: r.recipient.trim_start_matches('+').to_string(),
                        dest_ton: 5,
                        destination: r.sender_id.unwrap_or_default(),
                        esm_class: 0x04,
                        registered_delivery: 0,
                        data_coding: 0,
                        message: text.into_bytes(),
                    };
                    let mut receipted = r.id.to_string().into_bytes();
                    receipted.push(0);
                    let body = pdu::submit_body(
                        &deliver,
                        &[
                            (tag::RECEIPTED_MESSAGE_ID, receipted),
                            (tag::MESSAGE_STATE, vec![state_code]),
                        ],
                    );
                    let seq = sequence.fetch_add(1, Ordering::Relaxed) % 0x7FFF_FFFF + 1;
                    awaiting
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(seq, r.id);
                    if out
                        .send(pdu::encode(command::DELIVER_SM, 0, seq, &body))
                        .await
                        .is_err()
                    {
                        return;
                    }
                }
            }
            Err(err) => tracing::warn!("SMPP receipts for {account_id} failed: {err:?}"),
        }
        tokio::time::sleep(DLR_POLL).await;
    }
}

async fn due_receipts(state: &AppState, account_id: Uuid) -> Result<Vec<Receipt>, AppError> {
    let mut tx = state.db.begin().await?;
    let rows = sqlx::query_as::<_, Receipt>(
        "SELECT m.id, m.recipient, b.sender_id, m.status, m.delivery_status, m.created_at,
                COALESCE(m.delivered_at, m.sent_at, now()) AS done_at
         FROM messages m JOIN batches b ON b.id = m.batch_id
         WHERE m.smpp_account_id = $1 AND m.smpp_dlr_sent_at IS NULL
           AND (m.smpp_dlr_attempted_at IS NULL OR m.smpp_dlr_attempted_at < now() - interval '60 seconds')
           AND (m.delivery_status IS NOT NULL
                OR m.status IN ('failed', 'cancelled', 'unknown')
                OR (m.status = 'sent' AND m.sent_at < now() - interval '48 hours'))
         ORDER BY m.id
         LIMIT 100
         FOR UPDATE OF m SKIP LOCKED",
    )
    .bind(account_id)
    .fetch_all(&mut *tx)
    .await?;
    let ids: Vec<i64> = rows.iter().map(|r| r.id).collect();
    if !ids.is_empty() {
        sqlx::query("UPDATE messages SET smpp_dlr_attempted_at = now() WHERE id = ANY($1)")
            .bind(&ids)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn receipts() {
        assert_eq!(receipt_state("sent", Some("delivered")), ("DELIVRD", 2));
        assert_eq!(receipt_state("sent", Some("undelivered")), ("UNDELIV", 5));
        assert_eq!(receipt_state("failed", None), ("REJECTD", 8));
        assert_eq!(receipt_state("cancelled", None), ("DELETED", 4));
        assert_eq!(receipt_state("sent", None), ("UNKNOWN", 7));
        let at = time::Date::from_calendar_date(2026, time::Month::November, 30)
            .unwrap()
            .with_hms(14, 5, 0)
            .unwrap()
            .assume_utc();
        assert_eq!(
            receipt_text(42, "DELIVRD", at, at),
            "id:42 sub:001 dlvrd:001 submit date:2611301405 done date:2611301405 stat:DELIVRD err:000 text:"
        );
    }

    #[test]
    fn rate_and_lockout() {
        let shared = Shared {
            started: Some(Instant::now()),
            ..Shared::default()
        };
        let account = Uuid::new_v4();
        assert!(shared.take_rate(account, 2));
        assert!(shared.take_rate(account, 2));
        assert!(!shared.take_rate(account, 2));
        let ip: IpAddr = "10.0.0.1".parse().unwrap();
        for _ in 0..MAX_FAILED_BINDS {
            assert!(!shared.blocked(ip));
            shared.failed(ip);
        }
        assert!(shared.blocked(ip));
    }
}
