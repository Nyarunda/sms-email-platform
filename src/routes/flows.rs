//! USSD menus and surveys ("flows"; the engine is in src/flow.rs).
//!
//! Company:
//!   GET|POST /v1/flows                     list / create (starts as a draft)
//!   GET|PATCH|DELETE /v1/flows/{id}        view / edit or go live / delete
//!   POST /v1/flows/{id}/simulate           try it without a phone (free)
//!   POST /v1/flows/{id}/send               SMS survey: text the first question
//!   GET  /v1/flows/{id}/sessions           who answered what
//!   GET  /v1/flows/{id}/results            counts per answer
//!   GET  /v1/ussd-codes                    this company's USSD codes
//!   POST /v1/ussd-codes/assign             choose which menu a code runs
//! Staff:
//!   GET|POST /admin/ussd-codes             add codes, give them to companies
//! Africa's Talking:
//!   POST /webhooks/africastalking-ussd/{secret}
//!
//! USSD BILLING: each session costs USSD_SESSION_CREDITS SMS credits, taken
//! when it starts. Out of credits = "service not available".
//!
//! SMS SURVEYS: questions are sent FROM a number replies can reach: one of the
//! company's dedicated numbers, or a shared shortcode where it has a keyword
//! (then people answer "ACME 2"). Each question and reply-screen is an SMS,
//! charged like any other. A person answers one survey per company at a time;
//! surveys left unanswered for 3 days (USSD: 5 minutes) count as abandoned.

use std::collections::{BTreeMap, HashMap};

use axum::extract::{Path, Query, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Form, Json};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::audit;
use crate::auth::{Member, Staff};
use crate::credits;
use crate::error::{is_unique_violation, AppError};
use crate::flow::{Flow, Screen, Session, SMS_SCREEN, USSD_SCREEN};
use crate::models::Channel;
use crate::permissions::{perm, staff_perm, ClientPermission};
use crate::sending::{self, NewBatch, NewMessage};
use crate::sms_segments::sms_segments;
use crate::timestamp::Timestamp;
use crate::AppState;

const MAX_SURVEY_RECIPIENTS: usize = 5_000;

fn limit_for(kind: &str) -> usize {
    if kind == "ussd" {
        USSD_SCREEN
    } else {
        SMS_SCREEN
    }
}

// ---------------------------------------------------------------------------
// Building flows
// ---------------------------------------------------------------------------

#[derive(Serialize, sqlx::FromRow)]
pub struct FlowView {
    id: Uuid,
    name: String,
    kind: String,
    status: String,
    definition: Value,
    created_at: Timestamp,
    updated_at: Timestamp,
}

#[derive(Serialize, sqlx::FromRow)]
pub struct FlowSummary {
    id: Uuid,
    name: String,
    kind: String,
    status: String,
    sessions: i64,
    completed: i64,
    updated_at: Timestamp,
}

const FLOW_COLUMNS: &str = "id, name, kind, status, definition, created_at, updated_at";

async fn load(state: &AppState, client_id: Uuid, id: Uuid) -> Result<FlowView, AppError> {
    let sql = format!("SELECT {FLOW_COLUMNS} FROM flows WHERE id = $1 AND client_id = $2");
    sqlx::query_as::<_, FlowView>(&sql)
        .bind(id)
        .bind(client_id)
        .fetch_optional(&state.db)
        .await?
        .ok_or_else(|| AppError::NotFound("flow not found".into()))
}

fn parse(kind: &str, definition: &Value) -> Result<Flow, AppError> {
    Flow::parse(definition, limit_for(kind))
        .map_err(|problem| AppError::BadRequest(format!("definition: {problem}")))
}

fn check_name(name: &str) -> Result<String, AppError> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 100 || name.chars().any(char::is_control) {
        return Err(AppError::BadRequest("name must be 1-100 characters".into()));
    }
    Ok(name.to_string())
}

pub async fn list(
    client: Member<perm::BatchesRead>,
    State(state): State<AppState>,
) -> Result<Json<Vec<FlowSummary>>, AppError> {
    let rows = sqlx::query_as::<_, FlowSummary>(
        "SELECT f.id, f.name, f.kind, f.status, f.updated_at,
                COUNT(s.id) AS sessions,
                COUNT(s.id) FILTER (WHERE s.status = 'completed') AS completed
         FROM flows f LEFT JOIN flow_sessions s ON s.flow_id = f.id
         WHERE f.client_id = $1
         GROUP BY f.id ORDER BY f.name",
    )
    .bind(client.client_id)
    .fetch_all(&state.db)
    .await?;
    Ok(Json(rows))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewFlow {
    name: String,
    /// ussd | survey
    kind: String,
    definition: Value,
}

pub async fn create(
    client: Member<perm::FlowsManage>,
    State(state): State<AppState>,
    Json(req): Json<NewFlow>,
) -> Result<(StatusCode, Json<FlowView>), AppError> {
    let name = check_name(&req.name)?;
    if !matches!(req.kind.as_str(), "ussd" | "survey") {
        return Err(AppError::BadRequest("kind must be ussd or survey".into()));
    }
    let flow = parse(&req.kind, &req.definition)?;
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO flows (client_id, name, kind, definition) VALUES ($1, $2, $3, $4) RETURNING id",
    )
    .bind(client.client_id)
    .bind(&name)
    .bind(&req.kind)
    .bind(serde_json::to_value(&flow).map_err(|e| AppError::Internal(e.to_string()))?)
    .fetch_one(&state.db)
    .await
    .map_err(|err| {
        if is_unique_violation(&err) {
            AppError::Conflict(format!("you already have a flow called {name}"))
        } else {
            err.into()
        }
    })?;
    audit::record(
        &state.db,
        client.audit_actor(),
        Some(client.client_id),
        "flow.create",
        json!({ "flow_id": id, "name": name, "kind": req.kind }),
    )
    .await?;
    Ok((
        StatusCode::CREATED,
        Json(load(&state, client.client_id, id).await?),
    ))
}

pub async fn get_one(
    client: Member<perm::BatchesRead>,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<FlowView>, AppError> {
    Ok(Json(load(&state, client.client_id, id).await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateFlow {
    name: Option<String>,
    definition: Option<Value>,
    /// live | closed
    status: Option<String>,
}

/// Edits may happen while live: people part-way through a removed screen
/// are told the service changed and to start again.
pub async fn update(
    client: Member<perm::FlowsManage>,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(req): Json<UpdateFlow>,
) -> Result<Json<FlowView>, AppError> {
    let current = load(&state, client.client_id, id).await?;
    let name = req.name.as_deref().map(check_name).transpose()?;
    let definition = match &req.definition {
        Some(definition) => Some(
            serde_json::to_value(parse(&current.kind, definition)?)
                .map_err(|e| AppError::Internal(e.to_string()))?,
        ),
        None => None,
    };
    if let Some(status) = &req.status {
        if !matches!(status.as_str(), "live" | "closed") {
            return Err(AppError::BadRequest("status must be live or closed".into()));
        }
    }
    let mut tx = state.db.begin().await?;
    sqlx::query(
        "UPDATE flows SET name = COALESCE($3, name), definition = COALESCE($4, definition),
                          status = COALESCE($5, status), updated_at = now()
         WHERE id = $1 AND client_id = $2",
    )
    .bind(id)
    .bind(client.client_id)
    .bind(&name)
    .bind(&definition)
    .bind(&req.status)
    .execute(&mut *tx)
    .await
    .map_err(|err| {
        if is_unique_violation(&err) {
            AppError::Conflict("you already have a flow with that name".into())
        } else {
            err.into()
        }
    })?;
    if req.status.as_deref() == Some("closed") {
        // Closing a survey stops it: unanswered ones are abandoned.
        sqlx::query(
            "UPDATE flow_sessions SET status = 'abandoned', updated_at = now()
             WHERE flow_id = $1 AND status = 'active'",
        )
        .bind(id)
        .execute(&mut *tx)
        .await?;
    }
    audit::record(
        &mut *tx,
        client.audit_actor(),
        Some(client.client_id),
        "flow.update",
        json!({ "flow_id": id, "name": name, "status": req.status, "definition_changed": definition.is_some() }),
    )
    .await?;
    tx.commit().await?;
    Ok(Json(load(&state, client.client_id, id).await?))
}

/// Only flows nobody has used: otherwise close them (answers are kept).
pub async fn delete(
    client: Member<perm::FlowsManage>,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, AppError> {
    load(&state, client.client_id, id).await?;
    let result = sqlx::query(
        "DELETE FROM flows f WHERE f.id = $1 AND f.client_id = $2
           AND NOT EXISTS (SELECT 1 FROM flow_sessions s WHERE s.flow_id = f.id)
           AND NOT EXISTS (SELECT 1 FROM ussd_codes c WHERE c.flow_id = f.id)",
    )
    .bind(id)
    .bind(client.client_id)
    .execute(&state.db)
    .await?;
    if result.rows_affected() == 0 {
        return Err(AppError::Conflict(
            "this flow has answers or runs on a USSD code: close it instead".into(),
        ));
    }
    audit::record(
        &state.db,
        client.audit_actor(),
        Some(client.client_id),
        "flow.delete",
        json!({ "flow_id": id }),
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Simulate {
    /// Leave out to start; then send back the `session` you were given.
    session: Option<Session>,
    input: Option<String>,
}

/// Runs the flow exactly as a phone would see it, without charging or
/// storing anything. Works on drafts too.
pub async fn simulate(
    client: Member<perm::FlowsManage>,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(req): Json<Simulate>,
) -> Result<Json<Value>, AppError> {
    let current = load(&state, client.client_id, id).await?;
    let limit = limit_for(&current.kind);
    let flow = parse(&current.kind, &current.definition)?;
    let (session, screen) = match (req.session, req.input) {
        (None, _) => flow.begin(limit),
        (Some(mut session), Some(input)) => {
            if input.chars().count() > 200 {
                return Err(AppError::BadRequest("input is too long".into()));
            }
            let screen = flow.step(&mut session, &input, limit);
            (session, screen)
        }
        (Some(session), None) => {
            let screen = flow.screen(&session, limit);
            (session, screen)
        }
    };
    Ok(Json(json!({
        "text": screen.text,
        "end": screen.end,
        // What a USSD phone would receive.
        "ussd": ussd_text(&screen),
        "session": session,
    })))
}

// ---------------------------------------------------------------------------
// Answers
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
pub struct SessionFilter {
    status: Option<String>,
    limit: Option<i64>,
}

#[derive(Serialize, sqlx::FromRow)]
pub struct SessionView {
    id: i64,
    channel: String,
    phone: String,
    status: String,
    answers: Value,
    steps: i32,
    started_at: Timestamp,
    completed_at: Option<Timestamp>,
}

pub async fn sessions(
    client: Member<perm::BatchesRead>,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Query(filter): Query<SessionFilter>,
) -> Result<Json<Vec<SessionView>>, AppError> {
    load(&state, client.client_id, id).await?;
    let rows = sqlx::query_as::<_, SessionView>(
        "SELECT id, channel, phone, status, answers, steps, started_at, completed_at
         FROM flow_sessions
         WHERE flow_id = $1 AND client_id = $2 AND ($3::text IS NULL OR status = $3)
         ORDER BY started_at DESC LIMIT $4",
    )
    .bind(id)
    .bind(client.client_id)
    .bind(&filter.status)
    .bind(filter.limit.unwrap_or(100).clamp(1, 1000))
    .fetch_all(&state.db)
    .await?;
    Ok(Json(rows))
}

/// Sessions by status, and for each saved answer the 20 commonest values.
pub async fn results(
    client: Member<perm::BatchesRead>,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, AppError> {
    load(&state, client.client_id, id).await?;
    let by_status: Vec<(String, i64)> = sqlx::query_as(
        "SELECT status, COUNT(*) FROM flow_sessions WHERE flow_id = $1 GROUP BY status",
    )
    .bind(id)
    .fetch_all(&state.db)
    .await?;
    let counts: Vec<(String, String, i64)> = sqlx::query_as(
        "SELECT kv.key, kv.value, COUNT(*)
         FROM flow_sessions s, jsonb_each_text(s.answers) AS kv
         WHERE s.flow_id = $1
         GROUP BY kv.key, kv.value
         ORDER BY kv.key, COUNT(*) DESC, kv.value",
    )
    .bind(id)
    .fetch_all(&state.db)
    .await?;
    let mut answers: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    let mut distinct: HashMap<String, usize> = HashMap::new();
    for (key, value, count) in counts {
        *distinct.entry(key.clone()).or_default() += 1;
        let list = answers.entry(key).or_default();
        if list.len() < 20 {
            list.push(json!({ "value": value, "count": count }));
        }
    }
    let answers: BTreeMap<String, Value> = answers
        .into_iter()
        .map(|(key, top)| {
            let total = distinct.get(&key).copied().unwrap_or(0);
            (key, json!({ "distinct_values": total, "top": top }))
        })
        .collect();
    let status: HashMap<String, i64> = by_status.into_iter().collect();
    let get = |s: &str| status.get(s).copied().unwrap_or(0);
    Ok(Json(json!({
        "sessions": get("active") + get("completed") + get("abandoned"),
        "active": get("active"),
        "completed": get("completed"),
        "abandoned": get("abandoned"),
        "answers": answers,
    })))
}

/// Marks sessions nobody is answering any more. Run by the background loop.
pub async fn expire_sessions(state: &AppState) -> Result<u64, AppError> {
    let result = sqlx::query(
        "UPDATE flow_sessions SET status = 'abandoned', updated_at = now()
         WHERE status = 'active'
           AND ((channel = 'ussd' AND updated_at < now() - interval '5 minutes')
             OR (channel = 'sms' AND updated_at < now() - interval '3 days'))",
    )
    .execute(&state.db)
    .await?;
    Ok(result.rows_affected())
}

// ---------------------------------------------------------------------------
// Sessions in the database (shared by USSD and SMS)
// ---------------------------------------------------------------------------

#[derive(sqlx::FromRow)]
struct StoredSession {
    id: i64,
    flow_id: Uuid,
    node: String,
    answers: Value,
    steps: i32,
    inputs_used: i32,
    status: String,
    reply_number: Option<String>,
}

impl StoredSession {
    fn session(&self) -> Session {
        Session {
            node: self.node.clone(),
            answers: serde_json::from_value(self.answers.clone()).unwrap_or_default(),
            steps: self.steps,
        }
    }
}

const SESSION_COLUMNS: &str =
    "id, flow_id, node, answers, steps, inputs_used, status, reply_number";

/// Saves where the session got to; on finishing, queues "flow.completed".
async fn save(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    id: i64,
    session: &Session,
    inputs_used: i32,
    end: bool,
) -> Result<(), AppError> {
    sqlx::query(
        "UPDATE flow_sessions
         SET node = $2, answers = $3, steps = $4, inputs_used = $5, updated_at = now(),
             status = CASE WHEN $6 THEN 'completed' ELSE status END,
             completed_at = CASE WHEN $6 THEN now() ELSE completed_at END
         WHERE id = $1",
    )
    .bind(id)
    .bind(&session.node)
    .bind(serde_json::to_value(&session.answers).unwrap_or_default())
    .bind(session.steps)
    .bind(inputs_used)
    .bind(end)
    .execute(&mut **tx)
    .await?;
    if end {
        crate::webhooks::enqueue_flow_completed(&mut **tx, id).await?;
    }
    Ok(())
}

async fn flow_definition(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    flow_id: Uuid,
) -> Result<(String, Value), AppError> {
    Ok(
        sqlx::query_as("SELECT kind, definition FROM flows WHERE id = $1")
            .bind(flow_id)
            .fetch_one(&mut **tx)
            .await?,
    )
}

// ---------------------------------------------------------------------------
// USSD
// ---------------------------------------------------------------------------

fn ussd_text(screen: &Screen) -> String {
    format!("{} {}", if screen.end { "END" } else { "CON" }, screen.text)
}

fn unavailable() -> Screen {
    Screen {
        text: "This service is not available right now.".into(),
        end: true,
    }
}

/// Africa's Talking sends sessionId, serviceCode, phoneNumber and text
/// (every answer so far, joined with *). We answer "CON <screen>" to
/// continue or "END <screen>" to finish, as plain text.
pub async fn africastalking_ussd(
    State(state): State<AppState>,
    Path(secret): Path<String>,
    Form(fields): Form<HashMap<String, String>>,
) -> Result<Response, AppError> {
    super::delivery::check_secret(&state, &secret)?;
    let get = |name: &str| fields.get(name).map(|v| v.trim()).unwrap_or("");
    let (session_id, code, phone) = (get("sessionId"), get("serviceCode"), get("phoneNumber"));
    if session_id.is_empty() || session_id.len() > 100 || code.is_empty() || phone.is_empty() {
        return Err(AppError::BadRequest(
            "missing sessionId, serviceCode or phoneNumber".into(),
        ));
    }
    let phone = crate::validation::normalize_phone(phone).unwrap_or_else(|| phone.to_string());
    let text: String = get("text").chars().take(1000).collect();
    let screen = match ussd_step(&state, session_id, code, &phone, &text).await {
        Ok(screen) => screen,
        Err(err) => {
            tracing::warn!("USSD session failed: {err:?}");
            Screen {
                text: "Sorry, something went wrong. Please try again.".into(),
                end: true,
            }
        }
    };
    Ok((
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        ussd_text(&screen),
    )
        .into_response())
}

/// One USSD request. Public for the tests.
pub async fn ussd_step(
    state: &AppState,
    session_id: &str,
    code: &str,
    phone: &str,
    text: &str,
) -> Result<Screen, AppError> {
    let key = format!("at:{session_id}");
    let inputs: Vec<&str> = if text.is_empty() {
        Vec::new()
    } else {
        text.split('*').collect()
    };
    let mut tx = state.db.begin().await?;
    let sql = format!(
        "SELECT {SESSION_COLUMNS} FROM flow_sessions WHERE provider_session_id = $1 FOR UPDATE"
    );
    let existing = sqlx::query_as::<_, StoredSession>(&sql)
        .bind(&key)
        .fetch_optional(&mut *tx)
        .await?;

    let stored = match existing {
        Some(stored) => stored,
        None => {
            // A new session: which company and menu does this code run?
            let target: Option<(Uuid, Uuid)> = sqlx::query_as(
                "SELECT c.client_id, f.id FROM ussd_codes c
                 JOIN flows f ON f.id = c.flow_id AND f.client_id = c.client_id
                 JOIN clients cl ON cl.id = c.client_id
                 WHERE c.code = $1 AND f.status = 'live' AND f.kind = 'ussd' AND cl.is_active",
            )
            .bind(code)
            .fetch_optional(&mut *tx)
            .await?;
            let Some((client_id, flow_id)) = target else {
                return Ok(unavailable());
            };
            let (_, definition) = flow_definition(&mut tx, flow_id).await?;
            let Ok(flow) = Flow::parse(&definition, USSD_SCREEN) else {
                return Ok(unavailable());
            };
            let price = state.config.ussd_session_credits;
            if price > 0 {
                match credits::debit(
                    &mut tx,
                    client_id,
                    Channel::Sms,
                    price,
                    &format!("ussd:{session_id}"),
                )
                .await
                {
                    Ok(_) => {}
                    Err(AppError::InsufficientCredits { .. }) => return Ok(unavailable()),
                    Err(err) => return Err(err),
                }
            }
            let (session, _) = flow.begin(USSD_SCREEN);
            let id: i64 = sqlx::query_scalar(
                "INSERT INTO flow_sessions (flow_id, client_id, channel, phone, provider_session_id, node)
                 VALUES ($1, $2, 'ussd', $3, $4, $5) RETURNING id",
            )
            .bind(flow_id)
            .bind(client_id)
            .bind(phone)
            .bind(&key)
            .bind(&session.node)
            .fetch_one(&mut *tx)
            .await?;
            StoredSession {
                id,
                flow_id,
                node: session.node,
                answers: json!({}),
                steps: 0,
                inputs_used: 0,
                status: "active".into(),
                reply_number: None,
            }
        }
    };
    if stored.status != "active" {
        return Ok(Screen {
            text: "Session ended.".into(),
            end: true,
        });
    }
    let (_, definition) = flow_definition(&mut tx, stored.flow_id).await?;
    let flow = Flow::parse(&definition, USSD_SCREEN).map_err(AppError::Internal)?;
    let mut session = stored.session();
    let mut screen = flow.screen(&session, USSD_SCREEN);
    let used = (stored.inputs_used.max(0) as usize).min(inputs.len());
    for input in &inputs[used..] {
        if screen.end {
            break;
        }
        screen = flow.step(&mut session, input, USSD_SCREEN);
    }
    save(
        &mut tx,
        stored.id,
        &session,
        inputs.len() as i32,
        screen.end,
    )
    .await?;
    tx.commit().await?;
    Ok(screen)
}

#[derive(Serialize, sqlx::FromRow)]
pub struct CodeView {
    code: String,
    flow_id: Option<Uuid>,
    flow_name: Option<String>,
}

pub async fn list_codes(
    client: Member<perm::AccountRead>,
    State(state): State<AppState>,
) -> Result<Json<Vec<CodeView>>, AppError> {
    let rows = sqlx::query_as::<_, CodeView>(
        "SELECT c.code, c.flow_id, f.name AS flow_name
         FROM ussd_codes c LEFT JOIN flows f ON f.id = c.flow_id
         WHERE c.client_id = $1 ORDER BY c.code",
    )
    .bind(client.client_id)
    .fetch_all(&state.db)
    .await?;
    Ok(Json(rows))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssignCode {
    code: String,
    /// A USSD flow of yours; null = stop answering on this code.
    flow_id: Option<Uuid>,
}

pub async fn assign_code(
    client: Member<perm::FlowsManage>,
    State(state): State<AppState>,
    Json(req): Json<AssignCode>,
) -> Result<Json<Value>, AppError> {
    if let Some(flow_id) = req.flow_id {
        let kind = load(&state, client.client_id, flow_id).await?.kind;
        if kind != "ussd" {
            return Err(AppError::BadRequest(
                "only USSD flows can run on a code".into(),
            ));
        }
    }
    let result =
        sqlx::query("UPDATE ussd_codes SET flow_id = $3 WHERE code = $1 AND client_id = $2")
            .bind(req.code.trim())
            .bind(client.client_id)
            .bind(req.flow_id)
            .execute(&state.db)
            .await?;
    if result.rows_affected() == 0 {
        return Err(AppError::NotFound("USSD code not found".into()));
    }
    audit::record(
        &state.db,
        client.audit_actor(),
        Some(client.client_id),
        "ussd_code.assign",
        json!({ "code": req.code.trim(), "flow_id": req.flow_id }),
    )
    .await?;
    Ok(Json(
        json!({ "code": req.code.trim(), "flow_id": req.flow_id }),
    ))
}

pub async fn admin_list_codes(
    _staff: Staff<staff_perm::UpdateClients>,
    State(state): State<AppState>,
) -> Result<Json<Value>, AppError> {
    let rows: Vec<(String, Option<Uuid>, Option<Uuid>)> =
        sqlx::query_as("SELECT code, client_id, flow_id FROM ussd_codes ORDER BY code")
            .fetch_all(&state.db)
            .await?;
    Ok(Json(Value::Array(
        rows.into_iter()
            .map(|(code, client_id, flow_id)| json!({ "code": code, "client_id": client_id, "flow_id": flow_id }))
            .collect(),
    )))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetCode {
    /// e.g. "*384*12#"
    code: String,
    /// The company it belongs to; null = not given out.
    client_id: Option<Uuid>,
}

/// Adds a code or gives it to another company (its menu is then cleared).
pub async fn admin_set_code(
    staff: Staff<staff_perm::UpdateClients>,
    State(state): State<AppState>,
    Json(req): Json<SetCode>,
) -> Result<Json<Value>, AppError> {
    let code = req.code.trim().to_string();
    let well_formed = code.len() <= 30
        && code.starts_with('*')
        && code.ends_with('#')
        && code[1..code.len() - 1]
            .split('*')
            .all(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit()));
    if !well_formed {
        return Err(AppError::BadRequest("code must look like *384*12#".into()));
    }
    sqlx::query(
        "INSERT INTO ussd_codes (code, client_id) VALUES ($1, $2)
         ON CONFLICT (code) DO UPDATE SET client_id = EXCLUDED.client_id,
             flow_id = CASE WHEN ussd_codes.client_id IS NOT DISTINCT FROM EXCLUDED.client_id
                            THEN ussd_codes.flow_id END",
    )
    .bind(&code)
    .bind(req.client_id)
    .execute(&state.db)
    .await
    .map_err(|err| match &err {
        sqlx::Error::Database(db) if db.is_foreign_key_violation() => {
            AppError::NotFound("client not found".into())
        }
        _ => err.into(),
    })?;
    audit::record(
        &state.db,
        staff.audit_actor(),
        req.client_id,
        "ussd_code.set",
        json!({ "code": code, "client_id": req.client_id }),
    )
    .await?;
    Ok(Json(json!({ "code": code, "client_id": req.client_id })))
}

// ---------------------------------------------------------------------------
// SMS surveys
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SendSurvey {
    to: Vec<String>,
    /// The number replies come to: your dedicated number, or a shared
    /// shortcode where you have a keyword.
    reply_to: String,
}

pub async fn send_survey(
    client: Member<perm::FlowsManage>,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(req): Json<SendSurvey>,
) -> Result<(StatusCode, Json<Value>), AppError> {
    client.require(ClientPermission::SmsSend)?;
    let current = load(&state, client.client_id, id).await?;
    if current.kind != "survey" {
        return Err(AppError::BadRequest(
            "only surveys are sent by SMS; USSD menus run on a code".into(),
        ));
    }
    if current.status != "live" {
        return Err(AppError::Conflict(
            "make the survey live first (PATCH status: live)".into(),
        ));
    }
    let flow = parse(&current.kind, &current.definition)?;

    let number = super::two_way::normalize_number(&req.reply_to).ok_or_else(|| {
        AppError::BadRequest("reply_to is not a shortcode or phone number".into())
    })?;
    let owner: Option<Option<Uuid>> =
        sqlx::query_scalar("SELECT client_id FROM inbound_numbers WHERE number = $1")
            .bind(&number)
            .fetch_optional(&state.db)
            .await?;
    let keyword: Option<String> = match owner {
        Some(Some(owner)) if owner == client.client_id => None,
        Some(None) => Some(
            sqlx::query_scalar(
                "SELECT keyword FROM keywords WHERE number = $1 AND client_id = $2 AND is_active
                 ORDER BY keyword LIMIT 1",
            )
            .bind(&number)
            .bind(client.client_id)
            .fetch_optional(&state.db)
            .await?
            .ok_or_else(|| {
                AppError::BadRequest(format!(
                    "claim a keyword on {number} first (POST /v1/keywords)"
                ))
            })?,
        ),
        _ => return Err(AppError::BadRequest(
            "reply_to must be your dedicated number or a shared shortcode where you have a keyword"
                .into(),
        )),
    };

    let recipients = sending::normalize_recipients(Channel::Sms, req.to)?;
    if recipients.is_empty() || recipients.len() > MAX_SURVEY_RECIPIENTS {
        return Err(AppError::BadRequest(format!(
            "send to 1-{MAX_SURVEY_RECIPIENTS} numbers"
        )));
    }
    let (session, first) = flow.begin(SMS_SCREEN);
    let body = match &keyword {
        Some(keyword) => format!("{}\nReply {keyword} followed by your answer.", first.text),
        None => first.text,
    };

    // People already answering one of our surveys are left alone.
    let started: Vec<(i64, String)> = sqlx::query_as(
        "INSERT INTO flow_sessions (flow_id, client_id, channel, phone, reply_number, reply_keyword, node)
         SELECT $1, $2, 'sms', p, $3, $4, $5 FROM UNNEST($6::text[]) AS p
         ON CONFLICT DO NOTHING
         RETURNING id, phone",
    )
    .bind(id)
    .bind(client.client_id)
    .bind(&number)
    .bind(&keyword)
    .bind(&session.node)
    .bind(&recipients)
    .fetch_all(&state.db)
    .await?;
    let busy = recipients.len() - started.len();
    if started.is_empty() {
        return Err(AppError::Conflict(
            "everyone is already answering one of your surveys".into(),
        ));
    }
    let ids: Vec<i64> = started.iter().map(|(id, _)| *id).collect();
    let credits_each = sms_segments(&body);
    let mut batch = NewBatch {
        channel: Channel::Sms,
        sender_id: Some(number.clone()),
        from_address: None,
        urgent: false,
        wa_template_id: None,
        wa_params: None,
        subject: None,
        messages: started
            .into_iter()
            .map(|(_, phone)| NewMessage::plain(phone, credits_each))
            .collect(),
        body,
        body_html: None,
        hold: None,
        premium: None,
    };
    batch.hold = super::approvals::hold_for(&state, &client, batch.messages.len()).await?;
    match sending::queue_batch(&state, client.client_id, None, batch).await {
        Ok(batch) => Ok((
            StatusCode::ACCEPTED,
            Json(json!({ "sessions": ids.len(), "already_answering": busy, "batch": batch })),
        )),
        Err(err) => {
            // Nothing went out: forget the sessions.
            sqlx::query("DELETE FROM flow_sessions WHERE id = ANY($1)")
                .bind(&ids)
                .execute(&state.db)
                .await?;
            Err(err)
        }
    }
}

/// An SMS reply from someone answering a survey: moves them on and texts
/// the next question. Returns false if they weren't answering one (or
/// replied to a different number), so the message is handled normally.
pub async fn continue_sms_survey(
    state: &AppState,
    client_id: Uuid,
    phone: &str,
    number: &str,
    answer: &str,
) -> Result<bool, AppError> {
    let mut tx = state.db.begin().await?;
    let sql = format!(
        "SELECT {SESSION_COLUMNS} FROM flow_sessions
         WHERE client_id = $1 AND phone = $2 AND channel = 'sms' AND status = 'active'
         FOR UPDATE"
    );
    let Some(stored) = sqlx::query_as::<_, StoredSession>(&sql)
        .bind(client_id)
        .bind(phone)
        .fetch_optional(&mut *tx)
        .await?
    else {
        return Ok(false);
    };
    if stored.reply_number.as_deref() != Some(number) {
        return Ok(false);
    }
    let (kind, definition) = flow_definition(&mut tx, stored.flow_id).await?;
    let flow = parse(&kind, &definition)?;
    let mut session = stored.session();
    let screen = flow.step(&mut session, answer, SMS_SCREEN);
    save(
        &mut tx,
        stored.id,
        &session,
        stored.inputs_used + 1,
        screen.end,
    )
    .await?;
    tx.commit().await?;

    let batch = NewBatch {
        channel: Channel::Sms,
        sender_id: Some(number.to_string()),
        from_address: None,
        urgent: true,
        wa_template_id: None,
        wa_params: None,
        subject: None,
        messages: vec![NewMessage::plain(
            phone.to_string(),
            sms_segments(&screen.text),
        )],
        body: screen.text,
        body_html: None,
        hold: None,
        premium: None,
    };
    if let Err(err) = sending::queue_batch(state, client_id, None, batch).await {
        tracing::warn!(
            "survey question for session {} not sent: {err:?}",
            stored.id
        );
    }
    Ok(true)
}
