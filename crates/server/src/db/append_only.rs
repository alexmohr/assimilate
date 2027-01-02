// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Append-only repositories: which logins are append-only, each repository's
//! maintenance schedule and runs, the archives that vanished and the
//! deletions waiting for maintenance.

use std::collections::{HashMap, HashSet};

use shared::{
    append_only::{
        DEFAULT_DELETION_DELAY_DAYS, MaintenanceOutcome, MaintenanceRunKind, PendingDeletionState,
    },
    prune::Retention,
    time::Timestamp,
};
use sqlx::PgPool;

use crate::{
    error::ApiError,
    maintenance::listing::{BorgArchiveId, Disappeared},
};

/// The default maintenance schedule: Sunday 04:30.
pub const DEFAULT_MAINTENANCE_CRON: &str = "30 4 * * 0";

/// An append-only login and what its last check found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppendOnlyLoginRow {
    /// The repository host.
    pub repo_host_id: i64,
    /// The SSH user.
    pub ssh_user: String,
    /// When the keys were installed.
    pub installed_at: Timestamp,
    /// When both keys were last tried.
    pub checked_at: Option<Timestamp>,
    /// Whether the agents' key was accepted.
    pub backup_key_ok: Option<bool>,
    /// Whether the maintenance key was accepted.
    pub maintenance_key_ok: Option<bool>,
    /// Whether `authorized_keys` carried the restriction at the last check.
    pub restriction_in_place: Option<bool>,
    /// What the last check reported.
    pub check_error: Option<String>,
    /// Whether the host trusts the server's certificate authority instead of
    /// holding the agents' key.
    pub certificates: bool,
}

/// A repository that logs in a given way.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginRepoRow {
    /// Repository ID.
    pub id: i64,
    /// Repository name.
    pub name: String,
    /// Path on the host.
    pub repo_path: String,
}

/// A repository's maintenance schedule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MaintenanceRow {
    /// Repository ID.
    pub repo_id: i64,
    /// Cron expression, in the server's timezone.
    pub cron_expression: String,
    /// Whether to check the repository before writing.
    pub check_before_prune: bool,
    /// How many days a deletion waits before it is carried out.
    pub deletion_delay_days: i32,
    /// When maintenance runs next.
    pub next_run_at: Option<Timestamp>,
    /// When maintenance last ran.
    pub last_run_at: Option<Timestamp>,
    /// Set while maintenance waits for an admin.
    pub stopped_at: Option<Timestamp>,
}

/// A maintenance run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MaintenanceRunRow {
    /// Run ID.
    pub id: i64,
    /// What it set out to do.
    pub kind: MaintenanceRunKind,
    /// When it started.
    pub started_at: Timestamp,
    /// When it ended.
    pub finished_at: Option<Timestamp>,
    /// How it ended.
    pub outcome: MaintenanceOutcome,
    /// Archives removed.
    pub archives_removed: i64,
    /// Bytes freed.
    pub bytes_freed: i64,
    /// What happened.
    pub detail: Option<String>,
}

/// An archive deletion that has not been carried out yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingDeletionRow {
    /// Archive name.
    pub archive_name: String,
    /// When it was queued.
    pub requested_at: Timestamp,
    /// Who queued it.
    pub requested_by: Option<String>,
    /// Whether the archive is deleted even if borg cannot read its metadata.
    pub forced: bool,
    /// When it may be carried out.
    pub due_at: Timestamp,
    /// Why it was left waiting, if a run could not carry it out.
    pub waiting_reason: Option<String>,
}

impl PendingDeletionRow {
    /// Where the deletion stands at `now`.
    #[must_use]
    pub fn state(&self, now: Timestamp) -> PendingDeletionState {
        if self.waiting_reason.is_some() {
            PendingDeletionState::LeftWaiting
        } else if self.due_at > now {
            PendingDeletionState::Scheduled
        } else {
            PendingDeletionState::Deleting
        }
    }
}

/// Whether the repository's login (host and SSH user) is append-only.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn is_repo_append_only(pool: &PgPool, repo_id: i64) -> Result<bool, ApiError> {
    sqlx::query_scalar!(
        r#"SELECT EXISTS (
               SELECT 1 FROM repos r
               JOIN append_only_logins l
                 ON l.repo_host_id = r.repo_host_id AND l.ssh_user = r.ssh_user
               WHERE r.id = $1
           ) AS "append_only!""#,
        repo_id,
    )
    .fetch_one(pool)
    .await
    .map_err(ApiError::Database)
}

/// Every repository whose host restricts the agents' key itself, as (ID,
/// name), sorted by name: the append-only ones, less those on a login that
/// uses certificates.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn list_append_only_repos(pool: &PgPool) -> Result<Vec<(i64, String)>, ApiError> {
    let rows = sqlx::query!(
        "SELECT r.id, r.name FROM repos r
         JOIN append_only_logins l
           ON l.repo_host_id = r.repo_host_id AND l.ssh_user = r.ssh_user
         WHERE NOT l.certificates
         ORDER BY r.name, r.id"
    )
    .fetch_all(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(rows.into_iter().map(|r| (r.id, r.name)).collect())
}

/// The append-only login row for a login, if there is one.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn get_login(
    pool: &PgPool,
    repo_host_id: i64,
    ssh_user: &str,
) -> Result<Option<AppendOnlyLoginRow>, ApiError> {
    sqlx::query_as!(
        AppendOnlyLoginRow,
        "SELECT repo_host_id, ssh_user, installed_at, checked_at, backup_key_ok, \
         maintenance_key_ok, restriction_in_place, check_error, certificates
         FROM append_only_logins WHERE repo_host_id = $1 AND ssh_user = $2",
        repo_host_id,
        ssh_user,
    )
    .fetch_optional(pool)
    .await
    .map_err(ApiError::Database)
}

/// Marks a login append-only, or refreshes when it was installed.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn upsert_login(
    executor: impl sqlx::PgExecutor<'_>,
    repo_host_id: i64,
    ssh_user: &str,
) -> Result<(), ApiError> {
    sqlx::query!(
        "INSERT INTO append_only_logins (repo_host_id, ssh_user) VALUES ($1, $2)
         ON CONFLICT (repo_host_id, ssh_user) DO UPDATE SET installed_at = NOW()",
        repo_host_id,
        ssh_user,
    )
    .execute(executor)
    .await
    .map_err(ApiError::Database)?;
    Ok(())
}

/// Why an append-only login could not be recorded.
#[derive(Debug, thiserror::Error)]
pub enum RecordLoginError {
    /// The database holds what it did before.
    #[error("not saved: {0}")]
    NotSaved(ApiError),
    /// Saving was asked for, but not confirmed: the database may hold it.
    #[error("not confirmed: {0}")]
    Unconfirmed(sqlx::Error),
}

/// Marks a login append-only and gives each of its repositories a maintenance
/// schedule, or does neither.
///
/// # Errors
///
/// Returns a [`RecordLoginError`] saying whether the login may have been
/// recorded all the same.
pub async fn record_login(
    pool: &PgPool,
    repo_host_id: i64,
    ssh_user: &str,
    repos: &[LoginRepoRow],
    next_run_at: Option<Timestamp>,
) -> Result<(), RecordLoginError> {
    let tx = record_login_uncommitted(pool, repo_host_id, ssh_user, repos, next_run_at)
        .await
        .map_err(RecordLoginError::NotSaved)?;
    tx.commit().await.map_err(RecordLoginError::Unconfirmed)
}

async fn record_login_uncommitted(
    pool: &PgPool,
    repo_host_id: i64,
    ssh_user: &str,
    repos: &[LoginRepoRow],
    next_run_at: Option<Timestamp>,
) -> Result<sqlx::Transaction<'static, sqlx::Postgres>, ApiError> {
    let mut tx = pool.begin().await?;
    upsert_login(&mut *tx, repo_host_id, ssh_user).await?;
    for repo in repos {
        ensure_maintenance(&mut *tx, repo.id, next_run_at).await?;
    }
    Ok(tx)
}

/// Marks a login as not append-only.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn delete_login(
    pool: &PgPool,
    repo_host_id: i64,
    ssh_user: &str,
) -> Result<(), ApiError> {
    sqlx::query!(
        "DELETE FROM append_only_logins WHERE repo_host_id = $1 AND ssh_user = $2",
        repo_host_id,
        ssh_user,
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(())
}

/// What a connection check found.
#[derive(Debug, Clone, Copy)]
pub struct CheckRecord<'a> {
    /// Whether the agents' key was accepted.
    pub backup_key_ok: bool,
    /// Whether the maintenance key was accepted.
    pub maintenance_key_ok: bool,
    /// Whether `authorized_keys` carries the restriction.
    pub restriction_in_place: bool,
    /// What went wrong, if anything.
    pub error: Option<&'a str>,
}

/// Records what the last connection check found.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn record_check(
    pool: &PgPool,
    repo_host_id: i64,
    ssh_user: &str,
    check: CheckRecord<'_>,
) -> Result<Timestamp, ApiError> {
    sqlx::query_scalar!(
        r#"UPDATE append_only_logins
           SET checked_at = NOW(), backup_key_ok = $3, maintenance_key_ok = $4,
               restriction_in_place = $5, check_error = $6
           WHERE repo_host_id = $1 AND ssh_user = $2
           RETURNING checked_at AS "checked_at!""#,
        repo_host_id,
        ssh_user,
        check.backup_key_ok,
        check.maintenance_key_ok,
        check.restriction_in_place,
        check.error,
    )
    .fetch_one(pool)
    .await
    .map_err(ApiError::Database)
}

/// Every repository that logs in as `ssh_user` on the host, by name.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn list_login_repos(
    pool: &PgPool,
    repo_host_id: i64,
    ssh_user: &str,
) -> Result<Vec<LoginRepoRow>, ApiError> {
    sqlx::query_as!(
        LoginRepoRow,
        "SELECT id, name, repo_path FROM repos
         WHERE repo_host_id = $1 AND ssh_user = $2 ORDER BY name",
        repo_host_id,
        ssh_user,
    )
    .fetch_all(pool)
    .await
    .map_err(ApiError::Database)
}

/// Gives the repository a maintenance schedule if it has none. An existing
/// schedule is left as it is.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn ensure_maintenance(
    executor: impl sqlx::PgExecutor<'_>,
    repo_id: i64,
    next_run_at: Option<Timestamp>,
) -> Result<(), ApiError> {
    sqlx::query!(
        "INSERT INTO repo_maintenance (repo_id, cron_expression, next_run_at)
         VALUES ($1, $2, $3) ON CONFLICT (repo_id) DO NOTHING",
        repo_id,
        DEFAULT_MAINTENANCE_CRON,
        next_run_at,
    )
    .execute(executor)
    .await
    .map_err(ApiError::Database)?;
    Ok(())
}

/// Removes the repository's maintenance schedule, as when append-only is
/// turned off. Its run history stays.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn delete_maintenance(pool: &PgPool, repo_id: i64) -> Result<(), ApiError> {
    sqlx::query!("DELETE FROM repo_maintenance WHERE repo_id = $1", repo_id)
        .execute(pool)
        .await
        .map_err(ApiError::Database)?;
    Ok(())
}

/// Has the repository's maintenance wait for an admin, unless it already does.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn stop_maintenance(
    executor: impl sqlx::PgExecutor<'_>,
    repo_id: i64,
) -> Result<(), ApiError> {
    sqlx::query!(
        "UPDATE repo_maintenance
         SET stopped_at = COALESCE(stopped_at, NOW()), next_run_at = NULL WHERE repo_id = $1",
        repo_id,
    )
    .execute(executor)
    .await
    .map_err(ApiError::Database)?;
    Ok(())
}

/// Lets a stopped repository's maintenance run again from `next_run_at`.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn resume_maintenance(
    pool: &PgPool,
    repo_id: i64,
    next_run_at: Option<Timestamp>,
) -> Result<(), ApiError> {
    sqlx::query!(
        "UPDATE repo_maintenance SET stopped_at = NULL, next_run_at = $2 WHERE repo_id = $1",
        repo_id,
        next_run_at,
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(())
}

/// A repository's maintenance schedule.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn get_maintenance(
    pool: &PgPool,
    repo_id: i64,
) -> Result<Option<MaintenanceRow>, ApiError> {
    sqlx::query_as!(
        MaintenanceRow,
        "SELECT repo_id, cron_expression, check_before_prune, deletion_delay_days, next_run_at,
                last_run_at, stopped_at
         FROM repo_maintenance WHERE repo_id = $1",
        repo_id,
    )
    .fetch_optional(pool)
    .await
    .map_err(ApiError::Database)
}

/// Sets a repository's maintenance schedule.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn update_maintenance_settings(
    pool: &PgPool,
    repo_id: i64,
    cron_expression: &str,
    check_before_prune: bool,
    next_run_at: Option<Timestamp>,
) -> Result<(), ApiError> {
    sqlx::query!(
        "INSERT INTO repo_maintenance (repo_id, cron_expression, check_before_prune, next_run_at)
         VALUES ($1, $2, $3, $4)
         ON CONFLICT (repo_id) DO UPDATE
         SET cron_expression = $2, check_before_prune = $3, next_run_at = $4",
        repo_id,
        cron_expression,
        check_before_prune,
        next_run_at,
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(())
}

/// The login a repository's maintenance asks for a storage snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotLoginRow {
    /// Hostname of the storage.
    pub ssh_host: String,
    /// SSH port.
    pub ssh_port: i32,
    /// SSH user.
    pub ssh_user: String,
}

/// The login a repository's maintenance asks for a storage snapshot, or
/// `None` if it takes none.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn get_snapshot_login(
    pool: &PgPool,
    repo_id: i64,
) -> Result<Option<SnapshotLoginRow>, ApiError> {
    sqlx::query_as!(
        SnapshotLoginRow,
        "SELECT ssh_host, ssh_port, ssh_user FROM repo_snapshot_logins WHERE repo_id = $1",
        repo_id,
    )
    .fetch_optional(pool)
    .await
    .map_err(ApiError::Database)
}

/// Sets the login a repository's maintenance asks for a storage snapshot, or
/// removes it. The repository must have a maintenance schedule.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if a query fails.
pub async fn set_snapshot_login(
    pool: &PgPool,
    repo_id: i64,
    login: Option<&SnapshotLoginRow>,
) -> Result<(), ApiError> {
    let result = match login {
        Some(login) => {
            sqlx::query!(
                "INSERT INTO repo_snapshot_logins (repo_id, ssh_host, ssh_port, ssh_user)
                 VALUES ($1, $2, $3, $4)
                 ON CONFLICT (repo_id) DO UPDATE
                 SET ssh_host = $2, ssh_port = $3, ssh_user = $4",
                repo_id,
                login.ssh_host,
                login.ssh_port,
                login.ssh_user,
            )
            .execute(pool)
            .await
        }
        None => {
            sqlx::query!(
                "DELETE FROM repo_snapshot_logins WHERE repo_id = $1",
                repo_id
            )
            .execute(pool)
            .await
        }
    };
    result.map(drop).map_err(ApiError::Database)
}

/// Sets how many days a deletion requested from now on waits.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn set_deletion_delay(pool: &PgPool, repo_id: i64, days: i32) -> Result<(), ApiError> {
    sqlx::query!(
        "UPDATE repo_maintenance SET deletion_delay_days = $2 WHERE repo_id = $1",
        repo_id,
        days,
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(())
}

/// Repositories whose maintenance is due: append-only, not stopped, and past
/// their next run.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn list_due_maintenance(
    pool: &PgPool,
    now: Timestamp,
) -> Result<Vec<MaintenanceRow>, ApiError> {
    sqlx::query_as!(
        MaintenanceRow,
        "SELECT m.repo_id, m.cron_expression, m.check_before_prune, m.deletion_delay_days, \
         m.next_run_at,
                m.last_run_at, m.stopped_at
         FROM repo_maintenance m
         JOIN repos r ON r.id = m.repo_id
         JOIN append_only_logins l
           ON l.repo_host_id = r.repo_host_id AND l.ssh_user = r.ssh_user
         WHERE m.stopped_at IS NULL AND m.next_run_at IS NOT NULL AND m.next_run_at <= $1
         ORDER BY m.next_run_at",
        now,
    )
    .fetch_all(pool)
    .await
    .map_err(ApiError::Database)
}

/// Records that maintenance ran and when it runs next. A stopped run keeps
/// `stopped_at` and has no next run until an admin resumes it, and so does
/// any other run while something deleted is still unaccounted for.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn finish_maintenance(
    pool: &PgPool,
    repo_id: i64,
    ran_at: Timestamp,
    next_run_at: Option<Timestamp>,
    stopped: bool,
) -> Result<(), ApiError> {
    sqlx::query!(
        "WITH found AS (
             SELECT $4
                 OR EXISTS (SELECT 1 FROM repo_vanished_archives WHERE repo_id = $1)
                 OR EXISTS (SELECT 1 FROM repo_deleted_data WHERE repo_id = $1)
                 OR EXISTS (SELECT 1 FROM repo_unreported_archives WHERE repo_id = $1) AS stopped
         )
         UPDATE repo_maintenance
         SET last_run_at = $2,
             next_run_at = CASE WHEN found.stopped THEN NULL ELSE $3::timestamptz END,
             stopped_at = CASE WHEN found.stopped THEN COALESCE(stopped_at, $2::timestamptz) END
         FROM found
         WHERE repo_id = $1",
        repo_id,
        ran_at,
        next_run_at,
        stopped,
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(())
}

/// Starts a maintenance run's record.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn start_run(
    pool: &PgPool,
    repo_id: i64,
    kind: MaintenanceRunKind,
) -> Result<i64, ApiError> {
    sqlx::query_scalar!(
        "INSERT INTO repo_maintenance_runs (repo_id, kind, outcome) VALUES ($1, $2, 'failed')
         RETURNING id",
        repo_id,
        kind.as_ref(),
    )
    .fetch_one(pool)
    .await
    .map_err(ApiError::Database)
}

/// Ends a maintenance run's record.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn finish_run(
    pool: &PgPool,
    run_id: i64,
    outcome: MaintenanceOutcome,
    archives_removed: i64,
    bytes_freed: i64,
    detail: Option<&str>,
) -> Result<(), ApiError> {
    sqlx::query!(
        "UPDATE repo_maintenance_runs
         SET finished_at = NOW(), outcome = $2, archives_removed = $3, bytes_freed = $4,
             detail = $5
         WHERE id = $1",
        run_id,
        outcome.as_ref(),
        archives_removed,
        bytes_freed,
        detail,
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(())
}

/// The latest maintenance runs of a repository, newest first: `limit` of each
/// kind, so many deletions do not push the full runs out of the history.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails and
/// [`ApiError::Internal`] if a stored kind or outcome is not one the server
/// knows.
pub async fn list_recent_runs(
    pool: &PgPool,
    repo_id: i64,
    limit: i64,
) -> Result<Vec<MaintenanceRunRow>, ApiError> {
    let rows = sqlx::query!(
        "SELECT id, kind, started_at, finished_at, outcome, archives_removed, bytes_freed, detail
         FROM (SELECT *, ROW_NUMBER() OVER (PARTITION BY kind ORDER BY started_at DESC, id DESC)
                      AS nth
               FROM repo_maintenance_runs WHERE repo_id = $1) runs
         WHERE nth <= $2
         ORDER BY started_at DESC, id DESC",
        repo_id,
        limit,
    )
    .fetch_all(pool)
    .await
    .map_err(ApiError::Database)?;
    rows.into_iter()
        .map(|row| {
            let unknown = |what: &str| {
                ApiError::Internal(format!("maintenance run {} has the unknown {what}", row.id))
            };
            let outcome = row
                .outcome
                .parse()
                .map_err(|_| unknown(&format!("outcome {:?}", row.outcome)))?;
            let kind = row
                .kind
                .parse()
                .map_err(|_| unknown(&format!("kind {:?}", row.kind)))?;
            Ok(MaintenanceRunRow {
                id: row.id,
                kind,
                started_at: row.started_at,
                finished_at: row.finished_at,
                outcome,
                archives_removed: row.archives_removed,
                bytes_freed: row.bytes_freed,
                detail: row.detail,
            })
        })
        .collect()
}

/// Records archives that are gone from borg although nobody deleted them.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn mark_vanished(
    pool: impl sqlx::PgExecutor<'_>,
    repo_id: i64,
    names: &[String],
) -> Result<(), ApiError> {
    if names.is_empty() {
        return Ok(());
    }
    sqlx::query!(
        "INSERT INTO repo_vanished_archives (repo_id, archive_name)
         SELECT $1, UNNEST($2::text[]) ON CONFLICT DO NOTHING",
        repo_id,
        names,
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(())
}

/// Forgets archives that are listed by borg again, for instance after a
/// rollback.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn clear_vanished_present(
    pool: impl sqlx::PgExecutor<'_>,
    repo_id: i64,
    present: &[String],
) -> Result<u64, ApiError> {
    let result = sqlx::query!(
        "DELETE FROM repo_vanished_archives WHERE repo_id = $1 AND archive_name = ANY($2)",
        repo_id,
        present,
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(result.rows_affected())
}

/// Brings the vanished marks in line with what a listing of the repository
/// shows: `gone` are the archives Assimilate has records of that are not
/// listed, `present` everything that is. See [`reconcile_disappeared`].
///
/// # Errors
///
/// Returns [`ApiError::Database`] if a query fails.
pub async fn reconcile_vanished(
    pool: &PgPool,
    repo_id: i64,
    gone: &[String],
    present: &[String],
) -> Result<(), ApiError> {
    let disappeared = Disappeared::from_gone(gone.iter().cloned());
    reconcile_disappeared(pool, repo_id, &disappeared, present).await
}

/// Brings the vanished marks in line with what a listing of the repository
/// shows: `disappeared` are the archives Assimilate has records of that the
/// listing does not show as the same archive, `present` everything else it
/// lists. The one place both the sync and the maintenance run reconcile
/// through, so the order and meaning cannot drift.
///
/// An archive that is gone while its deletion is still queued is gone for a
/// reason Assimilate knows - it deleted it, and a restart may have come before
/// it forgot the record - so it is not marked. One listed under its name with
/// another id is marked all the same: a deletion does not put another archive
/// in its place.
///
/// Anything marked also stops the repository's maintenance right away, so an
/// admin sees it before maintenance would next have run.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if a query fails.
pub async fn reconcile_disappeared(
    pool: &PgPool,
    repo_id: i64,
    disappeared: &Disappeared,
    present: &[String],
) -> Result<(), ApiError> {
    let mut tx = pool.begin().await.map_err(ApiError::Database)?;
    // Read inside the transaction that writes, so the queue it goes by is as
    // close to the marks as it can be.
    // An archive whose deletion is not due yet was not deleted by Assimilate.
    let due: HashSet<String> = list_due_deletions(&mut *tx, repo_id)
        .await?
        .into_iter()
        .map(|pending| pending.archive_name)
        .collect();
    let unexplained = disappeared.clone().unexplained_by(&due).names();
    if !unexplained.is_empty() {
        mark_vanished(&mut *tx, repo_id, &unexplained).await?;
        stop_maintenance(&mut *tx, repo_id).await?;
    }
    clear_vanished_present(&mut *tx, repo_id, present).await?;
    tx.commit().await.map_err(ApiError::Database)?;
    Ok(())
}

/// Archives recorded as vanished, by name.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn list_vanished(pool: &PgPool, repo_id: i64) -> Result<Vec<String>, ApiError> {
    sqlx::query_scalar!(
        "SELECT archive_name FROM repo_vanished_archives WHERE repo_id = $1 ORDER BY archive_name",
        repo_id,
    )
    .fetch_all(pool)
    .await
    .map_err(ApiError::Database)
}

/// Forgets every vanished archive of the repository.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn clear_all_vanished(pool: &PgPool, repo_id: i64) -> Result<(), ApiError> {
    sqlx::query!(
        "DELETE FROM repo_vanished_archives WHERE repo_id = $1",
        repo_id,
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(())
}

/// The borg ids recorded for the repository's archives, by name. Archives
/// recorded before ids were have none and are left out.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn list_archive_borg_ids(
    pool: &PgPool,
    repo_id: i64,
) -> Result<HashMap<String, BorgArchiveId>, ApiError> {
    let rows = sqlx::query!(
        r#"SELECT name, borg_id AS "borg_id!" FROM archives
           WHERE repo_id = $1 AND borg_id IS NOT NULL"#,
        repo_id,
    )
    .fetch_all(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(rows
        .into_iter()
        .filter_map(|row| Some((row.name, BorgArchiveId::parse(&row.borg_id)?)))
        .collect())
}

/// Records the borg id of each of `names` (`ids` in the same order) that has
/// none yet. An id already recorded is never overwritten: one that differs is
/// the evidence that the archive was replaced, and only forgetting the
/// archive's records clears it.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn record_archive_borg_ids(
    pool: &PgPool,
    repo_id: i64,
    names: &[String],
    ids: &[BorgArchiveId],
) -> Result<(), ApiError> {
    if names.is_empty() {
        return Ok(());
    }
    let ids: Vec<String> = ids.iter().map(|id| id.as_str().to_owned()).collect();
    sqlx::query!(
        "INSERT INTO archives (repo_id, name, borg_id)
         SELECT $1, name, borg_id FROM UNNEST($2::text[], $3::text[]) AS t(name, borg_id)
         ON CONFLICT (repo_id, name) DO UPDATE SET borg_id = EXCLUDED.borg_id
         WHERE archives.borg_id IS NULL",
        repo_id,
        names,
        &ids,
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(())
}

/// Forgets every borg id recorded for the repository's archives, as when
/// append-only is turned off and archives may be replaced legitimately.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn clear_archive_borg_ids(pool: &PgPool, repo_id: i64) -> Result<(), ApiError> {
    sqlx::query!(
        "UPDATE archives SET borg_id = NULL WHERE repo_id = $1 AND borg_id IS NOT NULL",
        repo_id,
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(())
}

/// Queues the deletion of an archive and returns when it is due: after the
/// repository's waiting time. Asking again tries one that was left waiting
/// again, but never moves the time it is due. A forced deletion makes one
/// already queued forced.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn queue_deletion(
    pool: &PgPool,
    repo_id: i64,
    archive_name: &str,
    requested_by: &str,
    forced: bool,
) -> Result<Timestamp, ApiError> {
    sqlx::query_scalar!(
        r#"INSERT INTO repo_pending_deletions
               (repo_id, archive_name, requested_by, forced, due_at)
           VALUES ($1, $2, $3, $4, NOW() + make_interval(days => COALESCE(
               (SELECT deletion_delay_days FROM repo_maintenance WHERE repo_id = $1), $5)))
           ON CONFLICT (repo_id, archive_name) DO UPDATE
               SET forced = repo_pending_deletions.forced OR EXCLUDED.forced,
                   requested_by = CASE
                       WHEN EXCLUDED.forced AND NOT repo_pending_deletions.forced
                       THEN EXCLUDED.requested_by
                       ELSE repo_pending_deletions.requested_by END,
                   started_at = NULL,
                   waiting_reason = NULL
           RETURNING due_at AS "due_at: Timestamp""#,
        repo_id,
        archive_name,
        requested_by,
        forced,
        DEFAULT_DELETION_DELAY_DAYS,
    )
    .fetch_one(pool)
    .await
    .map_err(ApiError::Database)
}

/// Ends the waiting time of a queued deletion. Returns whether the archive was
/// queued.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn end_deletion_delay(
    pool: &PgPool,
    repo_id: i64,
    archive_name: &str,
) -> Result<bool, ApiError> {
    let result = sqlx::query!(
        "UPDATE repo_pending_deletions
         SET due_at = LEAST(due_at, NOW()), started_at = NULL, waiting_reason = NULL
         WHERE repo_id = $1 AND archive_name = $2",
        repo_id,
        archive_name,
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(result.rows_affected() > 0)
}

/// Repositories with a deletion that is due and that no run has taken on yet.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn list_repos_with_due_deletions(pool: &PgPool) -> Result<Vec<i64>, ApiError> {
    sqlx::query_scalar!(
        "SELECT DISTINCT repo_id FROM repo_pending_deletions
         WHERE due_at <= NOW() AND started_at IS NULL AND waiting_reason IS NULL
         ORDER BY repo_id"
    )
    .fetch_all(pool)
    .await
    .map_err(ApiError::Database)
}

/// Hands the repository's due deletions to a run, so that no second one is
/// started for them. Returns how many there were.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn claim_due_deletions(pool: &PgPool, repo_id: i64) -> Result<u64, ApiError> {
    let result = sqlx::query!(
        "UPDATE repo_pending_deletions SET started_at = NOW()
         WHERE repo_id = $1 AND due_at <= NOW() AND started_at IS NULL AND waiting_reason IS NULL",
        repo_id,
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(result.rows_affected())
}

/// Gives back the deletions handed to a run that the end of the server
/// interrupted. Returns how many there were.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn unclaim_deletions(pool: &PgPool) -> Result<u64, ApiError> {
    let result = sqlx::query!(
        "UPDATE repo_pending_deletions SET started_at = NULL
         WHERE started_at IS NOT NULL AND waiting_reason IS NULL"
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(result.rows_affected())
}

/// Takes an archive off the deletion queue while its waiting time is not over.
/// No run can have taken it on by then. Returns whether it did.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn cancel_scheduled_deletion(
    pool: &PgPool,
    repo_id: i64,
    archive_name: &str,
) -> Result<bool, ApiError> {
    let result = sqlx::query!(
        "DELETE FROM repo_pending_deletions
         WHERE repo_id = $1 AND archive_name = $2 AND due_at > NOW()",
        repo_id,
        archive_name,
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(result.rows_affected() > 0)
}

/// Takes an archive off the deletion queue. Returns whether it was queued.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn cancel_deletion(
    pool: &PgPool,
    repo_id: i64,
    archive_name: &str,
) -> Result<bool, ApiError> {
    let result = sqlx::query!(
        "DELETE FROM repo_pending_deletions WHERE repo_id = $1 AND archive_name = $2",
        repo_id,
        archive_name,
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(result.rows_affected() > 0)
}

/// Marks every due deletion of the repository as being carried out, and
/// returns when: one that is due later is not this run's to account for.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn start_deletions(pool: &PgPool, repo_id: i64) -> Result<Timestamp, ApiError> {
    sqlx::query_scalar!(
        r#"WITH trying AS (
               UPDATE repo_pending_deletions SET started_at = NOW(), waiting_reason = NULL
               WHERE repo_id = $1 AND due_at <= NOW()
           )
           SELECT NOW() AS "now!: Timestamp""#,
        repo_id,
    )
    .fetch_one(pool)
    .await
    .map_err(ApiError::Database)
}

/// Records why the deletion of one archive is left waiting.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn leave_deletion_waiting(
    pool: &PgPool,
    repo_id: i64,
    archive_name: &str,
    reason: &str,
) -> Result<(), ApiError> {
    sqlx::query!(
        "UPDATE repo_pending_deletions SET waiting_reason = $3
         WHERE repo_id = $1 AND archive_name = $2",
        repo_id,
        archive_name,
        reason,
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(())
}

/// Records why the repository's due deletions are left waiting: those that were
/// due at `due_by`, or now if none is given, and have no reason yet. Returns how
/// many there were.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn leave_deletions_waiting(
    pool: &PgPool,
    repo_id: i64,
    due_by: Option<Timestamp>,
    reason: &str,
) -> Result<u64, ApiError> {
    let result = sqlx::query!(
        "UPDATE repo_pending_deletions SET waiting_reason = $3
         WHERE repo_id = $1 AND waiting_reason IS NULL AND due_at <= COALESCE($2, NOW())",
        repo_id,
        due_by as Option<Timestamp>,
        reason,
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(result.rows_affected())
}

/// The deletions not carried out yet, oldest first.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn list_pending_deletions(
    pool: impl sqlx::PgExecutor<'_>,
    repo_id: i64,
) -> Result<Vec<PendingDeletionRow>, ApiError> {
    sqlx::query_as!(
        PendingDeletionRow,
        "SELECT archive_name, requested_at, requested_by, forced, due_at, waiting_reason
         FROM repo_pending_deletions
         WHERE repo_id = $1 ORDER BY requested_at, archive_name",
        repo_id,
    )
    .fetch_all(pool)
    .await
    .map_err(ApiError::Database)
}

/// The deletions whose waiting time is over, oldest first. Only these may be
/// carried out, and only these account for an archive that is gone.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn list_due_deletions(
    pool: impl sqlx::PgExecutor<'_>,
    repo_id: i64,
) -> Result<Vec<PendingDeletionRow>, ApiError> {
    sqlx::query_as!(
        PendingDeletionRow,
        "SELECT archive_name, requested_at, requested_by, forced, due_at, waiting_reason
         FROM repo_pending_deletions
         WHERE repo_id = $1 AND due_at <= NOW() ORDER BY requested_at, archive_name",
        repo_id,
    )
    .fetch_all(pool)
    .await
    .map_err(ApiError::Database)
}

/// Switches an append-only login to certificates or back to the restricted
/// key.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn set_certificates(
    pool: &PgPool,
    repo_host_id: i64,
    ssh_user: &str,
    certificates: bool,
) -> Result<(), ApiError> {
    sqlx::query!(
        "UPDATE append_only_logins SET certificates = $3 WHERE repo_host_id = $1 AND ssh_user = $2",
        repo_host_id,
        ssh_user,
        certificates,
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(())
}

/// A login that takes certificates, on a host whose key is pinned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CertificateLoginRow {
    /// The repository host.
    pub repo_host_id: i64,
    /// The host's pinned key, in OpenSSH format.
    pub ssh_host_key: Option<String>,
    /// The SSH user.
    pub ssh_user: String,
}

/// Every login that takes certificates.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn list_certificate_logins(pool: &PgPool) -> Result<Vec<CertificateLoginRow>, ApiError> {
    sqlx::query_as!(
        CertificateLoginRow,
        "SELECT l.repo_host_id, h.ssh_host_key, l.ssh_user FROM append_only_logins l
         JOIN repo_hosts h ON h.id = l.repo_host_id
         WHERE l.certificates ORDER BY l.repo_host_id, l.ssh_user"
    )
    .fetch_all(pool)
    .await
    .map_err(ApiError::Database)
}

/// Whether the repository's login takes certificates.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn repo_uses_certificates(pool: &PgPool, repo_id: i64) -> Result<bool, ApiError> {
    sqlx::query_scalar!(
        r#"SELECT EXISTS (
               SELECT 1 FROM repos r
               JOIN append_only_logins l
                 ON l.repo_host_id = r.repo_host_id AND l.ssh_user = r.ssh_user
               WHERE r.id = $1 AND l.certificates
           ) AS "certificates!""#,
        repo_id,
    )
    .fetch_one(pool)
    .await
    .map_err(ApiError::Database)
}

/// Every append-only login as (hostname, SSH user), for the SSH layer.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn list_logins_with_hosts(pool: &PgPool) -> Result<Vec<(String, String)>, ApiError> {
    let rows = sqlx::query!(
        "SELECT h.ssh_host, l.ssh_user FROM append_only_logins l
         JOIN repo_hosts h ON h.id = l.repo_host_id"
    )
    .fetch_all(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(rows.into_iter().map(|r| (r.ssh_host, r.ssh_user)).collect())
}

/// One agent's retention on a repository: the keep counts of a schedule that
/// writes there, for the archives that schedule wrote under the agent's
/// hostname.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RetentionRow {
    /// The schedule, whose id is in the names of the archives it writes.
    pub schedule_id: i64,
    /// The agent's hostname, which archive names start with.
    pub hostname: String,
    /// Hourly archives to keep.
    pub keep_hourly: i32,
    /// Daily archives to keep.
    pub keep_daily: i32,
    /// Weekly archives to keep.
    pub keep_weekly: i32,
    /// Monthly archives to keep.
    pub keep_monthly: i32,
    /// Yearly archives to keep.
    pub keep_yearly: i32,
}

impl RetentionRow {
    /// The keep counts, a negative one keeping nothing like zero.
    #[must_use]
    pub fn retention(&self) -> Retention {
        let count = |keep: i32| u32::try_from(keep).unwrap_or(0);
        Retention {
            hourly: count(self.keep_hourly),
            daily: count(self.keep_daily),
            weekly: count(self.keep_weekly),
            monthly: count(self.keep_monthly),
            yearly: count(self.keep_yearly),
        }
    }
}

/// The retention every enabled backup schedule writing to the repository asks
/// for, once per agent. This is what the agent would have pruned with after
/// each backup, were the repository not append-only.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn list_retention(pool: &PgPool, repo_id: i64) -> Result<Vec<RetentionRow>, ApiError> {
    sqlx::query_as!(
        RetentionRow,
        "SELECT DISTINCT s.id AS schedule_id, a.hostname, s.keep_hourly, s.keep_daily, \
         s.keep_weekly, s.keep_monthly,
                s.keep_yearly
         FROM schedule_repos sr
         JOIN schedules s ON s.id = sr.schedule_id
         JOIN schedule_targets st ON st.schedule_id = s.id
         JOIN agents a ON a.id = st.agent_id
         WHERE sr.repo_id = $1 AND s.enabled AND s.schedule_type = 'backup'
         ORDER BY a.hostname, s.id",
        repo_id,
    )
    .fetch_all(pool)
    .await
    .map_err(ApiError::Database)
}

/// Sets when maintenance runs next, without touching anything else.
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
        "UPDATE repo_maintenance SET next_run_at = $2 WHERE repo_id = $1",
        repo_id,
        next_run_at,
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(())
}
