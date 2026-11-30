//! The address book: contacts and groups.
//!
//!   POST   /v1/contacts                 add one contact
//!   POST   /v1/contacts/import          add or update up to 10,000 at once
//!   GET    /v1/contacts                 list / search (?search= ?group_id= ?opted_out=)
//!   GET    /v1/contacts/{id}            one contact, with its groups
//!   PATCH  /v1/contacts/{id}            edit (including opting out)
//!   DELETE /v1/contacts/{id}
//!   POST   /v1/groups  GET /v1/groups   create / list (with member counts)
//!   PATCH  /v1/groups/{id}  DELETE /v1/groups/{id}
//!   POST   /v1/groups/{id}/members      add contacts to a group
//!   DELETE /v1/groups/{id}/members      remove contacts from a group
//!
//! Every query includes `client_id`, so one company can never see or touch
//! another company's contacts, even by guessing ids.

use std::collections::HashMap;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::auth::Member;
use crate::error::{is_unique_violation, AppError};
use crate::permissions::perm;
use crate::timestamp::Timestamp;
use crate::validation::{dedupe, normalize_email, normalize_phone};
use crate::AppState;

const MAX_IMPORT: usize = 10_000;
const MAX_ATTRIBUTES: usize = 30;

#[derive(Serialize, sqlx::FromRow)]
pub struct ContactView {
    id: Uuid,
    name: String,
    phone: Option<String>,
    email: Option<String>,
    attributes: Value,
    opted_out: bool,
    created_at: Timestamp,
    updated_at: Timestamp,
}

const CONTACT_COLUMNS: &str =
    "id, name, phone, email, attributes, opted_out, created_at, updated_at";

/// A contact as typed by the customer, checked and normalised.
struct CleanContact {
    name: String,
    phone: Option<String>,
    email: Option<String>,
    attributes: Value,
}

fn clean_contact(
    name: Option<&str>,
    phone: Option<&str>,
    email: Option<&str>,
    attributes: Option<&HashMap<String, Value>>,
) -> Result<CleanContact, String> {
    let name = name.unwrap_or_default().trim().to_string();
    if name.chars().count() > 200 || name.chars().any(|c| c.is_control()) {
        return Err("name must be up to 200 characters, on one line".into());
    }
    let phone = match phone.map(str::trim).filter(|p| !p.is_empty()) {
        Some(raw) => Some(normalize_phone(raw).ok_or_else(|| {
            format!("invalid phone \"{raw}\": use a number like 0712345678 or +254712345678")
        })?),
        None => None,
    };
    let email = match email.map(str::trim).filter(|e| !e.is_empty()) {
        Some(raw) => Some(normalize_email(raw).ok_or_else(|| format!("invalid email \"{raw}\""))?),
        None => None,
    };
    if phone.is_none() && email.is_none() {
        return Err("a contact needs a phone number or an email address".into());
    }
    let mut clean_attrs = serde_json::Map::new();
    if let Some(attrs) = attributes {
        if attrs.len() > MAX_ATTRIBUTES {
            return Err(format!("at most {MAX_ATTRIBUTES} attributes per contact"));
        }
        for (key, value) in attrs {
            let key_ok = !key.is_empty()
                && key.len() <= 50
                && key
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'));
            // Only simple values: they're for filling in {{placeholders}}.
            let value_ok = match value {
                Value::String(s) => s.chars().count() <= 1_000 && !s.contains('\0'),
                Value::Number(_) | Value::Bool(_) | Value::Null => true,
                _ => false,
            };
            if !key_ok || !value_ok {
                return Err(format!(
                    "attribute \"{key}\": names use letters, digits, _ - . and values must be text (up to 1,000 characters), numbers or true/false"
                ));
            }
            clean_attrs.insert(key.clone(), value.clone());
        }
    }
    Ok(CleanContact {
        name,
        phone,
        email,
        attributes: Value::Object(clean_attrs),
    })
}

fn contact_conflict(err: sqlx::Error) -> AppError {
    if is_unique_violation(&err) {
        AppError::Conflict("another contact already has this phone number or email".into())
    } else {
        err.into()
    }
}

/// 404 unless every group belongs to this company.
async fn check_groups(
    state: &AppState,
    client_id: Uuid,
    group_ids: &[Uuid],
) -> Result<(), AppError> {
    if group_ids.is_empty() {
        return Ok(());
    }
    let found: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM contact_groups WHERE client_id = $1 AND id = ANY($2)",
    )
    .bind(client_id)
    .bind(group_ids)
    .fetch_one(&state.db)
    .await?;
    if found != group_ids.len() as i64 {
        return Err(AppError::NotFound(
            "one or more groups were not found".into(),
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Contacts
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateContact {
    name: Option<String>,
    phone: Option<String>,
    email: Option<String>,
    attributes: Option<HashMap<String, Value>>,
    #[serde(default)]
    group_ids: Vec<Uuid>,
}

pub async fn create_contact(
    client: Member<perm::ContactsManage>,
    State(state): State<AppState>,
    Json(req): Json<CreateContact>,
) -> Result<(StatusCode, Json<ContactView>), AppError> {
    let c = clean_contact(
        req.name.as_deref(),
        req.phone.as_deref(),
        req.email.as_deref(),
        req.attributes.as_ref(),
    )
    .map_err(AppError::BadRequest)?;
    let group_ids = dedupe(req.group_ids);
    check_groups(&state, client.client_id, &group_ids).await?;

    let mut tx = state.db.begin().await?;
    let contact = sqlx::query_as::<_, ContactView>(&format!(
        "INSERT INTO contacts (client_id, name, phone, email, attributes)
         VALUES ($1, $2, $3, $4, $5) RETURNING {CONTACT_COLUMNS}"
    ))
    .bind(client.client_id)
    .bind(&c.name)
    .bind(&c.phone)
    .bind(&c.email)
    .bind(&c.attributes)
    .fetch_one(&mut *tx)
    .await
    .map_err(contact_conflict)?;
    if !group_ids.is_empty() {
        sqlx::query(
            "INSERT INTO contact_group_members (group_id, contact_id)
             SELECT g, $2 FROM UNNEST($1::uuid[]) AS g ON CONFLICT DO NOTHING",
        )
        .bind(&group_ids)
        .bind(contact.id)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(contact)))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImportRow {
    name: Option<String>,
    phone: Option<String>,
    email: Option<String>,
    attributes: Option<HashMap<String, Value>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImportRequest {
    contacts: Vec<ImportRow>,
    /// Also add every imported contact to this group.
    group_id: Option<Uuid>,
}

/// Adds new contacts and updates existing ones (matched by phone, or by email
/// for contacts without a phone). Bad rows are reported, not fatal.
pub async fn import_contacts(
    client: Member<perm::ContactsManage>,
    State(state): State<AppState>,
    Json(req): Json<ImportRequest>,
) -> Result<Json<Value>, AppError> {
    if req.contacts.is_empty() || req.contacts.len() > MAX_IMPORT {
        return Err(AppError::BadRequest(format!(
            "send 1-{MAX_IMPORT} contacts per import"
        )));
    }
    if let Some(group_id) = req.group_id {
        check_groups(&state, client.client_id, &[group_id]).await?;
    }

    // Check every row; later duplicates of the same phone/email win, so a
    // row can't be applied twice in one statement.
    let mut invalid = Vec::new();
    let mut by_phone: HashMap<String, CleanContact> = HashMap::new();
    let mut by_email: HashMap<String, CleanContact> = HashMap::new();
    let mut order_phone = Vec::new();
    let mut order_email = Vec::new();
    for (i, row) in req.contacts.iter().enumerate() {
        match clean_contact(
            row.name.as_deref(),
            row.phone.as_deref(),
            row.email.as_deref(),
            row.attributes.as_ref(),
        ) {
            Ok(c) => match c.phone.clone() {
                Some(phone) => {
                    if by_phone.insert(phone.clone(), c).is_none() {
                        order_phone.push(phone);
                    }
                }
                None => {
                    let email = c.email.clone().unwrap_or_default();
                    if by_email.insert(email.clone(), c).is_none() {
                        order_email.push(email);
                    }
                }
            },
            Err(reason) => invalid.push(json!({ "row": i + 1, "reason": reason })),
        }
    }

    let mut tx = state.db.begin().await?;
    let mut created = 0i64;
    let mut updated = 0i64;
    let mut ids: Vec<Uuid> = Vec::new();

    // Parallel lists for UNNEST: one bulk statement per kind, not one per row.
    // `xmax = 0` is PostgreSQL's way of telling a fresh INSERT from an UPDATE.
    for (key_column, order, map) in [
        ("phone", &order_phone, &by_phone),
        ("email", &order_email, &by_email),
    ] {
        if order.is_empty() {
            continue;
        }
        let rows: Vec<&CleanContact> = order.iter().map(|k| &map[k]).collect();
        let names: Vec<String> = rows.iter().map(|c| c.name.clone()).collect();
        let phones: Vec<Option<String>> = rows.iter().map(|c| c.phone.clone()).collect();
        let emails: Vec<Option<String>> = rows.iter().map(|c| c.email.clone()).collect();
        let attrs: Vec<Value> = rows.iter().map(|c| c.attributes.clone()).collect();
        // `key_column` is "phone" or "email" from the line above, never input.
        let result: Vec<(Uuid, bool)> = sqlx::query_as(&format!(
            "INSERT INTO contacts (client_id, name, phone, email, attributes)
             SELECT $1, r.name, r.phone, r.email, r.attributes
             FROM UNNEST($2::text[], $3::text[], $4::text[], $5::jsonb[]) AS r(name, phone, email, attributes)
             ON CONFLICT (client_id, {key_column}) WHERE {key_column} IS NOT NULL DO UPDATE
               SET name = CASE WHEN EXCLUDED.name <> '' THEN EXCLUDED.name ELSE contacts.name END,
                   phone = COALESCE(EXCLUDED.phone, contacts.phone),
                   email = COALESCE(EXCLUDED.email, contacts.email),
                   attributes = contacts.attributes || EXCLUDED.attributes,
                   updated_at = now()
             RETURNING id, (xmax = 0)"
        ))
        .bind(client.client_id)
        .bind(&names)
        .bind(&phones)
        .bind(&emails)
        .bind(&attrs)
        .fetch_all(&mut *tx)
        .await
        .map_err(|err| {
            if is_unique_violation(&err) {
                AppError::Conflict(
                    "an email in this import already belongs to a different contact (with another phone number); fix that row and import again".into(),
                )
            } else {
                err.into()
            }
        })?;
        for (id, inserted) in result {
            if inserted {
                created += 1;
            } else {
                updated += 1;
            }
            ids.push(id);
        }
    }

    if let Some(group_id) = req.group_id {
        sqlx::query(
            "INSERT INTO contact_group_members (group_id, contact_id)
             SELECT $1, c FROM UNNEST($2::uuid[]) AS c ON CONFLICT DO NOTHING",
        )
        .bind(group_id)
        .bind(&ids)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;

    let invalid_count = invalid.len();
    invalid.truncate(100);
    Ok(Json(json!({
        "created": created,
        "updated": updated,
        "invalid": invalid_count,
        "invalid_rows": invalid,
    })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContactSearch {
    /// Matches name, phone or email (case-insensitive, part of the text).
    search: Option<String>,
    group_id: Option<Uuid>,
    opted_out: Option<bool>,
    limit: Option<i64>,
    offset: Option<i64>,
}

pub async fn list_contacts(
    client: Member<perm::ContactsManage>,
    State(state): State<AppState>,
    Query(q): Query<ContactSearch>,
) -> Result<Json<Value>, AppError> {
    let limit = q.limit.unwrap_or(50).clamp(1, 200);
    let offset = q.offset.unwrap_or(0).max(0);
    // "%" and "_" typed by the user are matched literally, not as wildcards.
    let pattern = q
        .search
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| {
            format!(
                "%{}%",
                s.replace('\\', "\\\\")
                    .replace('%', "\\%")
                    .replace('_', "\\_")
            )
        });
    let filter = "c.client_id = $1
        AND ($2::text IS NULL OR c.name ILIKE $2 OR c.phone ILIKE $2 OR c.email ILIKE $2)
        AND ($3::uuid IS NULL OR EXISTS (SELECT 1 FROM contact_group_members m
                                         WHERE m.contact_id = c.id AND m.group_id = $3))
        AND ($4::bool IS NULL OR c.opted_out = $4)";
    let total: i64 = sqlx::query_scalar(&format!("SELECT COUNT(*) FROM contacts c WHERE {filter}"))
        .bind(client.client_id)
        .bind(&pattern)
        .bind(q.group_id)
        .bind(q.opted_out)
        .fetch_one(&state.db)
        .await?;
    let contacts = sqlx::query_as::<_, ContactView>(&format!(
        "SELECT {} FROM contacts c WHERE {filter}
         ORDER BY c.created_at DESC, c.id LIMIT $5 OFFSET $6",
        CONTACT_COLUMNS
            .split(", ")
            .map(|col| format!("c.{col}"))
            .collect::<Vec<_>>()
            .join(", ")
    ))
    .bind(client.client_id)
    .bind(&pattern)
    .bind(q.group_id)
    .bind(q.opted_out)
    .bind(limit)
    .bind(offset)
    .fetch_all(&state.db)
    .await?;
    Ok(Json(json!({ "total": total, "contacts": contacts })))
}

pub async fn get_contact(
    client: Member<perm::ContactsManage>,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, AppError> {
    let contact = sqlx::query_as::<_, ContactView>(&format!(
        "SELECT {CONTACT_COLUMNS} FROM contacts WHERE id = $1 AND client_id = $2"
    ))
    .bind(id)
    .bind(client.client_id)
    .fetch_optional(&state.db)
    .await?
    .ok_or_else(|| AppError::NotFound("contact not found".into()))?;
    let groups: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT g.id, g.name FROM contact_groups g
         JOIN contact_group_members m ON m.group_id = g.id
         WHERE m.contact_id = $1 ORDER BY g.name",
    )
    .bind(id)
    .fetch_all(&state.db)
    .await?;
    let mut body = serde_json::to_value(contact).map_err(|e| AppError::Internal(e.to_string()))?;
    body["groups"] = json!(groups
        .into_iter()
        .map(|(id, name)| json!({ "id": id, "name": name }))
        .collect::<Vec<_>>());
    Ok(Json(body))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateContact {
    name: Option<String>,
    phone: Option<String>,
    email: Option<String>,
    /// Replaces ALL attributes.
    attributes: Option<HashMap<String, Value>>,
    opted_out: Option<bool>,
}

pub async fn update_contact(
    client: Member<perm::ContactsManage>,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(req): Json<UpdateContact>,
) -> Result<Json<ContactView>, AppError> {
    let current = sqlx::query_as::<_, ContactView>(&format!(
        "SELECT {CONTACT_COLUMNS} FROM contacts WHERE id = $1 AND client_id = $2"
    ))
    .bind(id)
    .bind(client.client_id)
    .fetch_optional(&state.db)
    .await?
    .ok_or_else(|| AppError::NotFound("contact not found".into()))?;

    // Merge the changes into the current values, then check the result as a
    // whole (e.g. removing the phone is fine only if there's an email).
    let current_attrs: HashMap<String, Value> =
        serde_json::from_value(current.attributes.clone()).unwrap_or_default();
    let c = clean_contact(
        Some(req.name.as_deref().unwrap_or(&current.name)),
        req.phone.as_deref().or(current.phone.as_deref()),
        req.email.as_deref().or(current.email.as_deref()),
        Some(req.attributes.as_ref().unwrap_or(&current_attrs)),
    )
    .map_err(AppError::BadRequest)?;

    let contact = sqlx::query_as::<_, ContactView>(&format!(
        "UPDATE contacts SET name = $3, phone = $4, email = $5, attributes = $6,
                opted_out = COALESCE($7, opted_out), updated_at = now()
         WHERE id = $1 AND client_id = $2 RETURNING {CONTACT_COLUMNS}"
    ))
    .bind(id)
    .bind(client.client_id)
    .bind(&c.name)
    .bind(&c.phone)
    .bind(&c.email)
    .bind(&c.attributes)
    .bind(req.opted_out)
    .fetch_one(&state.db)
    .await
    .map_err(contact_conflict)?;
    Ok(Json(contact))
}

pub async fn delete_contact(
    client: Member<perm::ContactsManage>,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, AppError> {
    let deleted = sqlx::query("DELETE FROM contacts WHERE id = $1 AND client_id = $2")
        .bind(id)
        .bind(client.client_id)
        .execute(&state.db)
        .await?;
    if deleted.rows_affected() == 0 {
        return Err(AppError::NotFound("contact not found".into()));
    }
    Ok(StatusCode::NO_CONTENT)
}

// ---------------------------------------------------------------------------
// Groups
// ---------------------------------------------------------------------------

#[derive(Serialize, sqlx::FromRow)]
pub struct GroupView {
    id: Uuid,
    name: String,
    description: String,
    members: i64,
    created_at: Timestamp,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GroupRequest {
    name: Option<String>,
    description: Option<String>,
}

fn clean_group_name(name: &str) -> Result<String, AppError> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 100 || name.chars().any(|c| c.is_control()) {
        return Err(AppError::BadRequest(
            "group name must be 1-100 characters".into(),
        ));
    }
    Ok(name.to_string())
}

fn group_conflict(err: sqlx::Error) -> AppError {
    if is_unique_violation(&err) {
        AppError::Conflict("a group with this name already exists".into())
    } else {
        err.into()
    }
}

pub async fn create_group(
    client: Member<perm::ContactsManage>,
    State(state): State<AppState>,
    Json(req): Json<GroupRequest>,
) -> Result<(StatusCode, Json<GroupView>), AppError> {
    let name = clean_group_name(req.name.as_deref().unwrap_or_default())?;
    let description = req.description.unwrap_or_default();
    if description.chars().count() > 500 {
        return Err(AppError::BadRequest(
            "description must be up to 500 characters".into(),
        ));
    }
    let group = sqlx::query_as::<_, GroupView>(
        "INSERT INTO contact_groups (client_id, name, description) VALUES ($1, $2, $3)
         RETURNING id, name, description, 0::bigint AS members, created_at",
    )
    .bind(client.client_id)
    .bind(&name)
    .bind(&description)
    .fetch_one(&state.db)
    .await
    .map_err(group_conflict)?;
    Ok((StatusCode::CREATED, Json(group)))
}

pub async fn list_groups(
    client: Member<perm::ContactsManage>,
    State(state): State<AppState>,
) -> Result<Json<Vec<GroupView>>, AppError> {
    let groups = sqlx::query_as::<_, GroupView>(
        "SELECT g.id, g.name, g.description, COUNT(m.contact_id) AS members, g.created_at
         FROM contact_groups g LEFT JOIN contact_group_members m ON m.group_id = g.id
         WHERE g.client_id = $1
         GROUP BY g.id ORDER BY lower(g.name)",
    )
    .bind(client.client_id)
    .fetch_all(&state.db)
    .await?;
    Ok(Json(groups))
}

pub async fn update_group(
    client: Member<perm::ContactsManage>,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(req): Json<GroupRequest>,
) -> Result<Json<Value>, AppError> {
    let name = req.name.as_deref().map(clean_group_name).transpose()?;
    if req
        .description
        .as_ref()
        .is_some_and(|d| d.chars().count() > 500)
    {
        return Err(AppError::BadRequest(
            "description must be up to 500 characters".into(),
        ));
    }
    let result = sqlx::query(
        "UPDATE contact_groups SET name = COALESCE($3, name), description = COALESCE($4, description)
         WHERE id = $1 AND client_id = $2",
    )
    .bind(id)
    .bind(client.client_id)
    .bind(&name)
    .bind(&req.description)
    .execute(&state.db)
    .await
    .map_err(group_conflict)?;
    if result.rows_affected() == 0 {
        return Err(AppError::NotFound("group not found".into()));
    }
    Ok(Json(json!({ "updated": true })))
}

/// Deletes the group only; its contacts stay in the address book.
pub async fn delete_group(
    client: Member<perm::ContactsManage>,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, AppError> {
    let deleted = sqlx::query("DELETE FROM contact_groups WHERE id = $1 AND client_id = $2")
        .bind(id)
        .bind(client.client_id)
        .execute(&state.db)
        .await?;
    if deleted.rows_affected() == 0 {
        return Err(AppError::NotFound("group not found".into()));
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MembersRequest {
    contact_ids: Vec<Uuid>,
}

pub async fn add_members(
    client: Member<perm::ContactsManage>,
    State(state): State<AppState>,
    Path(group_id): Path<Uuid>,
    Json(req): Json<MembersRequest>,
) -> Result<Json<Value>, AppError> {
    check_members_request(&req)?;
    check_groups(&state, client.client_id, &[group_id]).await?;
    // Only this company's contacts can be added: the SELECT filters by client.
    let added = sqlx::query(
        "INSERT INTO contact_group_members (group_id, contact_id)
         SELECT $1, c.id FROM contacts c WHERE c.client_id = $2 AND c.id = ANY($3)
         ON CONFLICT DO NOTHING",
    )
    .bind(group_id)
    .bind(client.client_id)
    .bind(&req.contact_ids)
    .execute(&state.db)
    .await?;
    Ok(Json(json!({ "added": added.rows_affected() })))
}

pub async fn remove_members(
    client: Member<perm::ContactsManage>,
    State(state): State<AppState>,
    Path(group_id): Path<Uuid>,
    Json(req): Json<MembersRequest>,
) -> Result<Json<Value>, AppError> {
    check_members_request(&req)?;
    check_groups(&state, client.client_id, &[group_id]).await?;
    let removed = sqlx::query(
        "DELETE FROM contact_group_members WHERE group_id = $1 AND contact_id = ANY($2)",
    )
    .bind(group_id)
    .bind(&req.contact_ids)
    .execute(&state.db)
    .await?;
    Ok(Json(json!({ "removed": removed.rows_affected() })))
}

fn check_members_request(req: &MembersRequest) -> Result<(), AppError> {
    if req.contact_ids.is_empty() || req.contact_ids.len() > MAX_IMPORT {
        return Err(AppError::BadRequest(format!(
            "send 1-{MAX_IMPORT} contact_ids"
        )));
    }
    Ok(())
}
