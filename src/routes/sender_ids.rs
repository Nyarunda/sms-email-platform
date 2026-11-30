//! Sender IDs: the brand name an SMS shows instead of a number ("STEMIC").
//!
//! In Kenya each mobile network approves a sender ID separately, and approvals
//! expire. The flow:
//!
//! 1. The company applies (`POST /v1/sender-ids`): the name, transactional or
//!    promotional, which networks, and a sample message. It starts as a draft.
//! 2. It uploads supporting documents (certificate of incorporation,
//!    authorisation letter...), then submits.
//! 3. Staff pass the application to the networks and record each network's
//!    decision (`POST /admin/sender-ids/{id}/networks/{network}`), with the
//!    network's reference and the approval's expiry date.
//! 4. Approved by at least one network = ACTIVE: the company can send from it,
//!    and the first active one becomes the default automatically.
//! 5. 30 days before an approval expires the company is reminded; when the
//!    last approval runs out the sender ID becomes EXPIRED and stops working.
//!
//! Company endpoints (people only; API keys can't apply):
//!   GET    /v1/sender-ids                              list (any member)
//!   POST   /v1/sender-ids                              apply (draft)
//!   POST   /v1/sender-ids/{id}/documents               upload one file (raw body)
//!   DELETE /v1/sender-ids/{id}/documents/{doc_id}
//!   POST   /v1/sender-ids/{id}/submit
//!   POST   /v1/sender-ids/{id}/default                 send from this one by default
//!   DELETE /v1/sender-ids/{id}                         withdraw
//! Staff endpoints (account managers: assigned companies only):
//!   GET    /admin/sender-ids?status=submitted          review queue
//!   GET    /admin/sender-ids/{id}
//!   GET    /admin/sender-ids/{id}/documents/{doc_id}   download a file
//!   POST   /admin/sender-ids/{id}/networks/{network}   record a decision

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::audit::{self, Actor};
use crate::auth::{Member, Staff};
use crate::error::{is_unique_violation, AppError};
use crate::permissions::{perm, staff_perm};
use crate::timestamp::Timestamp;
use crate::AppState;

pub const NETWORKS: [&str; 4] = ["safaricom", "airtel", "telkom", "equitel"];
const DOCUMENT_KINDS: [&str; 5] = [
    "certificate_of_incorporation",
    "authorisation_letter",
    "kra_pin",
    "id_document",
    "other",
];
/// Under the 2 MB request limit, with room for headers.
const MAX_DOCUMENT_BYTES: usize = 1_500_000;
const MAX_DOCUMENTS: i64 = 10;
const MAX_APPLICATIONS_OPEN: i64 = 20;
/// Remind the company this long before an approval expires.
const REMIND_DAYS_BEFORE: i32 = 30;

// ---------------------------------------------------------------------------
// Views
// ---------------------------------------------------------------------------

#[derive(Serialize, sqlx::FromRow)]
struct NetworkView {
    network: String,
    status: String,
    reference: Option<String>,
    decided_at: Option<Timestamp>,
    expires_at: Option<Timestamp>,
}

#[derive(Serialize, sqlx::FromRow)]
struct DocumentView {
    id: Uuid,
    kind: String,
    filename: String,
    content_type: String,
    size_bytes: i32,
    sha256: String,
    uploaded_at: Timestamp,
}

#[derive(sqlx::FromRow)]
struct SenderRow {
    id: Uuid,
    client_id: Uuid,
    name: String,
    purpose: String,
    status: String,
    sample_message: String,
    staff_note: Option<String>,
    is_default: bool,
    submitted_at: Option<Timestamp>,
    created_at: Timestamp,
}

const SENDER_COLUMNS: &str = "id, client_id, name, purpose, status, sample_message, staff_note, is_default, submitted_at, created_at";

async fn view(state: &AppState, row: SenderRow) -> Result<Value, AppError> {
    let networks: Vec<NetworkView> = sqlx::query_as(
        "SELECT network, status, reference, decided_at, expires_at
         FROM sender_id_networks WHERE sender_id = $1 ORDER BY network",
    )
    .bind(row.id)
    .fetch_all(&state.db)
    .await?;
    let documents: Vec<DocumentView> = sqlx::query_as(
        "SELECT id, kind, filename, content_type, size_bytes, sha256, uploaded_at
         FROM sender_id_documents WHERE sender_id = $1 ORDER BY uploaded_at",
    )
    .bind(row.id)
    .fetch_all(&state.db)
    .await?;
    Ok(json!({
        "id": row.id, "client_id": row.client_id, "name": row.name, "purpose": row.purpose,
        "status": row.status, "sample_message": row.sample_message, "staff_note": row.staff_note,
        "is_default": row.is_default, "submitted_at": row.submitted_at, "created_at": row.created_at,
        "networks": networks, "documents": documents,
    }))
}

/// A company's own sender ID (404 for anyone else's, so ids can't be probed).
async fn load_own(state: &AppState, client_id: Uuid, id: Uuid) -> Result<SenderRow, AppError> {
    let sql = format!("SELECT {SENDER_COLUMNS} FROM sender_ids WHERE id = $1 AND client_id = $2");
    sqlx::query_as::<_, SenderRow>(&sql)
        .bind(id)
        .bind(client_id)
        .fetch_optional(&state.db)
        .await?
        .ok_or_else(|| AppError::NotFound("sender ID not found".into()))
}

async fn load_any(state: &AppState, id: Uuid) -> Result<SenderRow, AppError> {
    let sql = format!("SELECT {SENDER_COLUMNS} FROM sender_ids WHERE id = $1");
    sqlx::query_as::<_, SenderRow>(&sql)
        .bind(id)
        .fetch_optional(&state.db)
        .await?
        .ok_or_else(|| AppError::NotFound("sender ID not found".into()))
}

fn forget_cached_logins(state: &AppState, client_id: Uuid) {
    // The default sender name is part of the cached login (auth.rs).
    state
        .security
        .client_cache
        .remove_where(|p| p.client_id == client_id);
}

/// Works out the overall status from the networks' decisions, and keeps the
/// company's default sender in step. Returns the new status.
///
/// Rules: any current approval -> active; else any pending -> submitted;
/// else any expired -> expired; else rejected. Drafts and withdrawn ones
/// are never changed here.
async fn refresh_status(
    tx: &mut Transaction<'_, Postgres>,
    sender_id: Uuid,
) -> Result<String, AppError> {
    let (client_id, current, name, is_default): (Uuid, String, String, bool) = sqlx::query_as(
        "SELECT client_id, status, name, is_default FROM sender_ids WHERE id = $1 FOR UPDATE",
    )
    .bind(sender_id)
    .fetch_one(&mut **tx)
    .await?;
    if matches!(current.as_str(), "draft" | "withdrawn") {
        return Ok(current);
    }
    let (approved, pending, expired): (i64, i64, i64) = sqlx::query_as(
        "SELECT COUNT(*) FILTER (WHERE status = 'approved' AND (expires_at IS NULL OR expires_at > now())),
                COUNT(*) FILTER (WHERE status = 'pending'),
                COUNT(*) FILTER (WHERE status = 'expired'
                                 OR (status = 'approved' AND expires_at <= now()))
         FROM sender_id_networks WHERE sender_id = $1",
    )
    .bind(sender_id)
    .fetch_one(&mut **tx)
    .await?;
    let status = if approved > 0 {
        "active"
    } else if pending > 0 {
        "submitted"
    } else if expired > 0 {
        "expired"
    } else {
        "rejected"
    };
    sqlx::query("UPDATE sender_ids SET status = $2, updated_at = now() WHERE id = $1")
        .bind(sender_id)
        .bind(status)
        .execute(&mut **tx)
        .await?;

    if status == "active" {
        // The company's first working sender ID becomes its default.
        let has_default: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM sender_ids WHERE client_id = $1 AND is_default)",
        )
        .bind(client_id)
        .fetch_one(&mut **tx)
        .await?;
        if !has_default {
            set_default(tx, client_id, sender_id, &name).await?;
        }
    } else if is_default {
        // A sender ID that stopped working can't stay the default.
        clear_default(tx, client_id).await?;
    }
    Ok(status.to_string())
}

async fn set_default(
    tx: &mut Transaction<'_, Postgres>,
    client_id: Uuid,
    sender_id: Uuid,
    name: &str,
) -> Result<(), AppError> {
    sqlx::query("UPDATE sender_ids SET is_default = FALSE WHERE client_id = $1 AND is_default")
        .bind(client_id)
        .execute(&mut **tx)
        .await?;
    sqlx::query("UPDATE sender_ids SET is_default = TRUE WHERE id = $1")
        .bind(sender_id)
        .execute(&mut **tx)
        .await?;
    // clients.sender_id is the cached default that every send reads.
    sqlx::query("UPDATE clients SET sender_id = $2 WHERE id = $1")
        .bind(client_id)
        .bind(name)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

async fn clear_default(
    tx: &mut Transaction<'_, Postgres>,
    client_id: Uuid,
) -> Result<(), AppError> {
    sqlx::query("UPDATE sender_ids SET is_default = FALSE WHERE client_id = $1 AND is_default")
        .bind(client_id)
        .execute(&mut **tx)
        .await?;
    sqlx::query("UPDATE clients SET sender_id = NULL WHERE id = $1")
        .bind(client_id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

async fn notify(
    tx: &mut Transaction<'_, Postgres>,
    client_id: Uuid,
    message: &str,
) -> Result<(), AppError> {
    sqlx::query(
        "INSERT INTO notifications (client_id, kind, message) VALUES ($1, 'sender_id', $2)",
    )
    .bind(client_id)
    .bind(message)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Company side
// ---------------------------------------------------------------------------

pub async fn list(
    client: Member<perm::AccountRead>,
    State(state): State<AppState>,
) -> Result<Json<Vec<Value>>, AppError> {
    let sql = format!(
        "SELECT {SENDER_COLUMNS} FROM sender_ids WHERE client_id = $1 AND status <> 'withdrawn'
         ORDER BY is_default DESC, created_at DESC"
    );
    let rows = sqlx::query_as::<_, SenderRow>(&sql)
        .bind(client.client_id)
        .fetch_all(&state.db)
        .await?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        out.push(view(&state, row).await?);
    }
    Ok(Json(out))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Apply {
    name: String,
    purpose: String,
    networks: Vec<String>,
    sample_message: String,
}

pub async fn apply(
    client: Member<perm::SenderIdsManage>,
    State(state): State<AppState>,
    Json(req): Json<Apply>,
) -> Result<(StatusCode, Json<Value>), AppError> {
    let name = req.name.trim().to_string();
    let valid_name =
        (3..=11).contains(&name.len()) && name.chars().all(|c| c.is_ascii_alphanumeric());
    if !valid_name {
        return Err(AppError::BadRequest(
            "name must be 3-11 letters or digits, no spaces (a network rule)".into(),
        ));
    }
    if !matches!(req.purpose.as_str(), "transactional" | "promotional") {
        return Err(AppError::BadRequest(
            "purpose must be transactional (alerts, OTPs, receipts) or promotional (marketing)"
                .into(),
        ));
    }
    let networks = crate::validation::dedupe(
        req.networks
            .iter()
            .map(|n| n.trim().to_ascii_lowercase())
            .collect(),
    );
    if networks.is_empty() || networks.iter().any(|n| !NETWORKS.contains(&n.as_str())) {
        return Err(AppError::BadRequest(format!(
            "networks must be one or more of: {}",
            NETWORKS.join(", ")
        )));
    }
    let sample = req.sample_message.trim();
    if sample.is_empty() || sample.chars().count() > 918 {
        return Err(AppError::BadRequest(
            "sample_message must be 1-918 characters: a real example of what you'll send".into(),
        ));
    }
    let open: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sender_ids WHERE client_id = $1 AND status IN ('draft', 'submitted')",
    )
    .bind(client.client_id)
    .fetch_one(&state.db)
    .await?;
    if open >= MAX_APPLICATIONS_OPEN {
        return Err(AppError::BadRequest(format!(
            "at most {MAX_APPLICATIONS_OPEN} applications can be open at once"
        )));
    }

    let mut tx = state.db.begin().await?;
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO sender_ids (client_id, name, purpose, sample_message, created_by)
         VALUES ($1, $2, $3, $4, $5) RETURNING id",
    )
    .bind(client.client_id)
    .bind(&name)
    .bind(&req.purpose)
    .bind(sample)
    .bind(client.user().map(|(id, _)| id))
    .fetch_one(&mut *tx)
    .await
    .map_err(|err| {
        if is_unique_violation(&err) {
            AppError::Conflict(format!("you already have a sender ID called {name}"))
        } else {
            err.into()
        }
    })?;
    sqlx::query(
        "INSERT INTO sender_id_networks (sender_id, network) SELECT $1, n FROM UNNEST($2::text[]) AS n",
    )
    .bind(id)
    .bind(&networks)
    .execute(&mut *tx)
    .await?;
    audit::record(
        &mut *tx,
        client.audit_actor(),
        Some(client.client_id),
        "sender_id.apply",
        json!({ "sender_id": id, "name": name, "purpose": req.purpose, "networks": networks }),
    )
    .await?;
    tx.commit().await?;

    let row = load_own(&state, client.client_id, id).await?;
    Ok((StatusCode::CREATED, Json(view(&state, row).await?)))
}

/// Checks a file really is what its type says, by its first bytes.
fn looks_like(content_type: &str, bytes: &[u8]) -> bool {
    match content_type {
        "application/pdf" => bytes.starts_with(b"%PDF-"),
        "image/png" => bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
        "image/jpeg" => bytes.starts_with(&[0xFF, 0xD8, 0xFF]),
        _ => false,
    }
}

fn header_text<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
}

/// Upload one document as the raw request body:
///   Content-Type: application/pdf | image/png | image/jpeg
///   X-Document-Kind: certificate_of_incorporation | authorisation_letter | kra_pin | id_document | other
///   X-Filename: certificate.pdf
pub async fn upload_document(
    client: Member<perm::SenderIdsManage>,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<(StatusCode, Json<Value>), AppError> {
    let sender = load_own(&state, client.client_id, id).await?;
    if !matches!(sender.status.as_str(), "draft" | "rejected") {
        return Err(AppError::Conflict(
            "documents can only be changed before submitting (or after a rejection)".into(),
        ));
    }
    let content_type = header_text(&headers, header::CONTENT_TYPE.as_str())
        .map(|v| {
            v.split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase()
        })
        .unwrap_or_default();
    if !matches!(
        content_type.as_str(),
        "application/pdf" | "image/png" | "image/jpeg"
    ) {
        return Err(AppError::BadRequest(
            "Content-Type must be application/pdf, image/png or image/jpeg".into(),
        ));
    }
    let kind = header_text(&headers, "x-document-kind").unwrap_or("");
    if !DOCUMENT_KINDS.contains(&kind) {
        return Err(AppError::BadRequest(format!(
            "X-Document-Kind must be one of: {}",
            DOCUMENT_KINDS.join(", ")
        )));
    }
    // Keep only safe characters: the name is shown to staff and used in downloads.
    let filename: String = header_text(&headers, "x-filename")
        .unwrap_or("")
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ' '))
        .take(200)
        .collect();
    let filename = filename.trim().to_string();
    if filename.is_empty() {
        return Err(AppError::BadRequest("X-Filename is required".into()));
    }
    if body.is_empty() || body.len() > MAX_DOCUMENT_BYTES {
        return Err(AppError::BadRequest(format!(
            "documents must be 1 byte to {} KB",
            MAX_DOCUMENT_BYTES / 1000
        )));
    }
    if !looks_like(&content_type, &body) {
        return Err(AppError::BadRequest(
            "the file's contents don't match its Content-Type".into(),
        ));
    }
    let count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM sender_id_documents WHERE sender_id = $1")
            .bind(id)
            .fetch_one(&state.db)
            .await?;
    if count >= MAX_DOCUMENTS {
        return Err(AppError::BadRequest(format!(
            "at most {MAX_DOCUMENTS} documents per application"
        )));
    }

    let sha256 = hex::encode(Sha256::digest(&body));
    let doc_id: Uuid = sqlx::query_scalar(
        "INSERT INTO sender_id_documents
             (sender_id, kind, filename, content_type, size_bytes, sha256, content, uploaded_by)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8) RETURNING id",
    )
    .bind(id)
    .bind(kind)
    .bind(&filename)
    .bind(&content_type)
    .bind(body.len() as i32)
    .bind(&sha256)
    .bind(body.as_ref())
    .bind(client.user().map(|(id, _)| id))
    .fetch_one(&state.db)
    .await?;
    audit::record(
        &state.db,
        client.audit_actor(),
        Some(client.client_id),
        "sender_id.document_upload",
        json!({ "sender_id": id, "document_id": doc_id, "kind": kind, "sha256": sha256 }),
    )
    .await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({ "id": doc_id, "kind": kind, "filename": filename, "sha256": sha256 })),
    ))
}

pub async fn delete_document(
    client: Member<perm::SenderIdsManage>,
    State(state): State<AppState>,
    Path((id, doc_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<Value>, AppError> {
    let sender = load_own(&state, client.client_id, id).await?;
    if !matches!(sender.status.as_str(), "draft" | "rejected") {
        return Err(AppError::Conflict(
            "documents can only be changed before submitting (or after a rejection)".into(),
        ));
    }
    let deleted = sqlx::query("DELETE FROM sender_id_documents WHERE id = $1 AND sender_id = $2")
        .bind(doc_id)
        .bind(id)
        .execute(&state.db)
        .await?;
    if deleted.rows_affected() == 0 {
        return Err(AppError::NotFound("document not found".into()));
    }
    Ok(Json(json!({ "deleted": true })))
}

pub async fn submit(
    client: Member<perm::SenderIdsManage>,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, AppError> {
    let sender = load_own(&state, client.client_id, id).await?;
    if !matches!(sender.status.as_str(), "draft" | "rejected") {
        return Err(AppError::Conflict(format!(
            "this application is {} and can't be submitted",
            sender.status
        )));
    }
    let documents: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM sender_id_documents WHERE sender_id = $1")
            .bind(id)
            .fetch_one(&state.db)
            .await?;
    if documents == 0 {
        return Err(AppError::BadRequest(
            "upload at least one supporting document first (e.g. certificate of incorporation)"
                .into(),
        ));
    }
    let mut tx = state.db.begin().await?;
    // A resubmission asks the networks that said no to look again.
    sqlx::query(
        "UPDATE sender_id_networks SET status = 'pending', decided_by = NULL, decided_at = NULL
         WHERE sender_id = $1 AND status = 'rejected'",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "UPDATE sender_ids SET status = 'submitted', submitted_at = now(), staff_note = NULL, updated_at = now()
         WHERE id = $1",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?;
    audit::record(
        &mut *tx,
        client.audit_actor(),
        Some(client.client_id),
        "sender_id.submit",
        json!({ "sender_id": id, "name": sender.name }),
    )
    .await?;
    tx.commit().await?;
    let row = load_own(&state, client.client_id, id).await?;
    Ok(Json(view(&state, row).await?))
}

pub async fn make_default(
    client: Member<perm::SenderIdsManage>,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, AppError> {
    let sender = load_own(&state, client.client_id, id).await?;
    if sender.status != "active" {
        return Err(AppError::Conflict(
            "only an active (approved) sender ID can be the default".into(),
        ));
    }
    let mut tx = state.db.begin().await?;
    set_default(&mut tx, client.client_id, id, &sender.name).await?;
    audit::record(
        &mut *tx,
        client.audit_actor(),
        Some(client.client_id),
        "sender_id.default",
        json!({ "sender_id": id, "name": sender.name }),
    )
    .await?;
    tx.commit().await?;
    forget_cached_logins(&state, client.client_id);
    Ok(Json(json!({ "default": sender.name })))
}

pub async fn withdraw(
    client: Member<perm::SenderIdsManage>,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, AppError> {
    let sender = load_own(&state, client.client_id, id).await?;
    if sender.status == "withdrawn" {
        return Err(AppError::NotFound("sender ID not found".into()));
    }
    let mut tx = state.db.begin().await?;
    sqlx::query(
        "UPDATE sender_ids SET status = 'withdrawn', is_default = FALSE, updated_at = now() WHERE id = $1",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?;
    if sender.is_default {
        clear_default(&mut tx, client.client_id).await?;
    }
    audit::record(
        &mut *tx,
        client.audit_actor(),
        Some(client.client_id),
        "sender_id.withdraw",
        json!({ "sender_id": id, "name": sender.name }),
    )
    .await?;
    tx.commit().await?;
    forget_cached_logins(&state, client.client_id);
    Ok(Json(json!({ "withdrawn": true })))
}

// ---------------------------------------------------------------------------
// Staff side
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QueueParams {
    status: Option<String>,
    limit: Option<i64>,
}

pub async fn review_queue(
    staff: Staff<staff_perm::ReviewSenderIds>,
    State(state): State<AppState>,
    Query(params): Query<QueueParams>,
) -> Result<Json<Vec<Value>>, AppError> {
    let status = params.status.unwrap_or_else(|| "submitted".into());
    let limit = params.limit.unwrap_or(50).clamp(1, 200);
    // Account managers see only their companies; the filter is in SQL.
    let sql = format!(
        "SELECT {} FROM sender_ids s
         WHERE s.status = $1
           AND ($2 OR EXISTS (SELECT 1 FROM account_manager_clients a
                              WHERE a.staff_id = $3 AND a.client_id = s.client_id))
         ORDER BY s.submitted_at NULLS LAST, s.created_at
         LIMIT $4",
        SENDER_COLUMNS
            .split(", ")
            .map(|c| format!("s.{c}"))
            .collect::<Vec<_>>()
            .join(", ")
    );
    let rows = sqlx::query_as::<_, SenderRow>(&sql)
        .bind(&status)
        .bind(staff.role.sees_all_clients())
        .bind(staff.id)
        .bind(limit)
        .fetch_all(&state.db)
        .await?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        out.push(view(&state, row).await?);
    }
    Ok(Json(out))
}

pub async fn staff_get(
    staff: Staff<staff_perm::ReviewSenderIds>,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, AppError> {
    let row = load_any(&state, id).await?;
    staff.ensure_client_access(&state.db, row.client_id).await?;
    Ok(Json(view(&state, row).await?))
}

pub async fn download_document(
    staff: Staff<staff_perm::ReviewSenderIds>,
    State(state): State<AppState>,
    Path((id, doc_id)): Path<(Uuid, Uuid)>,
) -> Result<Response, AppError> {
    let row = load_any(&state, id).await?;
    staff.ensure_client_access(&state.db, row.client_id).await?;
    let doc: Option<(String, String, Vec<u8>)> = sqlx::query_as(
        "SELECT filename, content_type, content FROM sender_id_documents WHERE id = $1 AND sender_id = $2",
    )
    .bind(doc_id)
    .bind(id)
    .fetch_optional(&state.db)
    .await?;
    let (filename, content_type, content) =
        doc.ok_or_else(|| AppError::NotFound("document not found".into()))?;
    // `attachment`: the browser saves the file instead of opening it on our origin.
    let disposition = format!("attachment; filename=\"{filename}\"");
    let mut response = content.into_response();
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(&content_type).map_err(|e| AppError::Internal(e.to_string()))?,
    );
    headers.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&disposition).map_err(|e| AppError::Internal(e.to_string()))?,
    );
    Ok(response)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Decision {
    /// "approved" or "rejected".
    decision: String,
    /// The network's or aggregator's reference.
    reference: Option<String>,
    /// When the approval runs out, e.g. "2027-12-01T00:00:00+03:00".
    expires_at: Option<String>,
    /// Shown to the company (e.g. why it was rejected).
    note: Option<String>,
}

pub async fn decide(
    staff: Staff<staff_perm::ReviewSenderIds>,
    State(state): State<AppState>,
    Path((id, network)): Path<(Uuid, String)>,
    Json(req): Json<Decision>,
) -> Result<Json<Value>, AppError> {
    let sender = load_any(&state, id).await?;
    staff
        .ensure_client_access(&state.db, sender.client_id)
        .await?;
    if !matches!(
        sender.status.as_str(),
        "submitted" | "active" | "expired" | "rejected"
    ) {
        return Err(AppError::Conflict(format!(
            "a {} application can't be decided; the company must submit it first",
            sender.status
        )));
    }
    if !matches!(req.decision.as_str(), "approved" | "rejected") {
        return Err(AppError::BadRequest(
            "decision must be approved or rejected".into(),
        ));
    }
    let expires_at = match req.expires_at.as_deref() {
        None => None,
        Some(text) => {
            let at = Timestamp::parse_rfc3339(text).ok_or_else(|| {
                AppError::BadRequest("expires_at must be like 2027-12-01T00:00:00+03:00".into())
            })?;
            if at <= Timestamp::now() {
                return Err(AppError::BadRequest(
                    "expires_at must be in the future".into(),
                ));
            }
            Some(at)
        }
    };
    if req.decision == "rejected" && expires_at.is_some() {
        return Err(AppError::BadRequest(
            "a rejection has no expiry date".into(),
        ));
    }
    let reference = req
        .reference
        .as_deref()
        .map(str::trim)
        .filter(|r| !r.is_empty());
    let note = req.note.as_deref().map(str::trim).filter(|n| !n.is_empty());
    if reference.is_some_and(|r| r.len() > 100) || note.is_some_and(|n| n.chars().count() > 1000) {
        return Err(AppError::BadRequest(
            "reference (100) or note (1000 characters) is too long".into(),
        ));
    }

    let mut tx = state.db.begin().await?;
    let updated = sqlx::query(
        "UPDATE sender_id_networks
         SET status = $3, reference = COALESCE($4, reference), decided_by = $5, decided_at = now(),
             expires_at = $6, expiry_reminded_at = NULL
         WHERE sender_id = $1 AND network = $2",
    )
    .bind(id)
    .bind(&network)
    .bind(&req.decision)
    .bind(reference)
    .bind(staff.id)
    .bind(expires_at)
    .execute(&mut *tx)
    .await?;
    if updated.rows_affected() == 0 {
        return Err(AppError::NotFound(format!(
            "this application didn't include the {network} network"
        )));
    }
    if let Some(note) = note {
        sqlx::query("UPDATE sender_ids SET staff_note = $2 WHERE id = $1")
            .bind(id)
            .bind(note)
            .execute(&mut *tx)
            .await?;
    }
    let status = refresh_status(&mut tx, id).await?;
    notify(
        &mut tx,
        sender.client_id,
        &format!(
            "Sender ID {}: {} {}. It is now {status}.",
            sender.name, network, req.decision
        ),
    )
    .await?;
    audit::record(
        &mut *tx,
        staff.audit_actor(),
        Some(sender.client_id),
        "sender_id.decision",
        json!({ "sender_id": id, "network": network, "decision": req.decision,
                "reference": reference, "expires_at": expires_at, "status": status }),
    )
    .await?;
    tx.commit().await?;
    forget_cached_logins(&state, sender.client_id);

    let row = load_any(&state, id).await?;
    Ok(Json(view(&state, row).await?))
}

// ---------------------------------------------------------------------------
// Expiry (runs every minute from the alerts loop)
// ---------------------------------------------------------------------------

/// Reminds companies about approvals expiring within 30 days, and closes
/// approvals that have run out. Public so the tests can run it.
/// Returns (reminders sent, approvals expired).
pub async fn check_expiries(state: &AppState) -> Result<(u64, u64), AppError> {
    let mut tx = state.db.begin().await?;
    let reminded: Vec<(Uuid, String, String, Timestamp)> = sqlx::query_as(
        "UPDATE sender_id_networks n SET expiry_reminded_at = now()
         FROM sender_ids s
         WHERE s.id = n.sender_id AND s.status = 'active'
           AND n.status = 'approved' AND n.expiry_reminded_at IS NULL
           AND n.expires_at > now() AND n.expires_at <= now() + make_interval(days => $1)
         RETURNING s.client_id, s.name, n.network, n.expires_at",
    )
    .bind(REMIND_DAYS_BEFORE)
    .fetch_all(&mut *tx)
    .await?;
    for (client_id, name, network, expires_at) in &reminded {
        notify(
            &mut tx,
            *client_id,
            &format!(
                "Sender ID {name} expires on {network} at {}. Ask us to renew it to keep sending from it.",
                expires_at.to_rfc3339()
            ),
        )
        .await?;
    }

    let expired: Vec<Uuid> = sqlx::query_scalar(
        "UPDATE sender_id_networks SET status = 'expired'
         WHERE status = 'approved' AND expires_at <= now()
         RETURNING sender_id",
    )
    .fetch_all(&mut *tx)
    .await?;
    let mut affected = expired.clone();
    affected.sort();
    affected.dedup();
    let mut clients = Vec::new();
    for sender_id in affected {
        let before: (Uuid, String) =
            sqlx::query_as("SELECT client_id, name FROM sender_ids WHERE id = $1")
                .bind(sender_id)
                .fetch_one(&mut *tx)
                .await?;
        let status = refresh_status(&mut tx, sender_id).await?;
        if status == "expired" {
            notify(
                &mut tx,
                before.0,
                &format!("Sender ID {} has expired on every network and can't be used until it's renewed.", before.1),
            )
            .await?;
        }
        clients.push(before.0);
    }
    tx.commit().await?;
    for client_id in clients {
        forget_cached_logins(state, client_id);
    }
    if !reminded.is_empty() || !expired.is_empty() {
        audit::record(
            &state.db,
            Actor::System,
            None,
            "sender_id.expiry_check",
            json!({ "reminders": reminded.len(), "expired_approvals": expired.len() }),
        )
        .await?;
    }
    Ok((reminded.len() as u64, expired.len() as u64))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_are_checked_by_their_first_bytes() {
        assert!(looks_like("application/pdf", b"%PDF-1.7 ..."));
        assert!(!looks_like("application/pdf", b"<html>"));
        assert!(looks_like("image/png", b"\x89PNG\r\n\x1a\nrest"));
        assert!(looks_like("image/jpeg", &[0xFF, 0xD8, 0xFF, 0xE0]));
        assert!(!looks_like("image/jpeg", b"%PDF-"));
        assert!(!looks_like("text/html", b"%PDF-"));
    }
}
