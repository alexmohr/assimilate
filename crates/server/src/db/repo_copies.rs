// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Copies of a repository's archives in another repository: which one, when,
//! how the last run went and which archives made it there.

use shared::{offsite::OffsiteCopyOutcome, time::Timestamp};
use sqlx::PgPool;

use super::offsite::{BehindCopy, DueCopy};
use crate::{error::ApiError, maintenance::listing::BorgArchiveId};

/// A repository's copy in another repository.
#[derive(Clone)]
pub struct RepoCopyRow {
    /// The repository the archives are copied to.
    pub target_repo_id: i64,
    /// Its name.
    pub target_repo_name: String,
    /// Whether copies run by themselves.
    pub enabled: bool,
    /// Whether each backup is followed by a copy.
    pub after_backup: bool,
    /// Cron expression, in the server's timezone.
    pub cron_expression: String,
    /// Hours after which the copy counts as behind.
    pub max_lag_hours: Option<i32>,
    /// When the next scheduled copy runs.
    pub next_run_at: Option<Timestamp>,
    /// When the last copy ended.
    pub last_run_at: Option<Timestamp>,
    /// How the last copy ended.
    pub last_outcome: Option<OffsiteCopyOutcome>,
    /// Why the last copy did not succeed.
    pub last_error: Option<String>,
    /// When the target last had every archive.
    pub last_synced_at: Option<Timestamp>,
    /// When the copy was set up.
    pub created_at: Timestamp,
    /// Archives that made it to the target.
    pub copied_archives: i64,
    /// Size of the target repository, once it was read.
    pub target_bytes: Option<i64>,
}

/// What an admin sets for a repository's copy.
pub struct RepoCopySettings<'a> {
    /// The repository the archives are copied to.
    pub target_repo_id: i64,
    /// Whether copies run by themselves.
    pub enabled: bool,
    /// Whether each backup is followed by a copy.
    pub after_backup: bool,
    /// Cron expression, in the server's timezone.
    pub cron_expression: &'a str,
    /// Hours after which the copy counts as behind.
    pub max_lag_hours: Option<i32>,
    /// When the next scheduled copy runs.
    pub next_run_at: Option<Timestamp>,
}

/// The repository's copy, if one is set up.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn get(pool: &PgPool, repo_id: i64) -> Result<Option<RepoCopyRow>, ApiError> {
    sqlx::query_as!(
        RepoCopyRow,
        r#"SELECT c.target_repo_id, r.name AS target_repo_name, c.enabled, c.after_backup,
             c.cron_expression, c.max_lag_hours, c.next_run_at, c.last_run_at,
             c.last_outcome AS "last_outcome: OffsiteCopyOutcome", c.last_error, c.last_synced_at,
             c.created_at,
             (SELECT COUNT(*) FROM repo_copy_archives a WHERE a.repo_id = c.repo_id)
               AS "copied_archives!",
             s.deduplicated_size AS "target_bytes?"
           FROM repo_copies c
           JOIN repos r ON r.id = c.target_repo_id
           LEFT JOIN repo_stats s ON s.repo_id = c.target_repo_id
           WHERE c.repo_id = $1"#,
        repo_id,
    )
    .fetch_optional(pool)
    .await
    .map_err(ApiError::Database)
}

/// Whether `target_repo_id`'s archives already end up in `repo_id`, directly
/// or through other repositories: copying the other way round as well would
/// send every archive in circles.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn leads_back(
    pool: &PgPool,
    repo_id: i64,
    target_repo_id: i64,
) -> Result<bool, ApiError> {
    sqlx::query_scalar!(
        r#"WITH RECURSIVE reached(id) AS (
             SELECT target_repo_id FROM repo_copies WHERE repo_id = $2
             UNION
             SELECT c.target_repo_id FROM repo_copies c JOIN reached ON c.repo_id = reached.id
           )
           SELECT EXISTS (SELECT 1 FROM reached WHERE id = $1) AS "found!""#,
        repo_id,
        target_repo_id,
    )
    .fetch_one(pool)
    .await
    .map_err(ApiError::Database)
}

/// Sets up a repository's copy or changes its settings. Copying to another
/// repository starts over, so what was known about the last one goes.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn save(
    pool: &PgPool,
    repo_id: i64,
    settings: &RepoCopySettings<'_>,
) -> Result<(), ApiError> {
    let mut tx = pool.begin().await?;
    sqlx::query!(
        "DELETE FROM repo_copies WHERE repo_id = $1 AND target_repo_id <> $2",
        repo_id,
        settings.target_repo_id,
    )
    .execute(&mut *tx)
    .await?;
    sqlx::query!(
        "INSERT INTO repo_copies (repo_id, target_repo_id, enabled, after_backup, \
         cron_expression, max_lag_hours, next_run_at) VALUES ($1, $2, $3, $4, $5, $6, $7) ON \
         CONFLICT (repo_id) DO UPDATE SET enabled = EXCLUDED.enabled, after_backup = \
         EXCLUDED.after_backup, cron_expression = EXCLUDED.cron_expression, max_lag_hours = \
         EXCLUDED.max_lag_hours, next_run_at = EXCLUDED.next_run_at, behind_notified_at = NULL",
        repo_id,
        settings.target_repo_id,
        settings.enabled,
        settings.after_backup,
        settings.cron_expression,
        settings.max_lag_hours,
        settings.next_run_at,
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// Forgets a repository's copy. Returns whether there was one.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn delete(pool: &PgPool, repo_id: i64) -> Result<bool, ApiError> {
    let deleted = sqlx::query!("DELETE FROM repo_copies WHERE repo_id = $1", repo_id)
        .execute(pool)
        .await?;
    Ok(deleted.rows_affected() > 0)
}

/// The enabled copies whose next run is at or before `now`.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn list_due(pool: &PgPool, now: Timestamp) -> Result<Vec<DueCopy>, ApiError> {
    sqlx::query_as!(
        DueCopy,
        "SELECT repo_id, cron_expression FROM repo_copies WHERE enabled AND next_run_at <= $1 \
         ORDER BY next_run_at",
        now,
    )
    .fetch_all(pool)
    .await
    .map_err(ApiError::Database)
}

/// Moves the next scheduled copy.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn set_next_run(
    pool: &PgPool,
    repo_id: i64,
    next_run_at: Option<Timestamp>,
) -> Result<(), ApiError> {
    sqlx::query!(
        "UPDATE repo_copies SET next_run_at = $2 WHERE repo_id = $1",
        repo_id,
        next_run_at,
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// Records that the target had every archive at `synced_at`.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn record_success(
    pool: &PgPool,
    repo_id: i64,
    synced_at: Timestamp,
) -> Result<(), ApiError> {
    sqlx::query!(
        "UPDATE repo_copies SET last_run_at = NOW(), last_outcome = $2, last_error = NULL, \
         last_synced_at = $3, behind_notified_at = NULL WHERE repo_id = $1",
        repo_id,
        OffsiteCopyOutcome::Ok.to_string(),
        synced_at,
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// Records a run that left archives out. When the target last had all of them
/// stays.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn record_failure(pool: &PgPool, repo_id: i64, error: &str) -> Result<(), ApiError> {
    sqlx::query!(
        "UPDATE repo_copies SET last_run_at = NOW(), last_outcome = $2, last_error = $3 WHERE \
         repo_id = $1",
        repo_id,
        OffsiteCopyOutcome::Failed.to_string(),
        error,
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// The enabled copies that fell behind and were not returned here before.
/// Each is returned once until a copy succeeds or its settings change.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn claim_behind(pool: &PgPool, now: Timestamp) -> Result<Vec<BehindCopy>, ApiError> {
    sqlx::query_as!(
        BehindCopy,
        r#"UPDATE repo_copies SET behind_notified_at = $1
           WHERE enabled AND behind_notified_at IS NULL
             AND COALESCE(last_synced_at, created_at)
                 < $1::timestamptz - make_interval(hours => max_lag_hours)
           RETURNING repo_id, last_synced_at, max_lag_hours AS "max_lag_hours!""#,
        now,
    )
    .fetch_all(pool)
    .await
    .map_err(ApiError::Database)
}

/// The ids, in the source, of the archives that made it to the target.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn copied(pool: &PgPool, repo_id: i64) -> Result<Vec<String>, ApiError> {
    sqlx::query_scalar!(
        "SELECT archive_id FROM repo_copy_archives WHERE repo_id = $1",
        repo_id,
    )
    .fetch_all(pool)
    .await
    .map_err(ApiError::Database)
}

/// Records that an archive made it to `target_repo_id`. Does nothing if the
/// repository is copied elsewhere by now.
///
/// The target gets the source's record of the backup run too: borg cannot
/// always write the host the archive is from into the copy, and without the
/// record it would be listed under a host named like the server.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if a query fails.
pub async fn record_copied(
    pool: &PgPool,
    (repo_id, target_repo_id): (i64, i64),
    id: &BorgArchiveId,
    name: &str,
) -> Result<(), ApiError> {
    let mut tx = pool.begin().await?;
    sqlx::query!(
        "INSERT INTO backup_reports (agent_id, repo_id, started_at, finished_at, status, \
         original_size, compressed_size, deduplicated_size, files_processed, duration_secs, \
         warnings, borg_version, matched, archive_name, incomplete) SELECT agent_id, $2, \
         started_at, finished_at, status, original_size, compressed_size, deduplicated_size, \
         files_processed, duration_secs, warnings, borg_version, matched, archive_name, \
         incomplete FROM backup_reports WHERE repo_id = $1 AND archive_name = $3 ORDER BY \
         started_at DESC LIMIT 1 ON CONFLICT DO NOTHING",
        repo_id,
        target_repo_id,
        name,
    )
    .execute(&mut *tx)
    .await?;
    sqlx::query!(
        "INSERT INTO repo_copy_archives (repo_id, archive_id, archive_name) SELECT repo_id, $3, \
         $4 FROM repo_copies WHERE repo_id = $1 AND target_repo_id = $2 ON CONFLICT DO NOTHING",
        repo_id,
        target_repo_id,
        id.as_str(),
        name,
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// Forgets the archives of these `names` that were copied to `target_repo_id`,
/// because an undo took them out of it. The next copy brings them back.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn forget_undone(
    pool: &PgPool,
    target_repo_id: i64,
    names: &[String],
) -> Result<(), ApiError> {
    sqlx::query!(
        "DELETE FROM repo_copy_archives a USING repo_copies c WHERE c.repo_id = a.repo_id AND \
         c.target_repo_id = $1 AND a.archive_name = ANY($2)",
        target_repo_id,
        names,
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// Forgets the copied archives that are not in the source any more. Their
/// copies stay.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn forget_gone(pool: &PgPool, repo_id: i64, listed: &[String]) -> Result<(), ApiError> {
    sqlx::query!(
        "DELETE FROM repo_copy_archives WHERE repo_id = $1 AND archive_id <> ALL($2)",
        repo_id,
        listed,
    )
    .execute(pool)
    .await?;
    Ok(())
}
