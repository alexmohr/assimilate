// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Deletes on append-only repositories: which findings still have to be
//! reported, how far the repository was looked through for deleted data, and
//! the times deletes were undone.

use shared::{append_only::UndoState, borg::rollback::RepoRollback, time::Timestamp};
use sqlx::PgPool;

use crate::error::ApiError;

/// Data that was deleted from archives still listed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeletedDataRow {
    /// The first transaction that deleted any.
    pub first_transaction: i64,
    /// How many objects were deleted.
    pub objects: i64,
    /// When it was noticed.
    pub found_at: Timestamp,
}

/// Up to where a repository was looked through for deleted data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScannedRow {
    /// The last transaction looked at.
    pub transaction: i64,
    /// The borg ids of the archives listed then.
    pub archives: Vec<String>,
}

/// A backup that wrote to a repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecentBackupRow {
    /// The agent's hostname.
    pub hostname: String,
    /// When the backup ended.
    pub finished_at: Timestamp,
}

/// What is not reported yet about a repository: every finding is reported
/// once.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UnreportedDeletes {
    /// The archives that vanished, by name.
    pub archives: Vec<String>,
    /// How many objects of archives still listed were deleted.
    pub objects: Option<i64>,
    /// The archives no backup run accounts for, by name.
    pub unreported: Vec<String>,
    /// When the first of it was noticed.
    pub noticed_at: Option<Timestamp>,
}

/// A repository whose maintenance waits although nothing is missing any more.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResumableRow {
    /// Repository ID.
    pub repo_id: i64,
    /// When its maintenance runs, in the server's timezone.
    pub cron_expression: String,
}

/// An undo about to start.
#[derive(Debug, Clone, Copy)]
pub struct NewUndoRun<'a> {
    /// Repository ID.
    pub repo_id: i64,
    /// Who asked for it.
    pub requested_by: &'a str,
    /// The transaction the repository goes back to.
    pub target_transaction: i64,
    /// Its latest transaction.
    pub last_transaction: i64,
    /// The archives that come back.
    pub restored_archives: &'a [String],
    /// The archives that are lost.
    pub lost_archives: &'a [String],
    /// borg's id of the repository.
    pub borg_repository_id: &'a str,
    /// The time of the manifest the repository goes back to.
    pub manifest_timestamp: &'a str,
}

/// An undo of a repository's deletes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndoRunRow {
    /// Undo ID.
    pub id: i64,
    /// When it started.
    pub started_at: Timestamp,
    /// When it ended.
    pub finished_at: Option<Timestamp>,
    /// Who asked for it.
    pub requested_by: String,
    /// Where it stands.
    pub state: UndoState,
    /// The transaction the repository went back to.
    pub target_transaction: i64,
    /// Its latest transaction before that.
    pub last_transaction: i64,
    /// The archives that came back.
    pub restored_archives: Vec<String>,
    /// The archives that were lost.
    pub lost_archives: Vec<String>,
    /// What went wrong.
    pub detail: Option<String>,
    /// Until when the newer files stay on the host, set aside.
    pub files_kept_until: Option<Timestamp>,
}

/// Takes what was noticed about a repository and not reported yet, or `None`
/// if there is nothing. What is taken counts as reported.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if a query fails.
pub async fn take_unreported(
    pool: &PgPool,
    repo_id: i64,
) -> Result<Option<UnreportedDeletes>, ApiError> {
    let mut tx = pool.begin().await?;
    let vanished = sqlx::query!(
        "UPDATE repo_vanished_archives SET notified_at = NOW()
         WHERE repo_id = $1 AND notified_at IS NULL
         RETURNING archive_name, vanished_at",
        repo_id,
    )
    .fetch_all(&mut *tx)
    .await?;
    let deleted = sqlx::query!(
        "UPDATE repo_deleted_data SET notified_at = NOW()
         WHERE repo_id = $1 AND notified_at IS NULL
         RETURNING objects, found_at",
        repo_id,
    )
    .fetch_optional(&mut *tx)
    .await?;
    let unreported = sqlx::query!(
        "UPDATE repo_unreported_archives SET notified_at = NOW()
         WHERE repo_id = $1 AND notified_at IS NULL
         RETURNING archive_name, found_at",
        repo_id,
    )
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;

    let noticed_at = vanished
        .iter()
        .map(|row| row.vanished_at)
        .chain(deleted.iter().map(|row| row.found_at))
        .chain(unreported.iter().map(|row| row.found_at))
        .min();
    let mut archives: Vec<String> = vanished.into_iter().map(|row| row.archive_name).collect();
    archives.sort();
    let mut unreported: Vec<String> = unreported.into_iter().map(|row| row.archive_name).collect();
    unreported.sort();
    Ok(noticed_at.is_some().then(|| UnreportedDeletes {
        archives,
        objects: deleted.map(|row| row.objects),
        unreported,
        noticed_at,
    }))
}

/// The repositories something was noticed about that is not reported yet.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn list_unreported(pool: &PgPool) -> Result<Vec<i64>, ApiError> {
    sqlx::query_scalar!(
        r#"SELECT repo_id AS "repo_id!" FROM repo_vanished_archives WHERE notified_at IS NULL
           UNION
           SELECT repo_id FROM repo_deleted_data WHERE notified_at IS NULL
           UNION
           SELECT repo_id FROM repo_unreported_archives WHERE notified_at IS NULL"#
    )
    .fetch_all(pool)
    .await
    .map_err(ApiError::Database)
}

/// The latest backups that wrote to a repository, newest first.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn list_recent_backups(
    pool: &PgPool,
    repo_id: i64,
    limit: i64,
) -> Result<Vec<RecentBackupRow>, ApiError> {
    sqlx::query_as!(
        RecentBackupRow,
        "SELECT a.hostname, b.finished_at FROM backup_reports b
         JOIN agents a ON a.id = b.agent_id
         WHERE b.repo_id = $1 AND b.archive_name IS NOT NULL
         ORDER BY b.finished_at DESC, b.id DESC LIMIT $2",
        repo_id,
        limit,
    )
    .fetch_all(pool)
    .await
    .map_err(ApiError::Database)
}

/// The repositories whose maintenance is stopped although nothing is missing
/// any more, as after a rollback on the host.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn list_resumable(pool: &PgPool) -> Result<Vec<ResumableRow>, ApiError> {
    sqlx::query_as!(
        ResumableRow,
        "SELECT m.repo_id, m.cron_expression FROM repo_maintenance m
         WHERE m.stopped_at IS NOT NULL
           AND NOT EXISTS (SELECT 1 FROM repo_vanished_archives v WHERE v.repo_id = m.repo_id)
           AND NOT EXISTS (SELECT 1 FROM repo_deleted_data d WHERE d.repo_id = m.repo_id)
           AND NOT EXISTS (SELECT 1 FROM repo_unreported_archives u WHERE u.repo_id = m.repo_id)"
    )
    .fetch_all(pool)
    .await
    .map_err(ApiError::Database)
}

/// Up to where the repository was looked through for deleted data, or `None`
/// if it never was.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn get_scanned(pool: &PgPool, repo_id: i64) -> Result<Option<ScannedRow>, ApiError> {
    sqlx::query_as!(
        ScannedRow,
        r#"SELECT scanned_transaction AS "transaction!", scanned_archives AS archives
           FROM repo_maintenance WHERE repo_id = $1 AND scanned_transaction IS NOT NULL"#,
        repo_id,
    )
    .fetch_optional(pool)
    .await
    .map_err(ApiError::Database)
}

/// Records up to where the repository was looked through for deleted data.
/// `None` has the next look take the repository as it is.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn set_scanned(
    pool: &PgPool,
    repo_id: i64,
    scanned: Option<&ScannedRow>,
) -> Result<(), ApiError> {
    let archives = scanned.map_or(&[][..], |row| &row.archives);
    sqlx::query!(
        "UPDATE repo_maintenance SET scanned_transaction = $2, scanned_archives = $3
         WHERE repo_id = $1",
        repo_id,
        scanned.map(|row| row.transaction),
        archives,
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// Records that data was deleted from archives still listed. What was
/// recorded before stays as it is.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn record_deleted_data(
    pool: &PgPool,
    repo_id: i64,
    first_transaction: i64,
    objects: i64,
) -> Result<(), ApiError> {
    sqlx::query!(
        "INSERT INTO repo_deleted_data (repo_id, first_transaction, objects) VALUES ($1, $2, $3)
         ON CONFLICT (repo_id) DO NOTHING",
        repo_id,
        first_transaction,
        objects,
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// The data deleted from the repository's archives, if any was noticed.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn get_deleted_data(
    pool: &PgPool,
    repo_id: i64,
) -> Result<Option<DeletedDataRow>, ApiError> {
    sqlx::query_as!(
        DeletedDataRow,
        "SELECT first_transaction, objects, found_at FROM repo_deleted_data WHERE repo_id = $1",
        repo_id,
    )
    .fetch_optional(pool)
    .await
    .map_err(ApiError::Database)
}

/// Forgets the deleted data noticed in a repository.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn clear_deleted_data(pool: &PgPool, repo_id: i64) -> Result<(), ApiError> {
    sqlx::query!("DELETE FROM repo_deleted_data WHERE repo_id = $1", repo_id)
        .execute(pool)
        .await?;
    Ok(())
}

/// Starts the record of an undo. The files it is about to set aside are kept
/// until `files_kept_until`.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn start_undo_run(
    pool: &PgPool,
    run: &NewUndoRun<'_>,
    files_kept_until: Timestamp,
) -> Result<i64, ApiError> {
    sqlx::query_scalar!(
        "INSERT INTO repo_undo_runs (repo_id, requested_by, target_transaction, last_transaction,
             restored_archives, lost_archives, borg_repository_id, manifest_timestamp,
             files_kept_until)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9) RETURNING id",
        run.repo_id,
        run.requested_by,
        run.target_transaction,
        run.last_transaction,
        run.restored_archives,
        run.lost_archives,
        run.borg_repository_id,
        run.manifest_timestamp,
        files_kept_until,
    )
    .fetch_one(pool)
    .await
    .map_err(ApiError::Database)
}

/// Ends an undo as `state`. Without `files_kept` nothing is set aside on the
/// host any more.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn finish_undo_run(
    pool: &PgPool,
    undo_id: i64,
    state: UndoState,
    detail: Option<&str>,
    files_kept: bool,
) -> Result<(), ApiError> {
    sqlx::query!(
        "UPDATE repo_undo_runs
         SET finished_at = NOW(), state = $2, detail = $3,
             files_kept_until = CASE WHEN $4 THEN files_kept_until END
         WHERE id = $1",
        undo_id,
        state.as_ref(),
        detail,
        files_kept,
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// Marks an undo as running again, while the repository is put back.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn restart_undo_run(pool: &PgPool, undo_id: i64) -> Result<(), ApiError> {
    sqlx::query!(
        "UPDATE repo_undo_runs SET state = 'running', finished_at = NULL, detail = NULL
         WHERE id = $1",
        undo_id,
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// The smallest of `names` by what its backup reported, or `None` if no
/// backup reported any of them.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn smallest_archive(
    pool: &PgPool,
    repo_id: i64,
    names: &[String],
) -> Result<Option<String>, ApiError> {
    sqlx::query_scalar!(
        r#"SELECT archive_name AS "archive_name!" FROM backup_reports
           WHERE repo_id = $1 AND archive_name = ANY($2) AND original_size > 0
           ORDER BY original_size, archive_name LIMIT 1"#,
        repo_id,
        names,
    )
    .fetch_optional(pool)
    .await
    .map_err(ApiError::Database)
}

/// Sets until when an undo's files stay on the host; `None` once they are
/// gone.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn set_files_kept_until(
    pool: &PgPool,
    undo_id: i64,
    files_kept_until: Option<Timestamp>,
) -> Result<(), ApiError> {
    sqlx::query!(
        "UPDATE repo_undo_runs SET files_kept_until = $2 WHERE id = $1",
        undo_id,
        files_kept_until,
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// Ends the undos a restart of the server cut short as failed, with `detail`.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn fail_interrupted_undo_runs(pool: &PgPool, detail: &str) -> Result<u64, ApiError> {
    let result = sqlx::query!(
        "UPDATE repo_undo_runs SET finished_at = NOW(), state = 'failed', detail = $1
         WHERE state = 'running'",
        detail,
    )
    .execute(pool)
    .await?;
    Ok(result.rows_affected())
}

/// The latest undo of a repository's deletes.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails or the stored state is
/// not one the server knows.
pub async fn latest_undo_run(pool: &PgPool, repo_id: i64) -> Result<Option<UndoRunRow>, ApiError> {
    let row = sqlx::query!(
        "SELECT id, started_at, finished_at, requested_by, state, target_transaction,
                last_transaction, restored_archives, lost_archives, detail, files_kept_until
         FROM repo_undo_runs WHERE repo_id = $1 ORDER BY id DESC LIMIT 1",
        repo_id,
    )
    .fetch_optional(pool)
    .await?;
    row.map(|row| {
        let state = row.state.parse().map_err(|_| {
            ApiError::Internal(format!(
                "undo {} has the unknown state {:?}",
                row.id, row.state
            ))
        })?;
        Ok(UndoRunRow {
            id: row.id,
            started_at: row.started_at,
            finished_at: row.finished_at,
            requested_by: row.requested_by,
            state,
            target_transaction: row.target_transaction,
            last_transaction: row.last_transaction,
            restored_archives: row.restored_archives,
            lost_archives: row.lost_archives,
            detail: row.detail,
            files_kept_until: row.files_kept_until,
        })
    })
    .transpose()
}

/// The undos whose files may be removed from the host by now, as (undo ID,
/// repository ID). Those of an undo that failed stay until an admin decides.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn list_files_to_remove(
    pool: &PgPool,
    now: Timestamp,
) -> Result<Vec<(i64, i64)>, ApiError> {
    let rows = sqlx::query!(
        "SELECT id, repo_id FROM repo_undo_runs
         WHERE state = 'done' AND files_kept_until <= $1 ORDER BY id",
        now,
    )
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(|row| (row.id, row.repo_id)).collect())
}

/// The rollback borg on every client has to accept: the repository's latest
/// undo that worked.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn latest_rollback(
    pool: &PgPool,
    repo_id: i64,
) -> Result<Option<RepoRollback>, ApiError> {
    sqlx::query_as!(
        RepoRollback,
        "SELECT id, borg_repository_id AS repository_id, manifest_timestamp FROM repo_undo_runs
         WHERE repo_id = $1 AND state = 'done' ORDER BY id DESC LIMIT 1",
        repo_id,
    )
    .fetch_optional(pool)
    .await
    .map_err(ApiError::Database)
}
