// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! What the job queue records in the reports of the runs it holds.

use shared::time::Timestamp;
use sqlx::PgPool;

use crate::error::ApiError;

/// One target of a run, as its report is found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunTarget {
    /// The run.
    pub run_id: String,
    /// The agent it runs on.
    pub agent_id: i64,
    /// The repository it writes to.
    pub repo_id: i64,
}

/// Records that the target joined the queue at `at`. A report something else
/// is writing right now goes without: the job must not wait for a note.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn record_queued(
    pool: &PgPool,
    target: &RunTarget,
    at: Timestamp,
) -> Result<(), ApiError> {
    sqlx::query!(
        "UPDATE backup_reports SET queued_at = $4, dequeued_at = NULL WHERE id IN (SELECT id FROM \
         backup_reports WHERE run_id = $1 AND agent_id = $2 AND repo_id = $3 FOR UPDATE SKIP \
         LOCKED)",
        target.run_id,
        target.agent_id,
        target.repo_id,
        at,
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(())
}

/// Records that the target left the queue to run at `at`, on the same terms
/// as [`record_queued`].
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn record_dequeued(
    pool: &PgPool,
    target: &RunTarget,
    at: Timestamp,
) -> Result<(), ApiError> {
    sqlx::query!(
        "UPDATE backup_reports SET dequeued_at = $4 WHERE id IN (SELECT id FROM backup_reports \
         WHERE run_id = $1 AND agent_id = $2 AND repo_id = $3 FOR UPDATE SKIP LOCKED)",
        target.run_id,
        target.agent_id,
        target.repo_id,
        at,
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(())
}

/// Marks the report of a target that was cancelled in the queue cancelled.
/// Its agent never heard of it, so there is no cancel left to send. A report
/// that was given up on meanwhile, because the agent reconnected, is
/// cancelled too; one that was settled in any other way stays as it is.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn cancel_unsent(
    pool: &PgPool,
    target: &RunTarget,
    reason: &str,
) -> Result<(), ApiError> {
    sqlx::query!(
        "UPDATE backup_reports SET status = 'cancelled', abandoned = false, finished_at = NOW(), \
         cancellation_acknowledged = true, error_message = $4 WHERE run_id = $1 AND agent_id = $2 \
         AND repo_id = $3 AND (status = 'pending' OR abandoned)",
        target.run_id,
        target.agent_id,
        target.repo_id,
        reason,
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(())
}

/// Puts reports that were given up on although their run still waits in the
/// queue back to `pending`: the run was never on the agent, so whatever ended
/// there did not end it. Returns how many there were.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn restore_waiting(
    pool: &PgPool,
    agent_id: i64,
    unsent: &[(String, i64)],
) -> Result<u64, ApiError> {
    let (run_ids, repo_ids): (Vec<String>, Vec<i64>) = unsent.iter().cloned().unzip();
    let restored = sqlx::query!(
        "UPDATE backup_reports br SET status = 'pending', abandoned = false, error_message = \
         NULL, finished_at = br.started_at FROM UNNEST($2::text[], $3::bigint[]) AS \
         waiting(run_id, repo_id) WHERE br.agent_id = $1 AND br.run_id = waiting.run_id AND \
         br.repo_id = waiting.repo_id AND br.abandoned",
        agent_id,
        &run_ids,
        &repo_ids,
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(restored.rows_affected())
}

/// Settles the backups the server had queued itself and not seen start when
/// it stopped. The schedule of one that is still due starts it again, so it
/// is only skipped; any other is a missed backup. Those are marked abandoned,
/// so that one the agent did get after all is put right by its report.
///
/// Runs a person asked for are left alone: they are handed to their agent
/// when it reconnects. So are checks and verifies, whose reports do not say
/// whether they ran.
///
/// Returns how many were settled.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn settle_interrupted(pool: &PgPool, now: Timestamp) -> Result<u64, ApiError> {
    let settled = sqlx::query!(
        "UPDATE backup_reports br SET status = CASE WHEN s.enabled AND s.next_run_at <= $1 THEN \
         'skipped' ELSE 'failed' END, abandoned = NOT (s.enabled AND COALESCE(s.next_run_at <= \
         $1, false)), finished_at = $1, error_message = CASE WHEN s.enabled AND s.next_run_at <= \
         $1 THEN 'not run: the server restarted before it started; the schedule starts it again' \
         ELSE 'not run: the server restarted before it started' END FROM schedules s WHERE s.id = \
         br.schedule_id AND s.schedule_type = 'backup' AND br.status = 'pending' AND br.automatic",
        now,
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(settled.rows_affected())
}

/// The name of a schedule, and the repository that decides who may see it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScheduleNameRow {
    /// Schedule primary key.
    pub id: i64,
    /// Its name, which can be empty.
    pub name: String,
    /// The repository it belongs to.
    pub repo_id: Option<i64>,
}

/// The names of the schedules `ids`.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn schedule_names(pool: &PgPool, ids: &[i64]) -> Result<Vec<ScheduleNameRow>, ApiError> {
    sqlx::query_as!(
        ScheduleNameRow,
        "SELECT id, name, repo_id FROM schedules WHERE id = ANY($1)",
        ids,
    )
    .fetch_all(pool)
    .await
    .map_err(ApiError::Database)
}
