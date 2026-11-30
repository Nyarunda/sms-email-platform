//! Runs scheduled and recurring sends when they're due.
//!
//! Every 10 seconds: take the next due schedule (`FOR UPDATE SKIP LOCKED`, so
//! several servers never run the same one), send it, and move it on:
//!   * one-off   -> 'completed' (or 'failed' if it couldn't send)
//!   * daily/weekly -> next_run_at moves forward. Runs missed while the
//!     platform was down are skipped, not fired all at once.
//!
//! SAFETY
//!   * Each run uses the Idempotency-Key "schedule:<id>:<run number>". If a
//!     server dies after the batch was queued but before the schedule was
//!     updated, the retry finds that batch and doesn't send (or charge) twice.
//!   * Credits are checked at run time. Not enough credits -> that run is
//!     skipped and the company gets a notification; recurring ones carry on.
//!   * If the person who created it is deactivated, or the API key revoked,
//!     the schedule PAUSES instead of sending on their behalf.

use std::time::Duration;

use serde_json::Value;
use tokio::sync::watch;
use uuid::Uuid;

use crate::error::AppError;
use crate::sending::{self, SendSpec};
use crate::timestamp::Timestamp;
use crate::worker::sleep_or_stop;
use crate::AppState;

const CHECK_EVERY: Duration = Duration::from_secs(10);
/// At most this many schedules per check, so one check can't run forever.
const PER_CHECK: usize = 50;

pub async fn run(state: AppState, mut stop: watch::Receiver<bool>) {
    tracing::info!("scheduler started");
    loop {
        if *stop.borrow() {
            break;
        }
        if let Err(err) = run_due(&state).await {
            tracing::error!("scheduler pass failed: {err:?}");
        }
        sleep_or_stop(&mut stop, CHECK_EVERY).await;
    }
}

#[derive(sqlx::FromRow)]
struct DueSchedule {
    id: Uuid,
    client_id: Uuid,
    name: String,
    spec: Value,
    repeat: String,
    next_run_at: Timestamp,
    run_count: i32,
    created_by_user: Option<Uuid>,
    created_by_key: Option<Uuid>,
}

/// What happened to one run.
enum Outcome {
    Sent(Uuid),
    /// Couldn't send this time (no credits, empty group...). Recurring ones carry on.
    Skipped(String),
    /// Can't send until a person fixes it (template deleted...).
    Broken(String),
    /// The creator lost their access: wait for someone to resume it.
    Paused(String),
}

/// One pass. Public so the tests can run it. Returns how many were handled.
pub async fn run_due(state: &AppState) -> Result<usize, AppError> {
    let mut handled = 0;
    for _ in 0..PER_CHECK {
        let mut tx = state.db.begin().await?;
        let due: Option<DueSchedule> = sqlx::query_as(
            "SELECT id, client_id, name, spec, repeat, next_run_at, run_count, created_by_user, created_by_key
             FROM scheduled_sends
             WHERE status = 'active' AND next_run_at <= now()
             ORDER BY next_run_at LIMIT 1
             FOR UPDATE SKIP LOCKED",
        )
        .fetch_optional(&mut *tx)
        .await?;
        let Some(due) = due else { break };

        let run_number = due.run_count + 1;
        let outcome = match run_one(state, &due, run_number).await {
            Ok(outcome) => outcome,
            // A database hiccup: try again in a minute instead of spinning.
            Err(err) => {
                tracing::warn!(
                    "schedule {} failed to run, retrying in 1 min: {err:?}",
                    due.id
                );
                sqlx::query(
                    "UPDATE scheduled_sends SET next_run_at = now() + interval '1 minute', last_error = $2
                     WHERE id = $1",
                )
                .bind(due.id)
                .bind("temporary problem; retrying shortly")
                .execute(&mut *tx)
                .await?;
                tx.commit().await?;
                handled += 1;
                continue;
            }
        };

        let recurring = due.repeat != "none";
        let next_run = next_run_after(due.next_run_at, &due.repeat);
        let (status, batch_id, error) = match &outcome {
            Outcome::Sent(batch_id) => (
                if recurring { "active" } else { "completed" },
                Some(*batch_id),
                None,
            ),
            Outcome::Skipped(why) => (
                if recurring { "active" } else { "failed" },
                None,
                Some(why.clone()),
            ),
            Outcome::Broken(why) => ("failed", None, Some(why.clone())),
            Outcome::Paused(why) => ("paused", None, Some(why.clone())),
        };
        sqlx::query(
            "UPDATE scheduled_sends
             SET run_count = $2, last_run_at = now(), status = $3,
                 last_batch_id = COALESCE($4, last_batch_id), last_error = $5,
                 next_run_at = CASE WHEN $3 = 'active' THEN $6 ELSE next_run_at END
             WHERE id = $1",
        )
        .bind(due.id)
        .bind(run_number)
        .bind(status)
        .bind(batch_id)
        .bind(&error)
        .bind(next_run)
        .execute(&mut *tx)
        .await?;

        if let Some(why) = &error {
            let label = if due.name.is_empty() {
                "A scheduled send".to_string()
            } else {
                format!("Scheduled send \"{}\"", due.name)
            };
            sqlx::query("INSERT INTO notifications (client_id, kind, message) VALUES ($1, 'schedule_problem', $2)")
                .bind(due.client_id)
                .bind(format!("{label} did not send: {why}"))
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        handled += 1;
    }
    Ok(handled)
}

async fn run_one(
    state: &AppState,
    due: &DueSchedule,
    run_number: i32,
) -> Result<Outcome, AppError> {
    // Is the company, and the person/key that scheduled this, still allowed?
    let company_active: bool = sqlx::query_scalar("SELECT is_active FROM clients WHERE id = $1")
        .bind(due.client_id)
        .fetch_one(&state.db)
        .await?;
    if !company_active {
        return Ok(Outcome::Skipped("the account is suspended".into()));
    }
    if let Some(user_id) = due.created_by_user {
        let active: Option<bool> =
            sqlx::query_scalar("SELECT is_active FROM client_users WHERE id = $1")
                .bind(user_id)
                .fetch_optional(&state.db)
                .await?;
        if active != Some(true) {
            return Ok(Outcome::Paused(
                "the person who scheduled it no longer has access; review it and resume".into(),
            ));
        }
    }
    if let Some(key_id) = due.created_by_key {
        let usable: Option<bool> =
            sqlx::query_scalar("SELECT revoked_at IS NULL FROM api_keys WHERE id = $1")
                .bind(key_id)
                .fetch_optional(&state.db)
                .await?;
        if usable != Some(true) {
            return Ok(Outcome::Paused(
                "the API key that scheduled it was revoked; review it and resume".into(),
            ));
        }
    }

    let spec: SendSpec = match serde_json::from_value(due.spec.clone()) {
        Ok(spec) => spec,
        Err(err) => {
            return Ok(Outcome::Broken(format!(
                "stored request is unreadable: {err}"
            )))
        }
    };
    let mut batch = match sending::resolve(state, due.client_id, &spec).await {
        Ok(batch) => batch,
        Err(AppError::NotFound(why)) => return Ok(Outcome::Broken(why)),
        Err(AppError::BadRequest(why)) => return Ok(Outcome::Skipped(why)),
        Err(other) => return Err(other),
    };
    batch.hold = crate::routes::approvals::hold_for_schedule(
        state,
        due.client_id,
        due.created_by_user,
        due.created_by_key,
        batch.messages.len(),
    )
    .await?;
    let key = format!("schedule:{}:{run_number}", due.id);
    match sending::queue_batch(state, due.client_id, Some(key), batch).await {
        Ok(response) => {
            let batch_id = response["batch_id"]
                .as_str()
                .and_then(|s| Uuid::parse_str(s).ok())
                .ok_or_else(|| AppError::Internal("queue_batch returned no batch id".into()))?;
            tracing::info!(
                "schedule {} run {run_number} queued batch {batch_id}",
                due.id
            );
            Ok(Outcome::Sent(batch_id))
        }
        Err(AppError::InsufficientCredits {
            needed, available, ..
        }) => Ok(Outcome::Skipped(format!(
            "not enough credits (needed {needed}, had {available})"
        ))),
        Err(AppError::BadRequest(why)) => Ok(Outcome::Skipped(why)),
        Err(other) => Err(other),
    }
}

/// The next run time strictly in the future: daily +1 day, weekly +7 days.
/// If the platform was down for a while, missed runs are skipped.
fn next_run_after(previous: Timestamp, repeat: &str) -> Timestamp {
    let step = match repeat {
        "daily" => time::Duration::days(1),
        "weekly" => time::Duration::days(7),
        _ => return previous,
    };
    let now = Timestamp::now().0;
    let mut next = previous.0 + step;
    while next <= now {
        next += step;
    }
    Timestamp(next)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn next_run_skips_missed_runs() {
        let now = Timestamp::now().0;
        // Due an hour ago, daily: next is in ~23 hours, not "an hour ago + 1 day ago".
        let next = next_run_after(Timestamp(now - time::Duration::hours(1)), "daily").0;
        assert!(next > now && next <= now + time::Duration::days(1));
        // Ten days behind, weekly: still lands in the next 7 days.
        let next = next_run_after(Timestamp(now - time::Duration::days(10)), "weekly").0;
        assert!(next > now && next <= now + time::Duration::days(7));
        // One-off: unchanged.
        let t = Timestamp(now);
        assert_eq!(next_run_after(t, "none"), t);
    }
}
