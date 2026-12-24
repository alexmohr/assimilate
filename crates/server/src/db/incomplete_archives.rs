// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Archives of runs that lost a backup source, and the one catch-up each of
//! those runs gets - see `crate::incomplete`.

use shared::{archive_names, time::Timestamp, types::ScheduleType};
use sqlx::PgPool;

use crate::error::ApiError;

/// Notes that the run a completion reports on left an incomplete archive.
/// Called before the completion is written: the archive must never be on
/// record without this. The run counts whatever state it is in, as it may be
/// one the server has already given up on.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the update fails.
pub async fn mark_run_incomplete(
    pool: &PgPool,
    agent_id: i64,
    repo_id: i64,
    run_id: Option<&str>,
    started_at: Timestamp,
) -> Result<(), ApiError> {
    sqlx::query!(
        "UPDATE backup_reports SET incomplete = true WHERE agent_id = $1 AND repo_id = $2 AND \
         (run_id = $3 OR ($3::text IS NULL AND run_id IS NULL AND started_at = $4))",
        agent_id,
        repo_id,
        run_id,
        started_at,
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(())
}

/// The names of the repository's incomplete archives, set aside or not.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn list_incomplete_archives(
    pool: &PgPool,
    repo_id: i64,
) -> Result<Vec<String>, ApiError> {
    sqlx::query_scalar!(
        "SELECT DISTINCT archive_name AS \"archive_name!\" FROM backup_reports WHERE repo_id = $1 \
         AND incomplete AND archive_name IS NOT NULL ORDER BY 1",
        repo_id,
    )
    .fetch_all(pool)
    .await
    .map_err(ApiError::Database)
}

/// Moves everything on record about the archive `name` to `set_aside`, the
/// name borg now lists it under. The rename gave it a new borg id, so the old
/// one is forgotten. Records already made under the new name, by a sync that
/// saw it first, give way to the run's own. A failed run lists no archive: its
/// own is imported by the next sync, under the new name.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if a query fails.
pub async fn record_set_aside(
    pool: &PgPool,
    repo_id: i64,
    name: &str,
    set_aside: &str,
) -> Result<(), ApiError> {
    let mut tx = pool.begin().await.map_err(ApiError::Database)?;
    sqlx::query!(
        "DELETE FROM backup_reports WHERE repo_id = $1 AND archive_name = $2",
        repo_id,
        set_aside,
    )
    .execute(&mut *tx)
    .await
    .map_err(ApiError::Database)?;
    sqlx::query!(
        "UPDATE backup_reports SET archive_name = CASE WHEN status = 'failed' THEN NULL ELSE $3 \
         END WHERE repo_id = $1 AND archive_name = $2",
        repo_id,
        name,
        set_aside,
    )
    .execute(&mut *tx)
    .await
    .map_err(ApiError::Database)?;
    sqlx::query!(
        "DELETE FROM archives WHERE repo_id = $1 AND name = $2",
        repo_id,
        set_aside,
    )
    .execute(&mut *tx)
    .await
    .map_err(ApiError::Database)?;
    sqlx::query!(
        "UPDATE archives SET name = $3, borg_id = NULL WHERE repo_id = $1 AND name = $2",
        repo_id,
        name,
        set_aside,
    )
    .execute(&mut *tx)
    .await
    .map_err(ApiError::Database)?;
    sqlx::query!(
        "UPDATE repo_pending_deletions SET archive_name = $3 WHERE repo_id = $1 AND archive_name \
         = $2",
        repo_id,
        name,
        set_aside,
    )
    .execute(&mut *tx)
    .await
    .map_err(ApiError::Database)?;
    sqlx::query!(
        "DELETE FROM repo_vanished_archives WHERE repo_id = $1 AND archive_name = $2",
        repo_id,
        name,
    )
    .execute(&mut *tx)
    .await
    .map_err(ApiError::Database)?;
    tx.commit().await.map_err(ApiError::Database)
}

/// Marks the reports of archives a sync imported under a set-aside name as
/// incomplete: the name is all that is left of what their run reported.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the update fails.
pub async fn mark_imported_set_aside(pool: &PgPool, repo_id: i64) -> Result<(), ApiError> {
    sqlx::query!(
        "UPDATE backup_reports SET incomplete = true WHERE repo_id = $1 AND NOT incomplete AND \
         starts_with(archive_name, $2)",
        repo_id,
        archive_names::SET_ASIDE_PREFIX,
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(())
}

/// Queues the catch-up of an incomplete run, to start `not_before` at the
/// earliest. Does nothing when one was queued since the schedule's last
/// regular run, dispatched or not. Returns whether this call queued it.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the insert fails.
pub async fn queue_catch_up(
    pool: &PgPool,
    schedule_id: i64,
    agent_id: i64,
    repo_id: i64,
    run_started_at: Timestamp,
    not_before: Timestamp,
) -> Result<bool, ApiError> {
    let queued = sqlx::query!(
        "INSERT INTO incomplete_catch_ups (schedule_id, agent_id, repo_id, run_started_at, \
         not_before, expires_at) SELECT id, $2, $3, $4, $5, COALESCE(next_run_at, $5::timestamptz \
         + INTERVAL '1 day') FROM schedules WHERE id = $1 ON CONFLICT (schedule_id, agent_id, \
         repo_id) DO UPDATE SET run_started_at = EXCLUDED.run_started_at, not_before = \
         EXCLUDED.not_before, expires_at = EXCLUDED.expires_at, dispatched_at = NULL WHERE \
         incomplete_catch_ups.expires_at <= NOW()",
        schedule_id,
        agent_id,
        repo_id,
        run_started_at,
        not_before,
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?
    .rows_affected();
    Ok(queued > 0)
}

/// Forgets the catch-up of an incomplete run, because a complete archive was
/// written since.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the delete fails.
pub async fn settle_catch_up(
    pool: &PgPool,
    schedule_id: i64,
    agent_id: i64,
    repo_id: i64,
) -> Result<(), ApiError> {
    sqlx::query!(
        "DELETE FROM incomplete_catch_ups WHERE schedule_id = $1 AND agent_id = $2 AND repo_id = \
         $3",
        schedule_id,
        agent_id,
        repo_id,
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(())
}

/// One (schedule, agent, repository) whose incomplete run is due its catch-up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncompleteCatchUp {
    /// Schedule the run belonged to.
    pub schedule_id: i64,
    /// Its name.
    pub schedule_name: String,
    /// What it runs.
    pub schedule_type: ScheduleType,
    /// Its cron expression, needed to advance `next_run_at` past a catch-up.
    pub cron_expression: String,
    /// Its next regular run.
    pub next_run_at: Option<Timestamp>,
    /// Its catch-up cutoff.
    pub min_lead_minutes: i32,
    /// Agent that ran it.
    pub agent_id: i64,
    /// That agent's hostname.
    pub hostname: String,
    /// Repository the incomplete archive is in.
    pub repo_id: i64,
    /// When the incomplete run started.
    pub run_started_at: Timestamp,
}

/// The catch-ups due at `now`, of targets the schedule still backs up, in the
/// order the schedule writes its repositories. Drops the ones the schedule's
/// next regular run has taken over.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if a query fails.
pub async fn list_due_catch_ups(
    pool: &PgPool,
    now: Timestamp,
) -> Result<Vec<IncompleteCatchUp>, ApiError> {
    sqlx::query!(
        "DELETE FROM incomplete_catch_ups WHERE expires_at <= $1",
        now,
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?;
    sqlx::query_as!(
        IncompleteCatchUp,
        "SELECT s.id AS schedule_id, s.name AS schedule_name, s.schedule_type AS \"schedule_type: \
         ScheduleType\", s.cron_expression, s.next_run_at, s.catch_up_min_lead_minutes AS \
         min_lead_minutes, a.id AS agent_id, a.hostname, c.repo_id, c.run_started_at FROM \
         incomplete_catch_ups c JOIN schedules s ON s.id = c.schedule_id JOIN agents a ON a.id = \
         c.agent_id JOIN repos r ON r.id = c.repo_id JOIN schedule_repos sr ON sr.schedule_id = \
         c.schedule_id AND sr.repo_id = c.repo_id JOIN schedule_targets st ON st.schedule_id = \
         c.schedule_id AND st.agent_id = c.agent_id WHERE c.dispatched_at IS NULL AND \
         c.not_before <= $1 AND s.enabled AND r.enabled AND NOT a.is_hidden ORDER BY s.id, a.id, \
         sr.execution_order, c.repo_id",
        now,
    )
    .fetch_all(pool)
    .await
    .map_err(ApiError::Database)
}

/// Takes a catch-up, so it is started once. Returns whether this call took
/// it. The row stays, to keep the catch-up's own run from queueing another.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the update fails.
pub async fn take_catch_up(
    pool: &PgPool,
    catch_up: &IncompleteCatchUp,
    now: Timestamp,
) -> Result<bool, ApiError> {
    let taken = sqlx::query!(
        "UPDATE incomplete_catch_ups SET dispatched_at = $4 WHERE schedule_id = $1 AND agent_id = \
         $2 AND repo_id = $3 AND dispatched_at IS NULL",
        catch_up.schedule_id,
        catch_up.agent_id,
        catch_up.repo_id,
        now,
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?
    .rows_affected();
    Ok(taken > 0)
}
