// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The `repo_jobs` table: jobs handed to an agent that need a repository and
//! that it has not reported the end of - see [`crate::repo_jobs`].

use shared::time::Timestamp;
use sqlx::PgPool;

use crate::{error::ApiError, power::PowerHostKey, repo_jobs::RepoJobKind};

/// A job about to be handed to an agent.
#[derive(Debug, Clone, Copy)]
pub struct NewRepoJob<'a> {
    /// The agent it goes to.
    pub agent_id: i64,
    /// The repository it needs.
    pub repo_id: i64,
    /// What it does there.
    pub kind: RepoJobKind,
    /// The run id of a backup, the request id of anything else that has one.
    pub request_id: Option<&'a str>,
    /// The agent process it goes to, if that names itself.
    pub agent_instance: Option<&'a str>,
}

/// Records `job` as outstanding and returns its id.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn insert(pool: &PgPool, job: NewRepoJob<'_>) -> Result<i64, ApiError> {
    sqlx::query_scalar!(
        "INSERT INTO repo_jobs (agent_id, repo_id, kind, request_id, agent_instance, sent_at) \
         VALUES ($1, $2, $3, $4, $5, $6) RETURNING id",
        job.agent_id,
        job.repo_id,
        job.kind.to_string(),
        job.request_id,
        job.agent_instance,
        Timestamp::now(),
    )
    .fetch_one(pool)
    .await
    .map_err(ApiError::Database)
}

/// Forgets the job `id`.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn delete(pool: &PgPool, id: i64) -> Result<(), ApiError> {
    sqlx::query!("DELETE FROM repo_jobs WHERE id = $1", id)
        .execute(pool)
        .await
        .map_err(ApiError::Database)?;
    Ok(())
}

/// Forgets the oldest of `agent_id`'s jobs that has `request_id`.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn end_request(pool: &PgPool, agent_id: i64, request_id: &str) -> Result<(), ApiError> {
    sqlx::query!(
        "DELETE FROM repo_jobs WHERE id = (SELECT id FROM repo_jobs WHERE agent_id = $1 AND \
         request_id = $2 ORDER BY id LIMIT 1)",
        agent_id,
        request_id,
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(())
}

/// Forgets the backup `run_id` of `repo_id`, or the oldest one `agent_id` has
/// there when it names no run. One run can write several repositories, so the
/// run alone does not tell which.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn end_backup(
    pool: &PgPool,
    agent_id: i64,
    repo_id: i64,
    run_id: Option<&str>,
) -> Result<(), ApiError> {
    sqlx::query!(
        "DELETE FROM repo_jobs WHERE id = (SELECT id FROM repo_jobs WHERE agent_id = $1 AND \
         repo_id = $2 AND kind = 'backup' AND ($3::TEXT IS NULL OR request_id = $3) ORDER BY id \
         LIMIT 1)",
        agent_id,
        repo_id,
        run_id,
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(())
}

/// Forgets the oldest `kind` job `agent_id` has on `repo_id`: an agent runs
/// them in the order it got them.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn end_oldest(
    pool: &PgPool,
    agent_id: i64,
    repo_id: i64,
    kind: RepoJobKind,
) -> Result<(), ApiError> {
    sqlx::query!(
        "DELETE FROM repo_jobs WHERE id = (SELECT id FROM repo_jobs WHERE agent_id = $1 AND \
         repo_id = $2 AND kind = $3 ORDER BY id LIMIT 1)",
        agent_id,
        repo_id,
        kind.to_string(),
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(())
}

/// Forgets the latest backup `agent_id` has on `repo_id`.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn end_latest_backup(pool: &PgPool, agent_id: i64, repo_id: i64) -> Result<(), ApiError> {
    sqlx::query!(
        "DELETE FROM repo_jobs WHERE id = (SELECT id FROM repo_jobs WHERE agent_id = $1 AND \
         repo_id = $2 AND kind = 'backup' ORDER BY id DESC LIMIT 1)",
        agent_id,
        repo_id,
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(())
}

/// Forgets every `kind` job `agent_id` has on `repo_id`.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn end_all(
    pool: &PgPool,
    agent_id: i64,
    repo_id: i64,
    kind: RepoJobKind,
) -> Result<(), ApiError> {
    sqlx::query!(
        "DELETE FROM repo_jobs WHERE agent_id = $1 AND repo_id = $2 AND kind = $3",
        agent_id,
        repo_id,
        kind.to_string(),
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(())
}

/// Notes that `agent_id` began the backup `run_id` of `repo_id`, or its
/// oldest one there when it names no run. Only the first time counts, so an
/// agent cannot keep a job open by starting it over and over.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn mark_backup_started(
    pool: &PgPool,
    agent_id: i64,
    repo_id: i64,
    run_id: Option<&str>,
) -> Result<(), ApiError> {
    sqlx::query!(
        "UPDATE repo_jobs SET started_at = $4 WHERE id = (SELECT id FROM repo_jobs WHERE agent_id \
         = $1 AND repo_id = $2 AND kind = 'backup' AND ($3::TEXT IS NULL OR request_id = $3) \
         ORDER BY id LIMIT 1) AND started_at IS NULL",
        agent_id,
        repo_id,
        run_id,
        Timestamp::now(),
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(())
}

/// An outstanding job, with the login its repository takes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenRepoJob {
    /// The repository it needs.
    pub repo_id: i64,
    /// What it does.
    pub kind: RepoJobKind,
    /// The agent process it was handed to; `None` when not known.
    pub agent_instance: Option<String>,
    /// When the agent began it or, until then, when it was handed over.
    pub since: Timestamp,
    /// The host key pinned for the repository's host, in OpenSSH format.
    pub ssh_host_key: Option<String>,
    /// The user the repository is reached as.
    pub ssh_user: String,
}

/// `agent_id`'s outstanding jobs, those past their longest time included.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn list(pool: &PgPool, agent_id: i64) -> Result<Vec<OpenRepoJob>, ApiError> {
    sqlx::query_as!(
        OpenRepoJob,
        "SELECT j.repo_id, j.kind AS \"kind: RepoJobKind\", j.agent_instance, \
         COALESCE(j.started_at, j.sent_at) AS \"since!: Timestamp\", h.ssh_host_key, r.ssh_user \
         FROM repo_jobs j JOIN repos r ON r.id = j.repo_id JOIN repo_hosts h ON h.id = \
         r.repo_host_id WHERE j.agent_id = $1 ORDER BY j.id",
        agent_id,
    )
    .fetch_all(pool)
    .await
    .map_err(ApiError::Database)
}

/// What the outstanding jobs that need the machine `host` do, and since when.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn list_on_machine(
    pool: &PgPool,
    host: PowerHostKey,
) -> Result<Vec<(RepoJobKind, Timestamp)>, ApiError> {
    let (agent_id, repo_host_id) = match host {
        PowerHostKey::Agent(id) => (Some(id), None),
        PowerHostKey::RepoHost(id) => (None, Some(id)),
    };
    let rows = sqlx::query!(
        "SELECT j.kind AS \"kind: RepoJobKind\", COALESCE(j.started_at, j.sent_at) AS \"since!: \
         Timestamp\" FROM repo_jobs j JOIN repos r ON r.id = j.repo_id WHERE j.agent_id = $1 OR \
         r.repo_host_id = $2",
        agent_id,
        repo_host_id,
    )
    .fetch_all(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(rows.into_iter().map(|row| (row.kind, row.since)).collect())
}

/// How an agent came back, for the jobs handed to it before.
#[derive(Debug, Clone, Copy)]
pub struct Reconnect<'a> {
    /// When it did: a job handed over since is not touched.
    pub at: Timestamp,
    /// Whether it is known to be another process than the last one.
    pub new_process: bool,
    /// The process it is now, if it names itself.
    pub instance: Option<&'a str>,
    /// The backups it still holds, if it says.
    pub running: Option<&'a [String]>,
}

/// Forgets the jobs `agent_id` lost: those handed to a process that is gone,
/// and the backups it says it does not hold.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn delete_lost(
    pool: &PgPool,
    agent_id: i64,
    reconnect: Reconnect<'_>,
) -> Result<(), ApiError> {
    sqlx::query!(
        "DELETE FROM repo_jobs WHERE agent_id = $1 AND sent_at < $2 AND ($3 OR (agent_instance IS \
         NOT NULL AND agent_instance IS DISTINCT FROM $4) OR (kind = 'backup' AND request_id IS \
         NOT NULL AND NOT (request_id = ANY($5::TEXT[]))))",
        agent_id,
        reconnect.at,
        reconnect.new_process,
        reconnect.instance,
        reconnect.running,
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(())
}

/// Forgets every job handed over, and begun if it was, before `cutoff`.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn delete_before(pool: &PgPool, cutoff: Timestamp) -> Result<(), ApiError> {
    sqlx::query!(
        "DELETE FROM repo_jobs WHERE COALESCE(started_at, sent_at) < $1",
        cutoff
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(())
}
