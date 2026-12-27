// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The checks and verifies the server has asked for and not heard back about.
//! They are no backups, so they have no backup report: what one found is kept
//! as a check result, and its row here goes away.

use sqlx::PgPool;

use super::{PendingRun, PendingTrigger, job_queue::RunTarget};
use crate::error::ApiError;

/// Records a check or verify that is about to be queued.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn insert(
    pool: &PgPool,
    run: PendingRun<'_>,
    trigger: PendingTrigger,
) -> Result<(), ApiError> {
    sqlx::query!(
        "INSERT INTO open_check_runs (run_id, agent_id, repo_id, schedule_id, automatic, \
         requested_at) VALUES ($1, $2, $3, $4, $5, $6) ON CONFLICT DO NOTHING",
        run.run_id,
        run.agent_id,
        run.repo_id,
        run.schedule_id,
        trigger.is_automatic(),
        run.triggered_at,
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(())
}

/// Records whether the target's check went to its agent.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn set_sent(
    pool: &PgPool,
    run_id: &str,
    agent_id: i64,
    repo_id: i64,
    sent: bool,
) -> Result<(), ApiError> {
    sqlx::query!(
        "UPDATE open_check_runs SET sent_at = CASE WHEN $4 THEN NOW() END WHERE run_id = $1 AND \
         agent_id = $2 AND repo_id = $3",
        run_id,
        agent_id,
        repo_id,
        sent,
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(())
}

/// A check or verify a person asked for that has not reached its agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedCheck {
    /// The run.
    pub run_id: String,
    /// The repository it looks at.
    pub repo_id: i64,
    /// The schedule it belongs to.
    pub schedule_id: i64,
}

/// The checks and verifies a person asked for that wait for `agent_id`, oldest
/// first. One whose schedule no longer covers the agent is left out.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn queued_for_agent(pool: &PgPool, agent_id: i64) -> Result<Vec<QueuedCheck>, ApiError> {
    sqlx::query_as!(
        QueuedCheck,
        "SELECT o.run_id, o.repo_id, o.schedule_id FROM open_check_runs o JOIN schedule_targets \
         st ON st.schedule_id = o.schedule_id AND st.agent_id = o.agent_id WHERE o.agent_id = $1 \
         AND o.sent_at IS NULL AND NOT o.automatic ORDER BY o.requested_at, o.repo_id",
        agent_id,
    )
    .fetch_all(pool)
    .await
    .map_err(ApiError::Database)
}

/// Calls off the checks of `schedule_id` on `repo_id` that have not reached
/// `agent_id` yet.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn cancel_unsent(
    pool: &PgPool,
    agent_id: i64,
    repo_id: i64,
    schedule_id: i64,
) -> Result<(), ApiError> {
    sqlx::query!(
        "DELETE FROM open_check_runs WHERE agent_id = $1 AND repo_id = $2 AND schedule_id = $3 \
         AND sent_at IS NULL",
        agent_id,
        repo_id,
        schedule_id,
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(())
}

/// Forgets the one target of a run that will not be sent.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn forget(pool: &PgPool, target: &RunTarget) -> Result<(), ApiError> {
    sqlx::query!(
        "DELETE FROM open_check_runs WHERE run_id = $1 AND agent_id = $2 AND repo_id = $3",
        target.run_id,
        target.agent_id,
        target.repo_id,
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(())
}

/// Closes what `agent_id` was running on `repo_id`, now that it has reported.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn close_reported(pool: &PgPool, agent_id: i64, repo_id: i64) -> Result<(), ApiError> {
    sqlx::query!(
        "DELETE FROM open_check_runs WHERE agent_id = $1 AND repo_id = $2 AND sent_at IS NOT NULL",
        agent_id,
        repo_id,
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(())
}

/// Closes a run whose dispatch is over. What a person asked for and did not
/// reach its agent stays, to be sent when the agent reconnects.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn close_run(pool: &PgPool, run_id: &str) -> Result<(), ApiError> {
    sqlx::query!(
        "DELETE FROM open_check_runs WHERE run_id = $1 AND (automatic OR sent_at IS NOT NULL)",
        run_id,
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(())
}

/// Drops what a previous server process left open and nothing will finish:
/// checks it had only queued itself, which their schedules start again, and
/// ones sent so long ago that their agent will not report any more.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn drop_interrupted(pool: &PgPool) -> Result<(), ApiError> {
    sqlx::query!(
        "DELETE FROM open_check_runs WHERE (automatic AND sent_at IS NULL) OR sent_at < NOW() - \
         INTERVAL '7 days'",
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(())
}
