//! The heart of sending, shared by every way a message can be sent:
//! `POST /v1/sms`, `POST /v1/email`, `POST /v1/send` and scheduled sends.
//!
//! Two steps:
//!   1. `resolve` turns a request (`SendSpec`: numbers and/or groups, a
//!      template or text, variables) into a concrete list of messages, each
//!      personalised and priced. Nothing is charged yet.
//!   2. `queue_batch` charges the credits and queues the messages, in ONE
//!      database transaction (all or nothing).
//!
//! Splitting them lets a scheduled send be checked when it's created (step 1
//! only) and charged when it actually runs (both steps).

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::credits;
use crate::error::{is_unique_violation, AppError};
use crate::models::Channel;
use crate::sms_segments::sms_segments;
use crate::templating::{contact_values, Escape, Template};
use crate::validation::{dedupe, normalize_email, normalize_phone};
use crate::AppState;

/// Most numbers/addresses typed into one request's `to`.
pub const MAX_DIRECT_RECIPIENTS: usize = 10_000;
/// Most messages one send may create (groups can be large).
pub const MAX_RECIPIENTS_PER_SEND: usize = 50_000;
/// About 10 SMS segments. Longer than this is almost always a mistake.
pub const MAX_SMS_CHARS: usize = 1_600;
pub const MAX_EMAIL_BODY_CHARS: usize = 100_000;
/// HTML is wordier than text; still well under the 2 MB request limit.
pub const MAX_EMAIL_HTML_CHARS: usize = 500_000;
const MAX_VARIABLES: usize = 50;
const MAX_VARIABLE_CHARS: usize = 1_000;

// ---------------------------------------------------------------------------
// Step 2: charge and queue
// ---------------------------------------------------------------------------

/// One message to queue. `None` overrides = use the batch's shared text.
pub struct NewMessage {
    pub recipient: String,
    pub credits: i64,
    pub body: Option<String>,
    pub subject: Option<String>,
    pub body_html: Option<String>,
    /// WhatsApp: this recipient's own template values (None = the batch's).
    pub wa_params: Option<Vec<String>>,
    /// Premium on-demand reply: the network's linkId of the text it answers.
    pub premium_link_id: Option<String>,
}

impl NewMessage {
    pub fn plain(recipient: String, credits: i64) -> Self {
        NewMessage {
            recipient,
            credits,
            body: None,
            subject: None,
            body_html: None,
            wa_params: None,
            premium_link_id: None,
        }
    }
}

pub struct NewBatch {
    pub channel: Channel,
    pub sender_id: Option<String>,
    /// Email only: the company's own verified From address (None = platform's).
    pub from_address: Option<String>,
    /// Skip the company's fair-queue pacing and go out now: one-time codes
    /// and auto-replies, where seconds matter. Only set by our own code.
    pub urgent: bool,
    /// WhatsApp: the approved template and the values shared by everyone.
    pub wa_template_id: Option<Uuid>,
    pub wa_params: Option<Vec<String>>,
    pub subject: Option<String>,
    pub body: String,
    pub body_html: Option<String>,
    pub messages: Vec<NewMessage>,
    /// Some = held until someone approves it (see routes/approvals.rs).
    pub hold: Option<Hold>,
    /// Some = premium-rate: the person pays (see routes/premium.rs).
    pub premium: Option<PremiumBatch>,
}

/// A premium-rate batch: which service, at what price and share.
#[derive(Debug, Clone)]
pub struct PremiumBatch {
    pub service_id: Uuid,
    pub keyword: String,
    pub price_cents: i32,
    pub share_bp: i32,
}

/// Who submitted a batch that waits for approval.
#[derive(Debug, Clone, Copy, Default)]
pub struct Hold {
    pub user_id: Option<Uuid>,
    pub key_id: Option<Uuid>,
}

/// Charges the credits and queues the messages. Returns the API response.
pub async fn queue_batch(
    state: &AppState,
    client_id: Uuid,
    idempotency_key: Option<String>,
    mut batch: NewBatch,
) -> Result<Value, AppError> {
    // Everything below happens in one transaction. If ANY step fails (for
    // example, not enough credits), the whole thing is cancelled ("rolled back")
    // automatically when `tx` is dropped without `commit()`.
    let mut tx = state.db.begin().await?;

    // a. Same Idempotency-Key as an earlier request? Return that batch instead
    //    of sending (and charging) twice.
    if let Some(key) = &idempotency_key {
        let existing: Option<(Uuid, i32, i64)> = sqlx::query_as(
            "SELECT id, total_messages, credits_charged FROM batches
             WHERE client_id = $1 AND idempotency_key = $2",
        )
        .bind(client_id)
        .bind(key)
        .fetch_optional(&mut *tx)
        .await?;

        if let Some((batch_id, total, charged)) = existing {
            return Ok(json!({
                "batch_id": batch_id,
                "status": "already_accepted",
                "messages": total,
                "credits_charged": charged,
                "note": "A request with this Idempotency-Key was already accepted; nothing new was sent."
            }));
        }
    }

    // b. Leave out recipients we must not message: platform-wide suppressions
    //    (hard bounces, spam complaints) and this company's opted-out contacts.
    //    They're not charged. The column name comes from our own code, never
    //    from the request, so `format!` is safe here.
    let column = contact_column(batch.channel);
    let all: Vec<String> = batch.messages.iter().map(|m| m.recipient.clone()).collect();
    let blocked: Vec<String> = sqlx::query_scalar(&format!(
        "SELECT recipient FROM suppressions WHERE channel = $1 AND recipient = ANY($2)
         UNION
         SELECT {column} FROM contacts
         WHERE client_id = $3 AND opted_out AND {column} = ANY($2)"
    ))
    .bind(batch.channel.as_str())
    .bind(&all)
    .bind(client_id)
    .fetch_all(&mut *tx)
    .await?;
    let blocked: HashSet<String> = blocked.into_iter().collect();
    if !blocked.is_empty() {
        batch.messages.retain(|m| !blocked.contains(&m.recipient));
    }
    if batch.messages.is_empty() {
        return Err(AppError::BadRequest(
            "every recipient is on the do-not-send list (opted out, bounced or complained)".into(),
        ));
    }

    let message_count = batch.messages.len() as i64;
    let total_credits: i64 = batch.messages.iter().map(|m| m.credits).sum();
    let first_price = batch.messages[0].credits;
    let uniform_price = batch.messages.iter().all(|m| m.credits == first_price);

    // c. Create the batch.
    let batch_id: Uuid = sqlx::query_scalar(
        "INSERT INTO batches
            (client_id, channel, sender_id, subject, body, total_messages, credits_charged, idempotency_key,
             body_html, from_address, wa_template_id, wa_params,
             premium_service_id, premium_keyword, premium_price_cents, premium_share_bp)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16)
         RETURNING id",
    )
    .bind(client_id)
    .bind(batch.channel.as_str())
    .bind(&batch.sender_id)
    .bind(&batch.subject)
    .bind(&batch.body)
    .bind(message_count as i32)
    .bind(total_credits)
    .bind(&idempotency_key)
    .bind(&batch.body_html)
    .bind(&batch.from_address)
    .bind(batch.wa_template_id)
    .bind(&batch.wa_params)
    .bind(batch.premium.as_ref().map(|p| p.service_id))
    .bind(batch.premium.as_ref().map(|p| p.keyword.clone()))
    .bind(batch.premium.as_ref().map(|p| p.price_cents))
    .bind(batch.premium.as_ref().map(|p| p.share_bp))
    .fetch_one(&mut *tx)
    .await
    .map_err(|err| {
        if is_unique_violation(&err) {
            // Two requests with the same key arrived at the same moment.
            AppError::Conflict("a request with this Idempotency-Key is already being processed".into())
        } else {
            AppError::from(err)
        }
    })?;

    // d. Take the credits. Returns InsufficientCredits (HTTP 402) if not enough.
    //    Free batches (premium-rate: the recipient pays) take nothing.
    let balance_after = if total_credits > 0 {
        credits::debit(
            &mut tx,
            client_id,
            batch.channel,
            total_credits,
            &batch_id.to_string(),
        )
        .await?
    } else {
        sqlx::query_scalar(&format!(
            "SELECT {} FROM clients WHERE id = $1",
            batch.channel.credits_column()
        ))
        .bind(client_id)
        .fetch_one(&mut *tx)
        .await?
    };

    // e. FAIR QUEUEING. Workers send the messages whose `next_attempt_at`
    //    is earliest. If we stamped all of a 1,000,000-message batch with
    //    "now", every company that sends after it would wait behind it.
    //    Instead each company has a "send rate" (messages per second, default
    //    CLIENT_SEND_RATE) and a cursor: the time its queue is booked until.
    //    A batch is spread out from the cursor at that rate, and the cursor
    //    moves to the end. A company sending 10 messages right after a big
    //    batch from someone else gets "now" and goes straight to the front.
    //    One UPDATE both reads and moves the cursor, so two batches from one
    //    company can never be booked into the same slot.
    //    URGENT messages (one-time codes, auto-replies) skip this: they're
    //    due right away, ahead of the company's own paced bulk sends.
    //    HELD batches (waiting for approval) aren't booked yet: approval does it.
    let (start, rate): (crate::timestamp::Timestamp, f64) = if batch.urgent || batch.hold.is_some()
    {
        sqlx::query_as("SELECT now(), 1000000000::float8")
            .fetch_one(&mut *tx)
            .await?
    } else {
        sqlx::query_as(
        "UPDATE clients
         SET queue_cursor = GREATEST(queue_cursor, now())
                            + make_interval(secs => $2::float8 / COALESCE(send_rate_per_second, $3))
         WHERE id = $1
         RETURNING queue_cursor - make_interval(secs => $2::float8 / COALESCE(send_rate_per_second, $3)),
                   COALESCE(send_rate_per_second, $3)::float8",
    )
    .bind(client_id)
    .bind(message_count as f64)
    .bind(state.config.client_send_rate as i32)
    .fetch_one(&mut *tx)
    .await?
    };

    // f. Queue one message per recipient — in ONE query, even for 50,000.
    //    UNNEST turns parallel lists into rows: (['+44..','+1..'], [1, 2]) ->
    //    ('+44..', 1), ('+1..', 2). WITH ORDINALITY numbers them 1, 2, 3...
    //    so message n is due at start + (n-1)/rate seconds.
    let mut recipients = Vec::with_capacity(batch.messages.len());
    let mut prices = Vec::with_capacity(batch.messages.len());
    let mut bodies = Vec::with_capacity(batch.messages.len());
    let mut subjects = Vec::with_capacity(batch.messages.len());
    let mut htmls = Vec::with_capacity(batch.messages.len());
    // Per-recipient WhatsApp values, as JSON text (a list of lists can't be a
    // plain SQL array when the inner lists differ in length).
    let mut wa_params = Vec::with_capacity(batch.messages.len());
    let mut link_ids = Vec::with_capacity(batch.messages.len());
    for m in batch.messages {
        link_ids.push(m.premium_link_id);
        wa_params.push(m.wa_params.map(|p| serde_json::Value::from(p).to_string()));
        recipients.push(m.recipient);
        prices.push(m.credits);
        bodies.push(m.body);
        subjects.push(m.subject);
        htmls.push(m.body_html);
    }
    sqlx::query(
        "INSERT INTO messages
            (batch_id, client_id, channel, recipient, credits, next_attempt_at,
             body_override, subject_override, body_html_override, wa_params, premium_link_id)
         SELECT $1, $2, $3, r.recipient, r.credits, $4 + make_interval(secs => (r.n - 1) / $5),
                r.body, r.subject, r.html,
                CASE WHEN r.wa IS NULL THEN NULL
                     ELSE ARRAY(SELECT jsonb_array_elements_text(r.wa::jsonb)) END,
                r.link
         FROM UNNEST($6::text[], $7::bigint[], $8::text[], $9::text[], $10::text[], $11::text[], $12::text[])
              WITH ORDINALITY AS r(recipient, credits, body, subject, html, wa, link, n)",
    )
    .bind(batch_id)
    .bind(client_id)
    .bind(batch.channel.as_str())
    .bind(start)
    .bind(rate)
    .bind(&recipients)
    .bind(&prices)
    .bind(&bodies)
    .bind(&subjects)
    .bind(&htmls)
    .bind(&wa_params)
    .bind(&link_ids)
    .execute(&mut *tx)
    .await?;

    // Held for approval: never due until approved ('infinity'), and the
    // company's approvers get a notification.
    if let Some(hold) = batch.hold {
        sqlx::query("UPDATE messages SET next_attempt_at = 'infinity' WHERE batch_id = $1")
            .bind(batch_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "UPDATE batches SET approval_status = 'pending', submitted_by_user = $2, submitted_by_key = $3
             WHERE id = $1",
        )
        .bind(batch_id)
        .bind(hold.user_id)
        .bind(hold.key_id)
        .execute(&mut *tx)
        .await?;
        sqlx::query("INSERT INTO notifications (client_id, kind, message) VALUES ($1, 'approval_needed', $2)")
            .bind(client_id)
            .bind(format!(
                "A {} send to {message_count} recipient(s) is waiting for approval (batch {batch_id}).",
                batch.channel.as_str()
            ))
            .execute(&mut *tx)
            .await?;
    }

    // g. Save everything for real.
    tx.commit().await?;

    tracing::info!(
        "client {client_id} queued {message_count} {} message(s), batch {batch_id}",
        batch.channel.as_str()
    );

    let mut skipped: Vec<&String> = blocked.iter().collect();
    skipped.sort();
    Ok(json!({
        "batch_id": batch_id,
        "status": if batch.hold.is_some() { "pending_approval" } else { "queued" },
        "messages": message_count,
        // Same price for every message? Then show it; personalised SMS can differ.
        "credits_per_message": if uniform_price { Some(first_price) } else { None },
        "credits_charged": total_credits,
        "balance_after": balance_after,
        "skipped": blocked.len(),
        "skipped_recipients": skipped.into_iter().take(20).collect::<Vec<_>>(),
    }))
}

/// Which contacts column holds this channel's address. Fixed text only.
pub fn contact_column(channel: Channel) -> &'static str {
    match channel {
        Channel::Sms | Channel::Whatsapp => "phone",
        Channel::Email => "email",
    }
}

/// Checks and normalises typed recipients. Reports ALL bad ones at once.
pub fn normalize_recipients(channel: Channel, raw: Vec<String>) -> Result<Vec<String>, AppError> {
    let mut good = Vec::with_capacity(raw.len());
    let mut bad = Vec::new();
    for value in raw {
        let normalized = match channel {
            Channel::Sms | Channel::Whatsapp => normalize_phone(&value),
            Channel::Email => normalize_email(&value),
        };
        match normalized {
            Some(v) => good.push(v),
            None => bad.push(value),
        }
    }
    if !bad.is_empty() {
        let what = match channel {
            Channel::Sms | Channel::Whatsapp => {
                "phone number(s). Use the international format with the country code, like +254712345678 (Kenyan numbers can also be written 0712345678)."
            }
            Channel::Email => "email address(es).",
        };
        return Err(AppError::BadRequest(format!(
            "{} invalid {what} First invalid: {}",
            bad.len(),
            bad.iter().take(10).cloned().collect::<Vec<_>>().join(", ")
        )));
    }
    let good = dedupe(good);
    if good.len() > MAX_DIRECT_RECIPIENTS {
        return Err(AppError::BadRequest(format!(
            "too many recipients ({}); the maximum per request is {MAX_DIRECT_RECIPIENTS}",
            good.len()
        )));
    }
    Ok(good)
}

// ---------------------------------------------------------------------------
// Step 1: resolve a request into messages
// ---------------------------------------------------------------------------

/// The SMS sender name for a send.
///
/// * `from` given: it must be one of the company's ACTIVE sender IDs (approved
///   by at least one network and not expired). Matched case-insensitively,
///   then sent exactly as registered.
/// * `from` left out: the company's default sender ID, or none at all (the
///   provider then uses the platform's shared sender).
pub async fn sender_for(
    state: &AppState,
    client_id: Uuid,
    from: Option<&str>,
) -> Result<Option<String>, AppError> {
    match from.map(str::trim) {
        Some(name) => {
            let registered: Option<String> = sqlx::query_scalar(
                "SELECT name FROM sender_ids
                 WHERE client_id = $1 AND upper(name) = upper($2) AND status = 'active'",
            )
            .bind(client_id)
            .bind(name)
            .fetch_optional(&state.db)
            .await?;
            registered.map(Some).ok_or_else(|| {
                AppError::BadRequest(format!(
                    "\"{name}\" isn't one of your active sender IDs (see GET /v1/sender-ids)"
                ))
            })
        }
        None => Ok(sqlx::query_scalar::<_, Option<String>>(
            "SELECT sender_id FROM clients WHERE id = $1",
        )
        .bind(client_id)
        .fetch_one(&state.db)
        .await?),
    }
}

/// The From address for an email send: `None` (the platform's address) when
/// not given; otherwise it must be an address on one of the company's
/// VERIFIED sending domains (see routes/email_domains.rs).
pub async fn email_from_for(
    state: &AppState,
    client_id: Uuid,
    from: Option<&str>,
) -> Result<Option<String>, AppError> {
    let Some(raw) = from else {
        return Ok(None);
    };
    let address = crate::validation::normalize_email(raw)
        .ok_or_else(|| AppError::BadRequest("from must be an email address".into()))?;
    let domain = address.rsplit('@').next().unwrap_or("");
    let verified: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM email_domains
                        WHERE client_id = $1 AND domain = $2 AND status = 'verified')",
    )
    .bind(client_id)
    .bind(domain)
    .fetch_one(&state.db)
    .await?;
    if !verified {
        return Err(AppError::BadRequest(format!(
            "{domain} isn't one of your verified sending domains (see GET /v1/email-domains)"
        )));
    }
    Ok(Some(address))
}

/// What to send, to whom. Stored as JSON for scheduled sends, so every field
/// must be plain data.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SendSpec {
    pub channel: Channel,
    /// Numbers (SMS) or addresses (email) typed directly.
    #[serde(default)]
    pub to: Vec<String>,
    /// Groups from the address book. Opted-out contacts are skipped.
    #[serde(default)]
    pub group_ids: Vec<Uuid>,
    /// A saved template. Use this OR `message`.
    pub template_id: Option<Uuid>,
    /// SMS text, or the plain-text body of an email.
    pub message: Option<String>,
    pub subject: Option<String>,
    pub html: Option<String>,
    /// Values for {{placeholders}}, the same for every recipient.
    #[serde(default)]
    pub variables: HashMap<String, String>,
    /// SMS: which of the company's ACTIVE sender IDs to send from (default:
    /// its default one). Email: an address on a verified sending domain
    /// (default: the platform's address). (`default` keeps schedules saved
    /// before this field existed readable.)
    #[serde(default)]
    pub from: Option<String>,
}

/// One recipient and, if they're in the address book, their values.
struct Recipient {
    address: String,
    values: HashMap<String, String>,
}

/// Turns a request into a priced, personalised batch. Charges nothing.
pub async fn resolve(
    state: &AppState,
    client_id: Uuid,
    spec: &SendSpec,
) -> Result<NewBatch, AppError> {
    validate_variables(&spec.variables)?;
    if spec.channel == Channel::Whatsapp {
        // WhatsApp needs a Meta-approved template: it has its own endpoint.
        return Err(AppError::BadRequest(
            "send WhatsApp messages with POST /v1/whatsapp (approved templates only)".into(),
        ));
    }

    // 1. The content: a saved template, or text in the request.
    let (subject_src, body_src, html_src) = match (spec.template_id, &spec.message) {
        (Some(template_id), None) => {
            if spec.subject.is_some() || spec.html.is_some() {
                return Err(AppError::BadRequest(
                    "with template_id, leave out subject and html: they come from the template"
                        .into(),
                ));
            }
            let row: Option<(String, Option<String>, String, Option<String>)> = sqlx::query_as(
                "SELECT channel, subject, body, body_html FROM templates WHERE id = $1 AND client_id = $2",
            )
            .bind(template_id)
            .bind(client_id)
            .fetch_optional(&state.db)
            .await?;
            let (channel, subject, body, html) =
                row.ok_or_else(|| AppError::NotFound("template not found".into()))?;
            if channel != spec.channel.as_str() {
                return Err(AppError::BadRequest(format!(
                    "that template is for {channel}, not {}",
                    spec.channel.as_str()
                )));
            }
            (subject, body, html)
        }
        (None, Some(message)) => (spec.subject.clone(), message.clone(), spec.html.clone()),
        _ => {
            return Err(AppError::BadRequest(
                "give either template_id or message (not both)".into(),
            ))
        }
    };
    check_content(
        spec.channel,
        subject_src.as_deref(),
        &body_src,
        html_src.as_deref(),
    )?;
    let bad_template = |e: String| AppError::BadRequest(e);
    let body_t = Template::parse(&body_src).map_err(bad_template)?;
    let subject_t = subject_src
        .as_deref()
        .map(Template::parse)
        .transpose()
        .map_err(bad_template)?;
    let html_t = html_src
        .as_deref()
        .map(Template::parse)
        .transpose()
        .map_err(bad_template)?;

    // 2. The recipients: typed ones first, then group members.
    let recipients = gather_recipients(state, client_id, spec).await?;

    // 3. Personalise and price each message.
    let globals = &spec.variables;
    let global_lookup = |key: &str| globals.get(key).cloned();
    let shared_body = body_t.render(&global_lookup, Escape::None);
    let shared_subject = subject_t
        .as_ref()
        .map(|t| t.render(&global_lookup, Escape::SingleLine));
    let shared_html = html_t
        .as_ref()
        .map(|t| t.render(&global_lookup, Escape::Html));
    let personalised = body_t.has_placeholders()
        || subject_t.as_ref().is_some_and(Template::has_placeholders)
        || html_t.as_ref().is_some_and(Template::has_placeholders);

    let mut messages = Vec::with_capacity(recipients.len());
    for r in recipients {
        let (body, subject, html) = if personalised {
            let lookup = |key: &str| r.values.get(key).or_else(|| globals.get(key)).cloned();
            (
                body_t.render(&lookup, Escape::None),
                subject_t
                    .as_ref()
                    .map(|t| t.render(&lookup, Escape::SingleLine)),
                html_t.as_ref().map(|t| t.render(&lookup, Escape::Html)),
            )
        } else {
            (
                shared_body.clone(),
                shared_subject.clone(),
                shared_html.clone(),
            )
        };
        check_rendered(spec.channel, &r.address, subject.as_deref(), &body)?;
        let credits = match spec.channel {
            Channel::Sms => sms_segments(&body),
            // (WhatsApp never gets here: `resolve` refuses it up front.)
            Channel::Email | Channel::Whatsapp => 1,
        };
        // Store per-message text only when it differs from the shared text.
        messages.push(NewMessage {
            recipient: r.address,
            credits,
            body: (body != shared_body).then_some(body),
            subject: subject.filter(|s| Some(s) != shared_subject.as_ref()),
            body_html: html.filter(|h| Some(h) != shared_html.as_ref()),
            wa_params: None,
            premium_link_id: None,
        });
    }

    // 4. The SMS sender name: the one asked for (if approved), else the default.
    let sender_id = match spec.channel {
        Channel::Sms => sender_for(state, client_id, spec.from.as_deref()).await?,
        Channel::Email | Channel::Whatsapp => None,
    };
    // Email: `from` is an address on one of the company's verified domains.
    let from_address = match spec.channel {
        Channel::Email => email_from_for(state, client_id, spec.from.as_deref()).await?,
        Channel::Sms | Channel::Whatsapp => None,
    };

    Ok(NewBatch {
        channel: spec.channel,
        sender_id,
        from_address,
        urgent: false,
        wa_template_id: None,
        wa_params: None,
        subject: shared_subject,
        body: shared_body,
        body_html: shared_html,
        messages,
        hold: None,
        premium: None,
    })
}

async fn gather_recipients(
    state: &AppState,
    client_id: Uuid,
    spec: &SendSpec,
) -> Result<Vec<Recipient>, AppError> {
    let column = contact_column(spec.channel);
    let typed = normalize_recipients(spec.channel, spec.to.clone())?;

    // Typed recipients who are also in the address book get their values,
    // so {{name}} works for them too.
    let known: Vec<(String, Option<String>, Option<String>, Value)> = if typed.is_empty() {
        Vec::new()
    } else {
        sqlx::query_as(&format!(
            "SELECT name, phone, email, attributes FROM contacts
             WHERE client_id = $1 AND {column} = ANY($2)"
        ))
        .bind(client_id)
        .bind(&typed)
        .fetch_all(&state.db)
        .await?
    };
    let mut known_values: HashMap<String, HashMap<String, String>> = HashMap::new();
    for (name, phone, email, attributes) in known {
        let address = match spec.channel {
            Channel::Sms | Channel::Whatsapp => phone.clone(),
            Channel::Email => email.clone(),
        };
        if let Some(address) = address {
            known_values.insert(
                address,
                contact_values(&name, phone.as_deref(), email.as_deref(), &attributes),
            );
        }
    }

    let mut seen = HashSet::new();
    let mut recipients = Vec::new();
    for address in typed {
        seen.insert(address.clone());
        let values = known_values.remove(&address).unwrap_or_else(|| {
            // Not in the address book: only {{phone}} / {{email}} is known.
            HashMap::from([(column.to_string(), address.clone())])
        });
        recipients.push(Recipient { address, values });
    }

    // Groups: every one must belong to this company.
    let group_ids = dedupe(spec.group_ids.clone());
    if !group_ids.is_empty() {
        let found: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM contact_groups WHERE client_id = $1 AND id = ANY($2)",
        )
        .bind(client_id)
        .bind(&group_ids)
        .fetch_one(&state.db)
        .await?;
        if found != group_ids.len() as i64 {
            return Err(AppError::NotFound(
                "one or more groups were not found".into(),
            ));
        }
        let members: Vec<(String, Option<String>, Option<String>, Value)> =
            sqlx::query_as(&format!(
                "SELECT DISTINCT ON (c.id) c.name, c.phone, c.email, c.attributes
             FROM contacts c JOIN contact_group_members m ON m.contact_id = c.id
             WHERE m.group_id = ANY($2) AND c.client_id = $1
               AND NOT c.opted_out AND c.{column} IS NOT NULL
             ORDER BY c.id
             LIMIT {}",
                MAX_RECIPIENTS_PER_SEND + 1
            ))
            .bind(client_id)
            .bind(&group_ids)
            .fetch_all(&state.db)
            .await?;
        for (name, phone, email, attributes) in members {
            let address = match spec.channel {
                Channel::Sms | Channel::Whatsapp => phone.clone(),
                Channel::Email => email.clone(),
            };
            let Some(address) = address else { continue };
            if seen.insert(address.clone()) {
                let values = contact_values(&name, phone.as_deref(), email.as_deref(), &attributes);
                recipients.push(Recipient { address, values });
            }
        }
    }

    if recipients.is_empty() {
        return Err(AppError::BadRequest(
            "no recipients: add numbers/addresses in \"to\", or groups that have members".into(),
        ));
    }
    if recipients.len() > MAX_RECIPIENTS_PER_SEND {
        return Err(AppError::BadRequest(format!(
            "this send would create more than {MAX_RECIPIENTS_PER_SEND} messages; split it into smaller groups"
        )));
    }
    Ok(recipients)
}

fn validate_variables(variables: &HashMap<String, String>) -> Result<(), AppError> {
    if variables.len() > MAX_VARIABLES {
        return Err(AppError::BadRequest(format!(
            "at most {MAX_VARIABLES} variables"
        )));
    }
    for (key, value) in variables {
        let key_ok = !key.is_empty()
            && key.len() <= 50
            && key
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'));
        if !key_ok || value.contains('\0') || value.chars().count() > MAX_VARIABLE_CHARS {
            return Err(AppError::BadRequest(format!(
                "variable \"{key}\": names use letters, digits, _ - . and values are up to {MAX_VARIABLE_CHARS} characters"
            )));
        }
    }
    Ok(())
}

/// Checks the content BEFORE personalisation (also used when saving templates).
pub fn check_content(
    channel: Channel,
    subject: Option<&str>,
    body: &str,
    html: Option<&str>,
) -> Result<(), AppError> {
    if body.contains('\0') {
        return Err(AppError::BadRequest(
            "message contains invalid characters".into(),
        ));
    }
    if body.trim().is_empty() {
        return Err(AppError::BadRequest("message cannot be empty".into()));
    }
    match channel {
        Channel::Sms => {
            if subject.is_some() || html.is_some() {
                return Err(AppError::BadRequest("SMS has no subject or html".into()));
            }
            if body.chars().count() > MAX_SMS_CHARS {
                return Err(AppError::BadRequest(format!(
                    "message is longer than {MAX_SMS_CHARS} characters"
                )));
            }
        }
        // WhatsApp text comes from approved templates (routes/whatsapp.rs).
        Channel::Whatsapp => {
            return Err(AppError::BadRequest(
                "send WhatsApp messages with POST /v1/whatsapp (approved templates only)".into(),
            ))
        }
        Channel::Email => {
            let subject = subject.map(str::trim).unwrap_or_default();
            if subject.is_empty() || subject.chars().count() > 200 {
                return Err(AppError::BadRequest(
                    "subject must be 1-200 characters".into(),
                ));
            }
            // SECURITY: a line break in the subject could add email headers.
            if subject.chars().any(|c| c.is_control()) {
                return Err(AppError::BadRequest(
                    "subject cannot contain line breaks or control characters".into(),
                ));
            }
            if body.chars().count() > MAX_EMAIL_BODY_CHARS {
                return Err(AppError::BadRequest(format!(
                    "body must be 1-{MAX_EMAIL_BODY_CHARS} characters"
                )));
            }
            if let Some(html) = html {
                if html.contains('\0')
                    || html.trim().is_empty()
                    || html.chars().count() > MAX_EMAIL_HTML_CHARS
                {
                    return Err(AppError::BadRequest(format!(
                        "html must be 1-{MAX_EMAIL_HTML_CHARS} characters with no invalid characters"
                    )));
                }
            }
        }
    }
    Ok(())
}

/// Checks one recipient's message AFTER personalisation.
fn check_rendered(
    channel: Channel,
    recipient: &str,
    subject: Option<&str>,
    body: &str,
) -> Result<(), AppError> {
    if body.trim().is_empty() {
        return Err(AppError::BadRequest(format!(
            "the message for {recipient} is empty after filling in placeholders"
        )));
    }
    match channel {
        Channel::Sms if body.chars().count() > MAX_SMS_CHARS => Err(AppError::BadRequest(format!(
            "the message for {recipient} is longer than {MAX_SMS_CHARS} characters after filling in placeholders"
        ))),
        Channel::Email if subject.map(str::trim).unwrap_or_default().is_empty() => {
            Err(AppError::BadRequest(format!(
                "the subject for {recipient} is empty after filling in placeholders"
            )))
        }
        _ => Ok(()),
    }
}
