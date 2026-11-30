//! A company's own email sending domains (DKIM).
//!
//!   GET    /v1/email-domains              list, with the DNS records to add
//!   POST   /v1/email-domains              { "domain": "acme.co.ke" }
//!   POST   /v1/email-domains/{id}/check   ask the provider whether DNS is right
//!   DELETE /v1/email-domains/{id}
//!
//! Once verified, sends can use `"from": "billing@acme.co.ke"`. The records:
//!   * 3 DKIM CNAMEs (required): prove the domain lets us sign its mail;
//!   * SPF TXT (recommended): `v=spf1 include:amazonses.com ~all`;
//!   * DMARC TXT (recommended): tells mailboxes what to do with failures.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::audit;
use crate::auth::Member;
use crate::error::{is_unique_violation, AppError};
use crate::permissions::perm;
use crate::timestamp::Timestamp;
use crate::AppState;

const MAX_DOMAINS: i64 = 10;

#[derive(sqlx::FromRow)]
struct DomainRow {
    id: Uuid,
    domain: String,
    status: String,
    dkim_tokens: Vec<String>,
    last_checked_at: Option<Timestamp>,
    verified_at: Option<Timestamp>,
    created_at: Timestamp,
}

const DOMAIN_COLUMNS: &str =
    "id, domain, status, dkim_tokens, last_checked_at, verified_at, created_at";

/// The DNS records the company must add.
fn dns_records(domain: &str, tokens: &[String]) -> Value {
    let mut records: Vec<Value> = tokens
        .iter()
        .map(|token| {
            json!({ "type": "CNAME", "name": format!("{token}._domainkey.{domain}"),
                    "value": format!("{token}.dkim.amazonses.com"), "required": true })
        })
        .collect();
    records.push(json!({ "type": "TXT", "name": domain,
                         "value": "v=spf1 include:amazonses.com ~all", "required": false }));
    records.push(json!({ "type": "TXT", "name": format!("_dmarc.{domain}"),
                         "value": format!("v=DMARC1; p=none; rua=mailto:dmarc@{domain}"), "required": false }));
    Value::Array(records)
}

fn view(row: DomainRow) -> Value {
    json!({
        "id": row.id, "domain": row.domain, "status": row.status,
        "dns_records": dns_records(&row.domain, &row.dkim_tokens),
        "last_checked_at": row.last_checked_at, "verified_at": row.verified_at,
        "created_at": row.created_at,
    })
}

/// "Acme.CO.ke." -> "acme.co.ke"; None if it isn't a plausible domain.
pub fn normalize_domain(raw: &str) -> Option<String> {
    let domain = raw.trim().trim_end_matches('.').to_ascii_lowercase();
    let labels: Vec<&str> = domain.split('.').collect();
    let label_ok = |l: &&str| {
        !l.is_empty()
            && l.len() <= 63
            && !l.starts_with('-')
            && !l.ends_with('-')
            && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
    };
    let ok = domain.len() <= 253 && labels.len() >= 2 && labels.iter().all(label_ok);
    ok.then_some(domain)
}

async fn load(state: &AppState, client_id: Uuid, id: Uuid) -> Result<DomainRow, AppError> {
    let sql =
        format!("SELECT {DOMAIN_COLUMNS} FROM email_domains WHERE id = $1 AND client_id = $2");
    sqlx::query_as::<_, DomainRow>(&sql)
        .bind(id)
        .bind(client_id)
        .fetch_optional(&state.db)
        .await?
        .ok_or_else(|| AppError::NotFound("domain not found".into()))
}

pub async fn list(
    client: Member<perm::AccountRead>,
    State(state): State<AppState>,
) -> Result<Json<Vec<Value>>, AppError> {
    let sql = format!(
        "SELECT {DOMAIN_COLUMNS} FROM email_domains WHERE client_id = $1 ORDER BY created_at"
    );
    let rows = sqlx::query_as::<_, DomainRow>(&sql)
        .bind(client.client_id)
        .fetch_all(&state.db)
        .await?;
    Ok(Json(rows.into_iter().map(view).collect()))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AddDomain {
    domain: String,
}

pub async fn add(
    client: Member<perm::DomainsManage>,
    State(state): State<AppState>,
    Json(req): Json<AddDomain>,
) -> Result<(StatusCode, Json<Value>), AppError> {
    let domain = normalize_domain(&req.domain)
        .ok_or_else(|| AppError::BadRequest("domain must look like acme.co.ke".into()))?;
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM email_domains WHERE client_id = $1")
        .bind(client.client_id)
        .fetch_one(&state.db)
        .await?;
    if count >= MAX_DOMAINS {
        return Err(AppError::BadRequest(format!(
            "at most {MAX_DOMAINS} domains"
        )));
    }
    // Claim the domain first (unique across the platform), then ask the provider.
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO email_domains (client_id, domain) VALUES ($1, $2) RETURNING id",
    )
    .bind(client.client_id)
    .bind(&domain)
    .fetch_one(&state.db)
    .await
    .map_err(|err| {
        if is_unique_violation(&err) {
            // Don't say whether another company has it: same message either way.
            AppError::Conflict(format!("{domain} is already registered on this platform"))
        } else {
            err.into()
        }
    })?;
    let (account_id, provider) = state
        .providers
        .primary_email(&state.db, &state.secrets)
        .await;
    let tokens = match provider.create_domain(&domain).await {
        Ok(tokens) => tokens,
        Err(problem) => {
            sqlx::query("DELETE FROM email_domains WHERE id = $1")
                .bind(id)
                .execute(&state.db)
                .await?;
            tracing::warn!("couldn't register domain {domain}: {problem}");
            return Err(AppError::BadRequest(
                "the email provider couldn't register this domain right now; try again later"
                    .into(),
            ));
        }
    };
    sqlx::query(
        "UPDATE email_domains SET dkim_tokens = $2, provider_account_id = $3 WHERE id = $1",
    )
    .bind(id)
    .bind(&tokens)
    .bind(account_id)
    .execute(&state.db)
    .await?;
    audit::record(
        &state.db,
        client.audit_actor(),
        Some(client.client_id),
        "email_domain.add",
        json!({ "domain_id": id, "domain": domain }),
    )
    .await?;
    let row = load(&state, client.client_id, id).await?;
    Ok((StatusCode::CREATED, Json(view(row))))
}

pub async fn check(
    client: Member<perm::DomainsManage>,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, AppError> {
    let row = load(&state, client.client_id, id).await?;
    let (_, provider) = state
        .providers
        .primary_email(&state.db, &state.secrets)
        .await;
    let verified = provider
        .domain_verified(&row.domain)
        .await
        .map_err(|problem| {
            tracing::warn!("couldn't check domain {}: {problem}", row.domain);
            AppError::BadRequest("the email provider couldn't check this domain right now".into())
        })?;
    sqlx::query(
        "UPDATE email_domains
         SET status = CASE WHEN $2 THEN 'verified' ELSE 'pending' END,
             verified_at = CASE WHEN $2 THEN COALESCE(verified_at, now()) ELSE NULL END,
             last_checked_at = now()
         WHERE id = $1",
    )
    .bind(id)
    .bind(verified)
    .execute(&state.db)
    .await?;
    if verified && row.status != "verified" {
        audit::record(
            &state.db,
            client.audit_actor(),
            Some(client.client_id),
            "email_domain.verified",
            json!({ "domain_id": id, "domain": row.domain }),
        )
        .await?;
    }
    let row = load(&state, client.client_id, id).await?;
    Ok(Json(view(row)))
}

pub async fn remove(
    client: Member<perm::DomainsManage>,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, AppError> {
    let row = load(&state, client.client_id, id).await?;
    let (_, provider) = state
        .providers
        .primary_email(&state.db, &state.secrets)
        .await;
    if let Err(problem) = provider.delete_domain(&row.domain).await {
        // The record goes anyway: the company can't send from it any more.
        tracing::warn!(
            "couldn't remove {} from the provider: {problem}",
            row.domain
        );
    }
    sqlx::query("DELETE FROM email_domains WHERE id = $1")
        .bind(id)
        .execute(&state.db)
        .await?;
    audit::record(
        &state.db,
        client.audit_actor(),
        Some(client.client_id),
        "email_domain.remove",
        json!({ "domain_id": id, "domain": row.domain }),
    )
    .await?;
    Ok(Json(json!({ "removed": true })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn domains_are_normalised() {
        assert_eq!(
            normalize_domain(" Acme.CO.ke. ").as_deref(),
            Some("acme.co.ke")
        );
        assert_eq!(
            normalize_domain("mail.acme-ltd.com").as_deref(),
            Some("mail.acme-ltd.com")
        );
        assert_eq!(normalize_domain("localhost"), None);
        assert_eq!(normalize_domain("bad_domain.com"), None);
        assert_eq!(normalize_domain("-acme.com"), None);
        assert_eq!(normalize_domain("acme..com"), None);
        assert_eq!(normalize_domain("https://acme.com"), None);
    }

    #[test]
    fn dns_records_list_dkim_first() {
        let records = dns_records("acme.co.ke", &["tok1".into()]);
        assert_eq!(records[0]["name"], "tok1._domainkey.acme.co.ke");
        assert_eq!(records[0]["value"], "tok1.dkim.amazonses.com");
        assert_eq!(records[1]["value"], "v=spf1 include:amazonses.com ~all");
        assert_eq!(records[2]["name"], "_dmarc.acme.co.ke");
    }
}
