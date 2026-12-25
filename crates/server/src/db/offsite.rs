// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Offsite copies: where each repository is copied to, when, and how the last
//! copy went.

use shared::{offsite::OffsiteCopyOutcome, time::Timestamp};
use sqlx::PgPool;

use crate::error::ApiError;

/// A repository's offsite copy.
#[derive(Clone)]
pub struct OffsiteCopyRow {
    /// Whether scheduled copies run.
    pub enabled: bool,
    /// The S3 endpoint.
    pub endpoint: String,
    /// The region requests are signed for.
    pub region: String,
    /// The bucket.
    pub bucket: String,
    /// The folder in the bucket.
    pub prefix: String,
    /// The access key's ID.
    pub access_key_id: String,
    /// The secret access key, encrypted.
    pub secret_access_key_encrypted: Vec<u8>,
    /// Cron expression, in the server's timezone.
    pub cron_expression: String,
    /// Whether the server's own maintenance is followed by a copy.
    pub after_maintenance: bool,
    /// Hours after which the copy counts as behind.
    pub max_lag_hours: Option<i32>,
    /// When the next copy runs.
    pub next_run_at: Option<Timestamp>,
    /// When the last copy ended.
    pub last_run_at: Option<Timestamp>,
    /// How the last copy ended.
    pub last_outcome: Option<OffsiteCopyOutcome>,
    /// Why the last copy did not succeed.
    pub last_error: Option<String>,
    /// When the copy in the bucket was taken.
    pub last_synced_at: Option<Timestamp>,
    /// Files in the copy.
    pub synced_files: Option<i64>,
    /// Size of the copy.
    pub synced_bytes: Option<i64>,
    /// Bytes the last successful copy uploaded.
    pub uploaded_bytes: Option<i64>,
    /// When the copy was set up.
    pub created_at: Timestamp,
}

/// What an admin sets for a repository's offsite copy.
pub struct OffsiteCopySettings<'a> {
    /// Whether scheduled copies run.
    pub enabled: bool,
    /// The S3 endpoint.
    pub endpoint: &'a str,
    /// The region requests are signed for.
    pub region: &'a str,
    /// The bucket.
    pub bucket: &'a str,
    /// The folder in the bucket.
    pub prefix: &'a str,
    /// The access key's ID.
    pub access_key_id: &'a str,
    /// The secret access key, encrypted.
    pub secret_access_key_encrypted: &'a [u8],
    /// Cron expression, in the server's timezone.
    pub cron_expression: &'a str,
    /// Whether the server's own maintenance is followed by a copy.
    pub after_maintenance: bool,
    /// Hours after which the copy counts as behind.
    pub max_lag_hours: Option<i32>,
    /// When the next copy runs.
    pub next_run_at: Option<Timestamp>,
}

/// The repository's offsite copy, if one is set up.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn get(pool: &PgPool, repo_id: i64) -> Result<Option<OffsiteCopyRow>, ApiError> {
    sqlx::query_as!(
        OffsiteCopyRow,
        r#"SELECT enabled, endpoint, region, bucket, prefix, access_key_id,
             secret_access_key_encrypted, cron_expression, after_maintenance, max_lag_hours,
             next_run_at, last_run_at, last_outcome AS "last_outcome: OffsiteCopyOutcome",
             last_error, last_synced_at, synced_files, synced_bytes, uploaded_bytes, created_at
           FROM offsite_copies WHERE repo_id = $1"#,
        repo_id,
    )
    .fetch_optional(pool)
    .await
    .map_err(ApiError::Database)
}

/// Sets up a repository's offsite copy or changes its settings. Copying to
/// another folder starts over, so what was known about the last one goes.
///
/// # Errors
///
/// Returns [`ApiError::Conflict`] if another repository is copied to the same
/// folder, and [`ApiError::Database`] if the query fails.
pub async fn save(
    pool: &PgPool,
    repo_id: i64,
    settings: &OffsiteCopySettings<'_>,
) -> Result<(), ApiError> {
    let moved = sqlx::query!(
        "DELETE FROM offsite_copies
         WHERE repo_id = $1 AND (endpoint, bucket, prefix) IS DISTINCT FROM ($2, $3, $4)",
        repo_id,
        settings.endpoint,
        settings.bucket,
        settings.prefix,
    );
    let saved = sqlx::query!(
        "INSERT INTO offsite_copies (repo_id, enabled, endpoint, region, bucket, prefix, \
         access_key_id, secret_access_key_encrypted, cron_expression, after_maintenance, \
         max_lag_hours, next_run_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)
         ON CONFLICT (repo_id) DO UPDATE SET enabled = EXCLUDED.enabled, region = EXCLUDED.region, \
         access_key_id = EXCLUDED.access_key_id, secret_access_key_encrypted = \
         EXCLUDED.secret_access_key_encrypted, cron_expression = EXCLUDED.cron_expression, \
         after_maintenance = EXCLUDED.after_maintenance, max_lag_hours = EXCLUDED.max_lag_hours, \
         next_run_at = EXCLUDED.next_run_at, behind_notified_at = NULL",
        repo_id,
        settings.enabled,
        settings.endpoint,
        settings.region,
        settings.bucket,
        settings.prefix,
        settings.access_key_id,
        settings.secret_access_key_encrypted,
        settings.cron_expression,
        settings.after_maintenance,
        settings.max_lag_hours,
        settings.next_run_at,
    );
    let mut tx = pool.begin().await?;
    moved.execute(&mut *tx).await?;
    saved.execute(&mut *tx).await.map_err(|e| {
        if e.as_database_error()
            .is_some_and(sqlx::error::DatabaseError::is_unique_violation)
        {
            ApiError::Conflict(
                "another repository is already copied to this folder of the bucket".to_owned(),
            )
        } else {
            ApiError::Database(e)
        }
    })?;
    tx.commit().await?;
    Ok(())
}

/// Forgets a repository's offsite copy. Returns whether there was one.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn delete(pool: &PgPool, repo_id: i64) -> Result<bool, ApiError> {
    let deleted = sqlx::query!("DELETE FROM offsite_copies WHERE repo_id = $1", repo_id)
        .execute(pool)
        .await?;
    Ok(deleted.rows_affected() > 0)
}

/// A repository whose scheduled copy has come due.
pub struct DueCopy {
    /// Repository ID.
    pub repo_id: i64,
    /// Cron expression, in the server's timezone.
    pub cron_expression: String,
}

/// The enabled copies whose next run is at or before `now`.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn list_due(pool: &PgPool, now: Timestamp) -> Result<Vec<DueCopy>, ApiError> {
    sqlx::query_as!(
        DueCopy,
        "SELECT repo_id, cron_expression FROM offsite_copies
         WHERE enabled AND next_run_at <= $1 ORDER BY next_run_at",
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
        "UPDATE offsite_copies SET next_run_at = $2 WHERE repo_id = $1",
        repo_id,
        next_run_at,
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// What a completed copy left in the bucket.
#[derive(Debug, Clone, Copy)]
pub struct SyncedCopy {
    /// When the repository was read.
    pub taken_at: Timestamp,
    /// Files in the copy.
    pub files: i64,
    /// Size of the copy.
    pub bytes: i64,
    /// Bytes this run uploaded.
    pub uploaded_bytes: i64,
}

/// Records a completed copy.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn record_success(pool: &PgPool, repo_id: i64, copy: SyncedCopy) -> Result<(), ApiError> {
    sqlx::query!(
        "UPDATE offsite_copies SET last_run_at = NOW(), last_outcome = $2, last_error = NULL, \
         last_synced_at = $3, synced_files = $4, synced_bytes = $5, uploaded_bytes = $6, \
         behind_notified_at = NULL WHERE repo_id = $1",
        repo_id,
        OffsiteCopyOutcome::Ok.to_string(),
        copy.taken_at,
        copy.files,
        copy.bytes,
        copy.uploaded_bytes,
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// Records a copy that did not succeed. What is known about the last complete
/// one stays.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn record_failure(
    pool: &PgPool,
    repo_id: i64,
    outcome: OffsiteCopyOutcome,
    error: &str,
) -> Result<(), ApiError> {
    sqlx::query!(
        "UPDATE offsite_copies SET last_run_at = NOW(), last_outcome = $2, last_error = $3 WHERE \
         repo_id = $1",
        repo_id,
        outcome.to_string(),
        error,
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// A copy that has just fallen behind.
pub struct BehindCopy {
    /// Repository ID.
    pub repo_id: i64,
    /// When the copy in the bucket was taken, if there is one.
    pub last_synced_at: Option<Timestamp>,
    /// Hours after which it counts as behind.
    pub max_lag_hours: i32,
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
        r#"UPDATE offsite_copies SET behind_notified_at = $1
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
