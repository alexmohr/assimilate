// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Restore tests (the `restore_tests` table): which archives are due for one,
//! and how the tests of each schedule target ended.
//!
//! A schedule target is one host's archives in one repository.

use shared::{restore_test::RestoreTestStatus, time::Timestamp};
use sqlx::PgPool;
use uuid::Uuid;

use crate::error::ApiError;

/// A schedule target with an archive to test.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestableTarget {
    /// The schedule that wrote the archive.
    pub schedule_id: i64,
    /// Its name.
    pub schedule_name: String,
    /// The host the archive is of.
    pub agent_id: i64,
    /// Its hostname.
    pub hostname: String,
    /// The repository holding the archive.
    pub repo_id: i64,
    /// Its name.
    pub repo_name: String,
    /// The newest archive a backup of the target wrote.
    pub archive_name: String,
}

/// Which targets [`testable_targets`] returns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wanted {
    /// Those of enabled schedules whose interval has passed at this time.
    Due(Timestamp),
    /// Every target of this schedule, due or not.
    Schedule(i64),
}

/// The targets of backup schedules that test their archives, with the newest
/// archive that still exists of each. A target without one is left out, and
/// so is one whose test is still under way.
///
/// A test that could not run is due again after a day rather than after the
/// whole interval, since it answered nothing.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn testable_targets(
    pool: &PgPool,
    wanted: Wanted,
) -> Result<Vec<TestableTarget>, ApiError> {
    let (due_at, schedule_id) = match wanted {
        Wanted::Due(now) => (Some(now), None),
        Wanted::Schedule(id) => (None, Some(id)),
    };
    sqlx::query_as!(
        TestableTarget,
        "SELECT s.id AS schedule_id, s.name AS schedule_name, a.id AS agent_id, a.hostname, r.id \
         AS repo_id, r.name AS repo_name, newest.archive_name AS \"archive_name!\" FROM schedules \
         s JOIN schedule_targets st ON st.schedule_id = s.id JOIN agents a ON a.id = st.agent_id \
         JOIN schedule_repos sr ON sr.schedule_id = s.id JOIN repos r ON r.id = sr.repo_id CROSS \
         JOIN LATERAL (SELECT br.archive_name FROM backup_reports br JOIN archives ar ON \
         ar.repo_id = br.repo_id AND ar.name = br.archive_name WHERE br.schedule_id = s.id AND \
         br.agent_id = a.id AND br.repo_id = r.id AND br.status IN ('success', 'warning') ORDER \
         BY br.started_at DESC LIMIT 1) newest WHERE s.schedule_type = 'backup' AND \
         s.restore_test_interval_days > 0 AND r.enabled AND NOT a.is_hidden AND ($2::BIGINT IS \
         NULL OR s.id = $2) AND ($1::TIMESTAMPTZ IS NULL OR s.enabled) AND NOT EXISTS (SELECT 1 \
         FROM restore_tests rt WHERE rt.schedule_id = s.id AND rt.agent_id = a.id AND rt.repo_id \
         = r.id AND (rt.status = 'running' OR rt.started_at > $1::TIMESTAMPTZ - CASE rt.status \
         WHEN 'not_run' THEN INTERVAL '1 day' ELSE make_interval(days => \
         s.restore_test_interval_days) END)) ORDER BY s.id, st.execution_order, sr.execution_order",
        due_at as Option<Timestamp>,
        schedule_id,
    )
    .fetch_all(pool)
    .await
    .map_err(ApiError::Database)
}

/// Records that a test of `target` is under way and returns its id, or
/// `None` when another one of the same target already is.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn start(pool: &PgPool, target: &TestableTarget) -> Result<Option<Uuid>, ApiError> {
    let id = Uuid::new_v4();
    let inserted = sqlx::query!(
        "INSERT INTO restore_tests (id, schedule_id, agent_id, repo_id, archive_name, status) \
         VALUES ($1, $2, $3, $4, $5, 'running') ON CONFLICT DO NOTHING",
        id,
        target.schedule_id,
        target.agent_id,
        target.repo_id,
        target.archive_name,
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok((inserted.rows_affected() > 0).then_some(id))
}

/// How a test ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    /// Passed, failed, or not run.
    pub status: RestoreTestStatus,
    /// Files that came back as the archive describes them.
    pub files_verified: i32,
    /// Their bytes.
    pub bytes_verified: i64,
    /// Why it did not pass.
    pub error_message: Option<String>,
}

/// Records how the test `id` ended.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn finish(pool: &PgPool, id: Uuid, outcome: &Outcome) -> Result<(), ApiError> {
    sqlx::query!(
        "UPDATE restore_tests SET status = $2, files_verified = $3, bytes_verified = $4, \
         error_message = $5, finished_at = NOW() WHERE id = $1 AND status = 'running'",
        id,
        outcome.status.to_string(),
        outcome.files_verified,
        outcome.bytes_verified,
        outcome.error_message,
    )
    .execute(pool)
    .await
    .map(drop)
    .map_err(ApiError::Database)
}

/// Ends the tests an earlier server process left under way: nothing waits on
/// their agents any more. Returns how many there were.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn release_interrupted(pool: &PgPool) -> Result<u64, ApiError> {
    sqlx::query!(
        "UPDATE restore_tests SET status = 'not_run', finished_at = NOW(), error_message = 'the \
         server restarted during the test' WHERE status = 'running'"
    )
    .execute(pool)
    .await
    .map(|result| result.rows_affected())
    .map_err(ApiError::Database)
}

/// Deletes tests that ended before `cutoff`, except those a target's state is
/// read from: its latest passed test and everything since. Returns how many
/// were deleted.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn delete_before(pool: &PgPool, cutoff: Timestamp) -> Result<u64, ApiError> {
    sqlx::query!(
        "DELETE FROM restore_tests rt WHERE rt.finished_at < $1 AND EXISTS (SELECT 1 FROM \
         restore_tests newer WHERE newer.schedule_id = rt.schedule_id AND newer.agent_id = \
         rt.agent_id AND newer.repo_id = rt.repo_id AND newer.status = 'passed' AND \
         newer.started_at > rt.started_at)",
        cutoff as Timestamp,
    )
    .execute(pool)
    .await
    .map(|result| result.rows_affected())
    .map_err(ApiError::Database)
}

/// How the tests of one schedule target ended so far.
#[derive(Debug, Clone)]
pub struct TargetTests {
    /// The schedule whose archives are tested.
    pub schedule_id: i64,
    /// Its name.
    pub schedule_name: String,
    /// Whether the schedule runs.
    pub schedule_enabled: bool,
    /// How often it tests, in days.
    pub interval_days: i32,
    /// The host the archives are of.
    pub agent_id: i64,
    /// Its hostname.
    pub hostname: String,
    /// The repository the archives are in.
    pub repo_id: i64,
    /// Its name.
    pub repo_name: String,
    /// Whether a test is under way.
    pub running: bool,
    /// When a test last passed.
    pub verified_at: Option<Timestamp>,
    /// When the first test since then was tried.
    pub tried_since: Option<Timestamp>,
    /// Whether the latest test that passed or failed did fail.
    pub failed: bool,
    /// How the latest finished test ended.
    pub last_status: Option<RestoreTestStatus>,
    /// When it did.
    pub last_finished_at: Option<Timestamp>,
    /// The archive it tested.
    pub last_archive_name: Option<String>,
    /// How many files it verified.
    pub last_files: Option<i32>,
    /// How many bytes it verified.
    pub last_bytes: Option<i64>,
    /// Why it did not pass.
    pub last_error: Option<String>,
}

/// Every target of the backup schedules that test their archives.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn list_targets(pool: &PgPool) -> Result<Vec<TargetTests>, ApiError> {
    sqlx::query_as!(
        TargetTests,
        "SELECT s.id AS schedule_id, s.name AS schedule_name, s.enabled AS schedule_enabled, \
         s.restore_test_interval_days AS interval_days, a.id AS agent_id, a.hostname, r.id AS \
         repo_id, r.name AS repo_name, EXISTS (SELECT 1 FROM restore_tests rt WHERE \
         rt.schedule_id = s.id AND rt.agent_id = a.id AND rt.repo_id = r.id AND rt.status = \
         'running') AS \"running!\", passed.finished_at AS \"verified_at?\", (SELECT \
         MIN(rt.started_at) FROM restore_tests rt WHERE rt.schedule_id = s.id AND rt.agent_id = \
         a.id AND rt.repo_id = r.id AND (passed.started_at IS NULL OR rt.started_at > \
         passed.started_at)) AS \"tried_since: Timestamp\", COALESCE((SELECT rt.status = 'failed' \
         FROM restore_tests rt WHERE rt.schedule_id = s.id AND rt.agent_id = a.id AND rt.repo_id \
         = r.id AND rt.status IN ('passed', 'failed') ORDER BY rt.started_at DESC LIMIT 1), \
         FALSE) AS \"failed!\", latest.status AS \"last_status?: RestoreTestStatus\", \
         latest.finished_at AS \"last_finished_at?\", latest.archive_name AS \
         \"last_archive_name?\", latest.files_verified AS \"last_files?\", latest.bytes_verified \
         AS \"last_bytes?\", latest.error_message AS \"last_error?\" FROM schedules s JOIN \
         schedule_targets st ON st.schedule_id = s.id JOIN agents a ON a.id = st.agent_id JOIN \
         schedule_repos sr ON sr.schedule_id = s.id JOIN repos r ON r.id = sr.repo_id LEFT JOIN \
         LATERAL (SELECT rt.started_at, rt.finished_at FROM restore_tests rt WHERE rt.schedule_id \
         = s.id AND rt.agent_id = a.id AND rt.repo_id = r.id AND rt.status = 'passed' ORDER BY \
         rt.started_at DESC LIMIT 1) passed ON TRUE LEFT JOIN LATERAL (SELECT rt.status, \
         rt.finished_at, rt.archive_name, rt.files_verified, rt.bytes_verified, rt.error_message \
         FROM restore_tests rt WHERE rt.schedule_id = s.id AND rt.agent_id = a.id AND rt.repo_id \
         = r.id AND rt.status <> 'running' ORDER BY rt.started_at DESC LIMIT 1) latest ON TRUE \
         WHERE s.schedule_type = 'backup' AND s.restore_test_interval_days > 0 ORDER BY s.id, \
         st.execution_order, sr.execution_order"
    )
    .fetch_all(pool)
    .await
    .map_err(ApiError::Database)
}
