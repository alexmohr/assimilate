// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The server's backup of itself: its settings, destinations and runs.

use shared::{
    server_backup::{ARCHIVE_PREFIX, ServerBackupOutcome},
    time::Timestamp,
    types::BorgEncryption,
};
use sqlx::PgPool;

use crate::error::ApiError;

/// How long finished runs are kept.
const RUN_HISTORY_DAYS: i32 = 180;

/// The settings row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsRow {
    /// Whether it runs on its schedule.
    pub enabled: bool,
    /// When it runs.
    pub cron_expression: String,
    /// Daily archives to keep.
    pub keep_daily: i32,
    /// Weekly archives to keep.
    pub keep_weekly: i32,
    /// Monthly archives to keep.
    pub keep_monthly: i32,
    /// When it next runs.
    pub next_run_at: Option<Timestamp>,
    /// When a recovery kit was last exported.
    pub kit_exported_at: Option<Timestamp>,
    /// A keyed digest of what that kit held.
    pub kit_fingerprint: Option<Vec<u8>>,
}

/// The settings an admin changes.
#[derive(Debug, Clone, Copy)]
pub struct SettingsUpdate<'a> {
    /// Whether it runs on its schedule.
    pub enabled: bool,
    /// When it runs.
    pub cron_expression: &'a str,
    /// Daily archives to keep.
    pub keep_daily: i32,
    /// Weekly archives to keep.
    pub keep_weekly: i32,
    /// Monthly archives to keep.
    pub keep_monthly: i32,
    /// When it next runs.
    pub next_run_at: Option<Timestamp>,
    /// The repositories to back up into, replacing the earlier ones.
    pub repo_ids: &'a [i64],
}

/// A repository as a destination of the server backup.
#[derive(Debug, Clone)]
pub struct DestinationRow {
    /// Repository ID.
    pub repo_id: i64,
    /// Repository name.
    pub name: String,
    /// Encryption mode.
    pub encryption: BorgEncryption,
    /// Whether the server backs itself up into it.
    pub selected: bool,
    /// Whether its login is append-only.
    pub append_only: bool,
    /// The hosts that hold its passphrase.
    pub shared_with: Vec<String>,
    /// When a server backup last succeeded there.
    pub last_success_at: Option<Timestamp>,
}

/// One run into one repository.
#[derive(Debug, Clone)]
pub struct RunRow {
    /// Run ID.
    pub id: i64,
    /// Repository ID.
    pub repo_id: i64,
    /// Repository name.
    pub repo_name: String,
    /// When it started.
    pub started_at: Timestamp,
    /// When it ended.
    pub finished_at: Option<Timestamp>,
    /// How it ended.
    pub outcome: Option<ServerBackupOutcome>,
    /// The archive it wrote.
    pub archive_name: Option<String>,
    /// The archive's original size.
    pub size_bytes: Option<i64>,
    /// What went wrong.
    pub error: Option<String>,
}

/// How a run ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunResult {
    /// How it ended.
    pub outcome: ServerBackupOutcome,
    /// The archive it wrote.
    pub archive_name: Option<String>,
    /// The archive's original size.
    pub size_bytes: Option<i64>,
    /// What went wrong.
    pub error: Option<String>,
}

/// The settings.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn get_settings(pool: &PgPool) -> Result<SettingsRow, ApiError> {
    sqlx::query_as!(
        SettingsRow,
        "SELECT enabled, cron_expression, keep_daily, keep_weekly, keep_monthly, next_run_at, \
         kit_exported_at, kit_fingerprint FROM server_backup_settings"
    )
    .fetch_one(pool)
    .await
    .map_err(ApiError::Database)
}

/// Replaces the settings and the destinations.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if a query fails, such as for a repository
/// deleted meanwhile.
pub async fn update_settings(pool: &PgPool, update: SettingsUpdate<'_>) -> Result<(), ApiError> {
    let mut tx = pool.begin().await?;
    sqlx::query!(
        "UPDATE server_backup_settings SET enabled = $1, cron_expression = $2, keep_daily = $3, \
         keep_weekly = $4, keep_monthly = $5, next_run_at = $6",
        update.enabled,
        update.cron_expression,
        update.keep_daily,
        update.keep_weekly,
        update.keep_monthly,
        update.next_run_at,
    )
    .execute(&mut *tx)
    .await?;
    sqlx::query!(
        "DELETE FROM server_backup_repos WHERE repo_id <> ALL($1)",
        update.repo_ids
    )
    .execute(&mut *tx)
    .await?;
    sqlx::query!(
        "INSERT INTO server_backup_repos (repo_id) SELECT * FROM UNNEST($1::BIGINT[]) ON CONFLICT \
         DO NOTHING",
        update.repo_ids
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await.map_err(ApiError::Database)
}

/// Claims a run that has come due by moving the next one to `next`, so that
/// one tick starts it only once. Returns whether there was one to claim.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn claim_due(
    pool: &PgPool,
    now: Timestamp,
    next: Option<Timestamp>,
) -> Result<bool, ApiError> {
    let claimed = sqlx::query!(
        "UPDATE server_backup_settings SET next_run_at = $2 WHERE enabled AND next_run_at <= $1",
        now,
        next,
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(claimed.rows_affected() > 0)
}

/// Notes that a recovery kit was exported.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn record_kit_export(pool: &PgPool, fingerprint: &[u8]) -> Result<(), ApiError> {
    sqlx::query!(
        "UPDATE server_backup_settings SET kit_exported_at = NOW(), kit_fingerprint = $1",
        fingerprint
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(())
}

/// Whether `repo_id` may hold backups of the server: it is chosen for them,
/// one was ever started there, or a repository copy put one there, as copies
/// once did. A run that failed or was stopped counts, as it may have left an
/// archive behind.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn may_hold_server_backups(pool: &PgPool, repo_id: i64) -> Result<bool, ApiError> {
    sqlx::query_scalar!(
        r#"SELECT EXISTS (SELECT 1 FROM server_backup_repos WHERE repo_id = $1)
                  OR EXISTS (SELECT 1 FROM server_backup_runs WHERE repo_id = $1)
                  OR EXISTS (SELECT 1 FROM repo_copies c
                             JOIN repo_copy_archives a ON a.repo_id = c.repo_id
                             WHERE c.target_repo_id = $1
                               AND starts_with(a.archive_name, $2)) AS "held!""#,
        repo_id,
        ARCHIVE_PREFIX,
    )
    .fetch_one(pool)
    .await
    .map_err(ApiError::Database)
}

/// Every repository, with what matters for choosing it, by name.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn list_destinations(pool: &PgPool) -> Result<Vec<DestinationRow>, ApiError> {
    sqlx::query_as!(
        DestinationRow,
        r#"SELECT r.id AS repo_id, r.name,
                  r.encryption AS "encryption: BorgEncryption",
                  EXISTS (SELECT 1 FROM server_backup_repos b WHERE b.repo_id = r.id)
                      AS "selected!",
                  EXISTS (SELECT 1 FROM append_only_logins l
                          WHERE l.repo_host_id = r.repo_host_id AND l.ssh_user = r.ssh_user)
                      AS "append_only!",
                  ARRAY(SELECT DISTINCT a.hostname FROM schedule_repos sr
                        JOIN schedule_targets st ON st.schedule_id = sr.schedule_id
                        JOIN agents a ON a.id = st.agent_id
                        WHERE sr.repo_id = r.id ORDER BY a.hostname) AS "shared_with!",
                  (SELECT MAX(run.finished_at) FROM server_backup_runs run
                   WHERE run.repo_id = r.id AND run.outcome IN ('ok', 'warning'))
                      AS last_success_at
           FROM repos r ORDER BY r.name"#
    )
    .fetch_all(pool)
    .await
    .map_err(ApiError::Database)
}

/// Notes that a backup into `repo_id` starts, and forgets runs that are long
/// over. Returns the run's ID.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if a query fails.
pub async fn start_run(pool: &PgPool, repo_id: i64) -> Result<i64, ApiError> {
    sqlx::query!(
        "DELETE FROM server_backup_runs old WHERE old.repo_id = $1 AND old.started_at < NOW() - \
         make_interval(days => $2) AND EXISTS (SELECT 1 FROM server_backup_runs newer WHERE \
         newer.repo_id = old.repo_id AND newer.started_at > old.started_at AND newer.outcome IN \
         ('ok', 'warning'))",
        repo_id,
        RUN_HISTORY_DAYS,
    )
    .execute(pool)
    .await?;
    sqlx::query_scalar!(
        "INSERT INTO server_backup_runs (repo_id) VALUES ($1) RETURNING id",
        repo_id
    )
    .fetch_one(pool)
    .await
    .map_err(ApiError::Database)
}

/// Records how a run ended.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn finish_run(pool: &PgPool, run_id: i64, result: &RunResult) -> Result<(), ApiError> {
    sqlx::query!(
        "UPDATE server_backup_runs SET finished_at = NOW(), outcome = $2, archive_name = $3, \
         size_bytes = $4, error = $5 WHERE id = $1",
        run_id,
        result.outcome.to_string(),
        result.archive_name,
        result.size_bytes,
        result.error,
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(())
}

/// Ends the runs a server that is gone left open: one that crashed, or the
/// one a recovered database was dumped by. Returns how many there were.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn fail_interrupted_runs(pool: &PgPool) -> Result<u64, ApiError> {
    let ended = sqlx::query!(
        "UPDATE server_backup_runs SET finished_at = NOW(), outcome = 'cancelled', error = 'the \
         server stopped while this backup was running' WHERE outcome IS NULL"
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(ended.rows_affected())
}

/// The latest `limit` runs, newest first.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn list_runs(pool: &PgPool, limit: i64) -> Result<Vec<RunRow>, ApiError> {
    sqlx::query_as!(
        RunRow,
        r#"SELECT run.id, run.repo_id, r.name AS repo_name,
                  run.started_at,
                  run.finished_at,
                  run.outcome AS "outcome: ServerBackupOutcome",
                  run.archive_name, run.size_bytes, run.error
           FROM server_backup_runs run JOIN repos r ON r.id = run.repo_id
           ORDER BY run.started_at DESC, run.id DESC LIMIT $1"#,
        limit
    )
    .fetch_all(pool)
    .await
    .map_err(ApiError::Database)
}
