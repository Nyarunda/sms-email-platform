//! Audit log: a permanent record of important actions.
//!
//! Every sensitive change (creating staff, suspending a company, adding
//! credits, creating API keys...) writes one row. If something goes wrong,
//! or a customer disputes a charge, you can see exactly who did what and when.
//!
//! Audit writes happen INSIDE the same transaction as the change where it
//! matters (money), so you can never have a change without its audit entry.

use serde_json::Value;
use sqlx::PgExecutor;
use uuid::Uuid;

/// Who performed an action.
#[derive(Debug, Clone, Copy)]
pub enum Actor {
    Staff(Uuid),
    ClientUser(Uuid),
    ApiKey(Uuid),
    System,
}

impl Actor {
    fn parts(self) -> (&'static str, Option<Uuid>) {
        match self {
            Actor::Staff(id) => ("staff", Some(id)),
            Actor::ClientUser(id) => ("client_user", Some(id)),
            Actor::ApiKey(id) => ("api_key", Some(id)),
            Actor::System => ("system", None),
        }
    }
}

/// Writes one audit entry. Accepts the pool OR an open transaction
/// (`PgExecutor` means "anything that can run a query").
pub async fn record<'e>(
    db: impl PgExecutor<'e>,
    actor: Actor,
    client_id: Option<Uuid>,
    action: &str,
    details: Value,
) -> Result<(), sqlx::Error> {
    let (actor_type, actor_id) = actor.parts();
    sqlx::query(
        "INSERT INTO audit_log (actor_type, actor_id, client_id, action, details)
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(actor_type)
    .bind(actor_id)
    .bind(client_id)
    .bind(action)
    .bind(details)
    .execute(db)
    .await?;
    Ok(())
}
