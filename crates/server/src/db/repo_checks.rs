// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! How the latest checks of a repository ended (the `repo_checks` table).

use shared::{time::Timestamp, types::ScheduleType};
use sqlx::PgPool;

use crate::error::ApiError;

/// Records that a check of `kind` of a repository ended just now.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails, such as for a
/// `kind` that is no check.
pub async fn record(
    pool: &PgPool,
    repo_id: i64,
    kind: ScheduleType,
    passed: bool,
) -> Result<(), ApiError> {
    sqlx::query!(
        "INSERT INTO repo_checks (repo_id, kind, passed, last_passed_at) VALUES ($1, $2, $3, CASE \
         WHEN $3 THEN NOW() END) ON CONFLICT (repo_id, kind) DO UPDATE SET passed = \
         EXCLUDED.passed, finished_at = NOW(), last_passed_at = COALESCE(EXCLUDED.last_passed_at, \
         repo_checks.last_passed_at)",
        repo_id,
        kind.to_string(),
        passed,
    )
    .execute(pool)
    .await
    .map(drop)
    .map_err(ApiError::Database)
}

/// Records it as [`record`] does, and only logs when that fails: the result
/// itself counts, whether or not it can be remembered.
pub async fn remember(pool: &PgPool, repo_id: i64, kind: ScheduleType, passed: bool) {
    if let Err(e) = record(pool, repo_id, kind, passed).await {
        tracing::error!(repo_id, error = %e, "failed to record how a check ended");
    }
}

/// Where the checks of one repository stand.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RepoChecks {
    /// The repository.
    pub repo_id: i64,
    /// Whether an enabled schedule, or the maintenance of an append-only
    /// repository, checks it.
    pub planned: bool,
    /// Whether the latest check or the latest verify did not pass.
    pub failed: bool,
    /// When either last passed.
    pub last_passed_at: Option<Timestamp>,
}

/// The checks of every repository.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn list(pool: &PgPool) -> Result<Vec<RepoChecks>, ApiError> {
    sqlx::query_as!(
        RepoChecks,
        r#"
        SELECT r.id AS repo_id,
               (EXISTS (
                   SELECT 1 FROM schedules s
                   JOIN schedule_repos sr ON sr.schedule_id = s.id
                   WHERE sr.repo_id = r.id AND s.enabled AND s.schedule_type IN ('check', 'verify')
               ) OR EXISTS (
                   SELECT 1 FROM repo_maintenance m
                   JOIN append_only_logins l
                     ON l.repo_host_id = r.repo_host_id AND l.ssh_user = r.ssh_user
                   WHERE m.repo_id = r.id AND m.check_before_prune
               )) AS "planned!",
               COALESCE(BOOL_OR(NOT c.passed), FALSE) AS "failed!",
               MAX(c.last_passed_at) AS "last_passed_at: Timestamp"
        FROM repos r
        LEFT JOIN repo_checks c ON c.repo_id = r.id
        GROUP BY r.id
        "#
    )
    .fetch_all(pool)
    .await
    .map_err(ApiError::Database)
}
