// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! A run's report rows as its dispatch and a cancel of it see them: a cancel
//! that arrives before the run's trigger went out keeps the trigger from
//! being sent - see [`crate::run_dispatch::send_trigger`].

use shared::types::ReportStatus;
use sqlx::PgPool;

use crate::error::ApiError;

/// Marks `agent_id`'s `pending` backup reports for `repo_id` cancelled, the
/// ones whose run has not reported starting yet. Returns the schedule of each
/// report it cancelled, like [`super::cancel_backup_report`].
///
/// Waits for a dispatch holding one of these rows through
/// [`lock_report_for_dispatch`], so a cancel lands either before the run's
/// trigger is sent, which then is not sent at all, or after it, when the
/// agent already has the run and the cancel sent next reaches it.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn cancel_pending_backup_reports(
    pool: &PgPool,
    agent_id: i64,
    repo_id: i64,
) -> Result<Vec<Option<i64>>, ApiError> {
    cancel_pending_backup_reports_except(pool, agent_id, repo_id, &[]).await
}

/// Cancels as [`cancel_pending_backup_reports`] does, but leaves the reports of
/// the runs in `spared` alone.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn cancel_pending_backup_reports_except(
    pool: &PgPool,
    agent_id: i64,
    repo_id: i64,
    spared: &[String],
) -> Result<Vec<Option<i64>>, ApiError> {
    sqlx::query_scalar!(
        "UPDATE backup_reports SET status = 'cancelled', finished_at = NOW(), \
         cancellation_acknowledged = false WHERE agent_id = $1 AND repo_id = $2 AND status = \
         'pending' AND (run_id IS NULL OR run_id <> ALL($3)) RETURNING schedule_id",
        agent_id,
        repo_id,
        spared,
    )
    .fetch_all(pool)
    .await
    .map_err(ApiError::Database)
}

/// A backup a person asked for that has not been sent to its agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedRun {
    /// The repository it writes to.
    pub repo_id: i64,
    /// The schedule it belongs to.
    pub schedule_id: i64,
    /// The run.
    pub run_id: String,
}

/// The backups a person asked for that wait for `agent_id`, oldest first. One
/// without a run id is given one, as nothing could tell whether it was sent.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if a database query fails.
pub async fn runs_queued_by_hand(pool: &PgPool, agent_id: i64) -> Result<Vec<QueuedRun>, ApiError> {
    sqlx::query!(
        "UPDATE backup_reports SET run_id = gen_random_uuid()::text WHERE agent_id = $1 AND \
         status = 'pending' AND NOT automatic AND schedule_id IS NOT NULL AND run_id IS NULL",
        agent_id,
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?;
    sqlx::query_as!(
        QueuedRun,
        "SELECT repo_id, schedule_id AS \"schedule_id!\", run_id AS \"run_id!\" FROM \
         backup_reports WHERE agent_id = $1 AND status = 'pending' AND NOT automatic AND \
         schedule_id IS NOT NULL AND run_id IS NOT NULL ORDER BY started_at ASC",
        agent_id,
    )
    .fetch_all(pool)
    .await
    .map_err(ApiError::Database)
}

/// What [`lock_report_for_dispatch`] found for one target of a run.
pub enum DispatchLock {
    /// The run was cancelled before its trigger went out: send nothing.
    Cancelled,
    /// The agent has started the run already, so it was sent before: send
    /// nothing, or it would run twice.
    AlreadyStarted,
    /// Send the trigger, then commit: a cancel of the run waits until then.
    Locked(sqlx::Transaction<'static, sqlx::Postgres>),
}

/// Locks run `run_id`'s report rows for `agent_id` and `repo_id` while its
/// trigger is sent, and tells whether the run was cancelled or has started
/// before that. A run with no report row, such as a check or verify a catch-up
/// starts, is never found to be either. One the server gave up on may be sent
/// again: it counts as started only once the agent reports it.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn lock_report_for_dispatch(
    pool: &PgPool,
    run_id: &str,
    agent_id: i64,
    repo_id: i64,
) -> Result<DispatchLock, ApiError> {
    let mut tx = pool.begin().await.map_err(ApiError::Database)?;
    let reports = sqlx::query!(
        "SELECT status AS \"status: ReportStatus\", abandoned FROM backup_reports WHERE run_id = \
         $1 AND agent_id = $2 AND repo_id = $3 FOR UPDATE",
        run_id,
        agent_id,
        repo_id,
    )
    .fetch_all(&mut *tx)
    .await
    .map_err(ApiError::Database)?;
    let refused = reports.into_iter().find_map(|report| match report.status {
        ReportStatus::Cancelled => Some(DispatchLock::Cancelled),
        _ if report.abandoned => None,
        ReportStatus::Started
        | ReportStatus::Success
        | ReportStatus::Warning
        | ReportStatus::Failed => Some(DispatchLock::AlreadyStarted),
        ReportStatus::Pending | ReportStatus::Skipped => None,
    });
    if let Some(refused) = refused {
        tx.rollback().await.map_err(ApiError::Database)?;
        return Ok(refused);
    }
    Ok(DispatchLock::Locked(tx))
}
