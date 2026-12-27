// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! How the latest checks of a repository ended (the `check_results` table).

use shared::{time::Timestamp, types::ScheduleType};
use sqlx::PgPool;

use crate::error::ApiError;

/// Records how a check that the server itself ran on a repository ended. That
/// it could not be recorded is only logged: the result itself counts, whether
/// or not it can be remembered.
pub async fn remember_server_check(pool: &PgPool, repo_id: i64, passed: bool) {
    let recorded = sqlx::query!(
        "INSERT INTO check_results (repo_id, kind, success) VALUES ($1, $2, $3)",
        repo_id,
        ScheduleType::Check.to_string(),
        passed,
    )
    .execute(pool)
    .await;
    if let Err(e) = recorded {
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
               COALESCE((
                   SELECT BOOL_OR(NOT latest.success) FROM (
                       SELECT DISTINCT ON (c.kind) c.success FROM check_results c
                       WHERE c.repo_id = r.id
                       ORDER BY c.kind, c.finished_at DESC, c.id DESC
                   ) latest
               ), FALSE) AS "failed!",
               (SELECT MAX(c.finished_at) FROM check_results c
                WHERE c.repo_id = r.id AND c.success) AS "last_passed_at: Timestamp"
        FROM repos r
        "#
    )
    .fetch_all(pool)
    .await
    .map_err(ApiError::Database)
}
