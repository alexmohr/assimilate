// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Archives of append-only repositories that no backup run accounts for.

use shared::time::Timestamp;
use sqlx::PgPool;

use crate::error::ApiError;

/// A schedule and an agent it runs on, which name the archives they write to
/// a repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriterRow {
    /// The agent's hostname.
    pub hostname: String,
    /// The schedule.
    pub schedule_id: i64,
}

/// An archive as borg lists it, and whose run would have to account for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Claim {
    /// The archive's name.
    pub archive_name: String,
    /// The host its name says wrote it.
    pub hostname: String,
    /// The schedule its name says it belongs to, `None` for a name without
    /// one.
    pub schedule_id: Option<i64>,
    /// The time borg prunes it by. No run accounts for an archive without
    /// one.
    pub archived_at: Option<Timestamp>,
    /// Whether it was set aside as incomplete, which gives an archive that
    /// may be older than the last look a new name. Set-aside archives are
    /// pruned on their own, so made-up ones do not push out complete backups.
    pub set_aside: bool,
}

/// A run that may have written a claimed archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteRow {
    /// The archive's name.
    pub archive_name: String,
    /// The report of a run that did not name its archive, which may have
    /// written any one of several. `None` if the run named this one.
    pub unnamed_report: Option<i64>,
}

/// Every backup schedule writing to the repository, enabled or not, once per
/// agent.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn list_writers(pool: &PgPool, repo_id: i64) -> Result<Vec<WriterRow>, ApiError> {
    sqlx::query_as!(
        WriterRow,
        "SELECT DISTINCT a.hostname, s.id AS schedule_id
         FROM schedule_repos sr
         JOIN schedules s ON s.id = sr.schedule_id
         JOIN schedule_targets st ON st.schedule_id = s.id
         JOIN agents a ON a.id = st.agent_id
         WHERE sr.repo_id = $1 AND s.schedule_type = 'backup'
         ORDER BY a.hostname, s.id",
        repo_id,
    )
    .fetch_all(pool)
    .await
    .map_err(ApiError::Database)
}

/// When maintenance last found every archive accounted for, or `None` if it
/// never looked.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn accepted_at(pool: &PgPool, repo_id: i64) -> Result<Option<Timestamp>, ApiError> {
    sqlx::query_scalar!(
        r#"SELECT archives_accepted_at AS "at?: Timestamp"
           FROM repo_maintenance WHERE repo_id = $1"#,
        repo_id,
    )
    .fetch_optional(pool)
    .await
    .map(Option::flatten)
    .map_err(ApiError::Database)
}

/// The archives of `names` maintenance has taken into account before, or an
/// admin accepted.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn list_accepted(
    pool: &PgPool,
    repo_id: i64,
    names: &[String],
) -> Result<Vec<String>, ApiError> {
    sqlx::query_scalar!(
        "SELECT name FROM archives WHERE repo_id = $1 AND name = ANY($2) AND accepted",
        repo_id,
        names,
    )
    .fetch_all(pool)
    .await
    .map_err(ApiError::Database)
}

/// The archives of `claims` that a run reported by the named agent, of the
/// named schedule, may have written, once for each such run. The time borg
/// has for the archive must lie within that run, neither in the future nor
/// before maintenance last looked: it was not there then. Clocks may be off by
/// an hour.
///
/// A run that ended without naming an archive, as one whose agent was
/// stopped, may have written any one dated while it ran. The reports a sync
/// makes up for the archives it finds account for nothing: they have no
/// schedule, run or command.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn list_writes(
    pool: &PgPool,
    repo_id: i64,
    claims: &[Claim],
) -> Result<Vec<WriteRow>, ApiError> {
    let names: Vec<&str> = claims.iter().map(|c| c.archive_name.as_str()).collect();
    let hostnames: Vec<&str> = claims.iter().map(|c| c.hostname.as_str()).collect();
    let schedules: Vec<Option<i64>> = claims.iter().map(|c| c.schedule_id).collect();
    let times: Vec<Option<Timestamp>> = claims.iter().map(|c| c.archived_at).collect();
    let set_aside: Vec<bool> = claims.iter().map(|c| c.set_aside).collect();
    sqlx::query_as!(
        WriteRow,
        r#"SELECT DISTINCT c.name AS "archive_name!",
               CASE WHEN b.archive_name IS NULL THEN b.id END AS unnamed_report
           FROM UNNEST($2::text[], $3::text[], $4::bigint[], $5::timestamptz[], $6::bool[])
               AS c(name, hostname, schedule_id, archived_at, set_aside)
           JOIN repo_maintenance m ON m.repo_id = $1
           JOIN backup_reports b ON b.repo_id = $1
               AND (b.archive_name = c.name OR b.archive_name IS NULL)
               AND b.status NOT IN ('pending', 'skipped')
           JOIN agents a ON a.id = b.agent_id AND a.hostname = c.hostname
           WHERE CASE WHEN c.schedule_id IS NULL
                     THEN b.run_id IS NOT NULL OR b.borg_command IS NOT NULL
                     ELSE b.schedule_id = c.schedule_id END
             AND c.archived_at <= NOW() + INTERVAL '1 hour'
             AND (c.set_aside OR m.archives_accepted_at IS NULL
                  OR c.archived_at >= m.archives_accepted_at - INTERVAL '1 hour')
             AND c.archived_at >= b.started_at - INTERVAL '1 hour'
             AND c.archived_at <= INTERVAL '1 hour'
                 + CASE WHEN b.status = 'started' THEN NOW() ELSE b.finished_at END"#,
        repo_id,
        &names as &[&str],
        &hostnames as &[&str],
        &schedules as &[Option<i64>],
        &times as &[Option<Timestamp>],
        &set_aside,
    )
    .fetch_all(pool)
    .await
    .map_err(ApiError::Database)
}

/// Takes `names` into account from now on, as maintenance looked at the
/// repository at `looked_at`: an archive that is new after that cannot be
/// older.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if a query fails.
pub async fn accept(
    pool: &PgPool,
    repo_id: i64,
    names: &[String],
    looked_at: Timestamp,
) -> Result<(), ApiError> {
    let mut tx = pool.begin().await?;
    sqlx::query!(
        "INSERT INTO archives (repo_id, name, accepted)
         SELECT $1, name, true FROM UNNEST($2::text[]) AS t(name)
         ON CONFLICT (repo_id, name) DO UPDATE SET accepted = true WHERE NOT archives.accepted",
        repo_id,
        names,
    )
    .execute(&mut *tx)
    .await?;
    sqlx::query!(
        "UPDATE repo_maintenance SET archives_accepted_at = $2 WHERE repo_id = $1",
        repo_id,
        looked_at,
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// An archive no run accounts for, and the time borg has for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnreportedRow {
    /// The archive's name.
    pub archive_name: String,
    /// The time borg prunes it by, if it gave one.
    pub archived_at: Option<Timestamp>,
}

/// Notes that `archives` are the ones no run accounts for, in place of those
/// noted before.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if a query fails.
pub async fn record(
    pool: &PgPool,
    repo_id: i64,
    archives: &[UnreportedRow],
) -> Result<(), ApiError> {
    let names: Vec<String> = archives.iter().map(|a| a.archive_name.clone()).collect();
    let times: Vec<Option<Timestamp>> = archives.iter().map(|a| a.archived_at).collect();
    retain(pool, repo_id, &names).await?;
    sqlx::query!(
        "INSERT INTO repo_unreported_archives (repo_id, archive_name, archived_at)
         SELECT $1, name, archived_at
         FROM UNNEST($2::text[], $3::timestamptz[]) AS t(name, archived_at)
         ON CONFLICT (repo_id, archive_name) DO UPDATE SET archived_at = EXCLUDED.archived_at",
        repo_id,
        &names,
        &times as &[Option<Timestamp>],
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// Forgets every noted archive that is not among `names`.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn retain(pool: &PgPool, repo_id: i64, names: &[String]) -> Result<(), ApiError> {
    sqlx::query!(
        "DELETE FROM repo_unreported_archives WHERE repo_id = $1 AND archive_name <> ALL($2)",
        repo_id,
        names,
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// The archives no run accounts for, by name.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn list(pool: &PgPool, repo_id: i64) -> Result<Vec<UnreportedRow>, ApiError> {
    sqlx::query_as!(
        UnreportedRow,
        r#"SELECT archive_name, archived_at AS "archived_at: Timestamp"
           FROM repo_unreported_archives WHERE repo_id = $1 ORDER BY archive_name"#,
        repo_id,
    )
    .fetch_all(pool)
    .await
    .map_err(ApiError::Database)
}

/// The repositories with archives no run accounts for.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn list_repos(pool: &PgPool) -> Result<Vec<i64>, ApiError> {
    sqlx::query_scalar!("SELECT DISTINCT repo_id FROM repo_unreported_archives")
        .fetch_all(pool)
        .await
        .map_err(ApiError::Database)
}

/// Takes the noted archives `names` into account from now on, as when an
/// admin accepted them or a late report accounts for them. When maintenance
/// last looked stays as it is: a backup made between that look and now has not
/// been seen, and would count as older than the last look.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn accept_noted(pool: &PgPool, repo_id: i64, names: &[String]) -> Result<(), ApiError> {
    sqlx::query!(
        "WITH noted AS (
             DELETE FROM repo_unreported_archives
             WHERE repo_id = $1 AND archive_name = ANY($2) RETURNING archive_name
         )
         INSERT INTO archives (repo_id, name, accepted)
         SELECT $1, archive_name, true FROM noted
         ON CONFLICT (repo_id, name) DO UPDATE SET accepted = true",
        repo_id,
        names,
    )
    .execute(pool)
    .await?;
    Ok(())
}
