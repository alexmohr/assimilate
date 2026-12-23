// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Backup runs that stay `started` although nothing runs them any more.

use shared::time::Timestamp;
use sqlx::PgPool;

use crate::error::ApiError;

/// A `started` backup run that was marked failed because nothing was
/// running it any more.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StaleRun {
    /// Agent that ran it.
    pub agent_id: i64,
    /// That agent's hostname.
    pub hostname: String,
    /// Repository the backup wrote to.
    pub repo_id: i64,
    /// Schedule that started it, if any.
    pub schedule_id: Option<i64>,
    /// The run's correlation id.
    pub run_id: Option<String>,
    /// The message the run was failed with.
    pub error_message: String,
}

/// Marks `agent_id`'s `started` runs failed that its agent, reconnecting as
/// the same process, no longer holds: `running` lists the run ids it is
/// still running, has queued, or has not delivered the result of yet. Runs
/// without a run id are left alone, since the agent cannot name them. A
/// failed run is `abandoned`: should its result arrive after all, it corrects
/// the report ([`super::settle_abandoned_backup_report`]).
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn fail_started_backups_not_running(
    pool: &PgPool,
    agent_id: i64,
    running: &[String],
) -> Result<Vec<StaleRun>, ApiError> {
    sqlx::query_as!(
        StaleRun,
        "UPDATE backup_reports br SET status = 'failed', abandoned = true, finished_at = NOW(), \
         error_message = 'Agent ''' || a.hostname || ''' reconnected without this backup: it is \
         no longer running it, and its result never arrived' FROM agents a WHERE a.id = \
         br.agent_id AND br.agent_id = $1 AND br.status = 'started' AND br.run_id IS NOT NULL AND \
         NOT (br.run_id = ANY($2)) RETURNING br.agent_id, a.hostname, br.repo_id, br.schedule_id, \
         br.run_id, br.error_message AS \"error_message!\"",
        agent_id,
        running,
    )
    .fetch_all(pool)
    .await
    .map_err(ApiError::Database)
}

/// Marks every run failed that has been `started` since before `cutoff`.
/// `limit_hours` names the limit in the message. A failed run is `abandoned`:
/// a borg that finished before the agent could be told to stop it still
/// corrects the report ([`super::settle_abandoned_backup_report`]).
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn fail_started_backups_older_than(
    pool: &PgPool,
    cutoff: Timestamp,
    limit_hours: i64,
) -> Result<Vec<StaleRun>, ApiError> {
    sqlx::query_as!(
        StaleRun,
        "UPDATE backup_reports br SET status = 'failed', abandoned = true, finished_at = NOW(), \
         error_message = 'The backup was still running on ''' || a.hostname || ''' after ' || \
         $2::BIGINT || ' hours, the limit set on the System page, so it was stopped and marked \
         failed. borg may have been stuck on a file it could not read; the agent''s log names it' \
         FROM agents a WHERE a.id = br.agent_id AND br.status = 'started' AND br.started_at < $1 \
         RETURNING br.agent_id, a.hostname, br.repo_id, br.schedule_id, br.run_id, \
         br.error_message AS \"error_message!\"",
        cutoff,
        limit_hours,
    )
    .fetch_all(pool)
    .await
    .map_err(ApiError::Database)
}
