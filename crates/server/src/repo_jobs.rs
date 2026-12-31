// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Which jobs that need a repository each agent has outstanding, and so
//! which SSH logins the relay may sign for it.
//!
//! An agent never starts borg on its own: every login it makes belongs to a
//! message the server sent it. Such a message is recorded before it goes out
//! and forgotten when the agent reports its end, so a machine without a job
//! cannot borrow the repository key.

use shared::{
    mounts::MAX_MOUNT_LIFETIME,
    protocol::{AgentToServer, ServerToAgent},
    time::{SignedDuration, Timestamp, minutes},
    types::RepoId,
};
use sqlx::PgPool;
use tokio::sync::mpsc::error::SendError;

use crate::{
    AppState,
    db::repo_jobs::{self, NewRepoJob, OpenRepoJob, Reconnect},
    error::ApiError,
    power::PowerHostKey,
    settings::StartedRunLimit,
    ws::registry::{AgentRegistry, Presence},
};

/// What a job does with its repository, as stored in `repo_jobs.kind`.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, strum_macros::Display, strum_macros::EnumString, sqlx::Type,
)]
#[strum(serialize_all = "snake_case")]
#[sqlx(type_name = "text", rename_all = "snake_case")]
pub enum RepoJobKind {
    /// A backup, with the canary check, prune and compact that belong to it.
    Backup,
    /// What a cancelled backup leaves to do: once borg has stopped, the
    /// agent deletes a checkpoint that may hold a truncated database dump.
    CancelledBackup,
    /// `borg check`.
    Check,
    /// A trial extract of the newest archive.
    Verify,
    /// Restoring files or a database.
    Restore,
    /// Extracting a sample of an archive to prove that it restores.
    RestoreTest,
    /// Listing what a backup would take in.
    DryRun,
    /// Deleting archives, with one login for each.
    DeleteArchives,
    /// An archive mounted on the agent's host.
    Mount,
}

/// How long a cancelled backup may still log in. borg gets 30 seconds to
/// stop before it is killed, and the one login of the cleanup follows.
const CANCEL_GRACE: SignedDuration = minutes(5);

/// Added to the longest time of a job, so whatever ends it at its limit (the
/// sweep of stuck runs, the agent's own unmount) comes first.
const MARGIN: SignedDuration = minutes(15);

/// How long a mount may take to come up on top of its lifetime.
const MOUNT_START: SignedDuration = minutes(10);

impl RepoJobKind {
    /// The longest a job of this kind stays outstanding when its agent never
    /// reports its end. `run_limit` is the longest a run may take.
    fn longest(self, run_limit: SignedDuration) -> SignedDuration {
        match self {
            Self::CancelledBackup => CANCEL_GRACE,
            Self::Mount => mount_limit(),
            Self::Backup
            | Self::Check
            | Self::Verify
            | Self::Restore
            | Self::RestoreTest
            | Self::DryRun
            | Self::DeleteArchives => run_limit.saturating_add(MARGIN),
        }
    }
}

/// Whether a job of this kind can be going on when no run holds its machines.
/// A run's own jobs are left out: the run holds them, and lets go when done.
const fn is_outside_runs(kind: RepoJobKind) -> bool {
    match kind {
        RepoJobKind::Restore
        | RepoJobKind::RestoreTest
        | RepoJobKind::DryRun
        | RepoJobKind::DeleteArchives
        | RepoJobKind::Mount => true,
        RepoJobKind::Backup
        | RepoJobKind::CancelledBackup
        | RepoJobKind::Check
        | RepoJobKind::Verify => false,
    }
}

/// Whether an agent has a job outstanding, other than a run, that needs the
/// machine `host` names: its own, or its repository's.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if a database query fails.
pub async fn need_host(pool: &PgPool, host: PowerHostKey) -> Result<bool, ApiError> {
    let run_limit = run_limit(pool).await?;
    let now = Timestamp::now();
    Ok(repo_jobs::list_on_machine(pool, host)
        .await?
        .into_iter()
        .any(|(kind, since)| is_outside_runs(kind) && now.since(since) < kind.longest(run_limit)))
}

fn mount_limit() -> SignedDuration {
    SignedDuration::try_from(MAX_MOUNT_LIFETIME)
        .unwrap_or(SignedDuration::MAX)
        .saturating_add(MOUNT_START)
        .saturating_add(MARGIN)
}

async fn run_limit(pool: &PgPool) -> Result<SignedDuration, ApiError> {
    let hours = i64::try_from(StartedRunLimit::load(pool).await?.get()).unwrap_or(i64::MAX);
    Ok(SignedDuration::from_hours(hours))
}

/// A job a message hands to an agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Handed<'a> {
    kind: RepoJobKind,
    repo_id: RepoId,
    request_id: Option<&'a str>,
}

/// The job `msg` hands to an agent, if the agent needs a repository for it.
/// A new message that makes the agent run borg must be listed here, or its
/// logins are refused.
fn handed(msg: &ServerToAgent) -> Option<Handed<'_>> {
    let job = |kind, repo_id: &RepoId, request_id| {
        Some(Handed {
            kind,
            repo_id: *repo_id,
            request_id,
        })
    };
    match msg {
        ServerToAgent::RunBackupNow {
            repo_id, run_id, ..
        } => job(RepoJobKind::Backup, repo_id, run_id.as_deref()),
        ServerToAgent::CancelBackup { repo_id } => job(RepoJobKind::CancelledBackup, repo_id, None),
        ServerToAgent::RunCheckNow { repo_id, .. } => job(RepoJobKind::Check, repo_id, None),
        ServerToAgent::RunVerifyNow { repo_id, .. } => job(RepoJobKind::Verify, repo_id, None),
        ServerToAgent::RestoreFiles {
            request_id,
            repo_id,
            ..
        }
        | ServerToAgent::RestoreDatabase {
            request_id,
            repo_id,
            ..
        } => job(RepoJobKind::Restore, repo_id, Some(request_id)),
        ServerToAgent::RestoreTest(request) => job(
            RepoJobKind::RestoreTest,
            &request.repo_id,
            Some(&request.request_id),
        ),
        ServerToAgent::DryRun {
            request_id,
            repo_id,
            ..
        } => job(RepoJobKind::DryRun, repo_id, Some(request_id)),
        ServerToAgent::DeleteArchives {
            request_id,
            repo_id,
            ..
        } => job(RepoJobKind::DeleteArchives, repo_id, Some(request_id)),
        ServerToAgent::MountArchive(request) => job(
            RepoJobKind::Mount,
            &request.repo_id,
            Some(&request.request_id),
        ),
        // The first six name a repository, but the server sends none of them.
        ServerToAgent::InitRepo { .. }
        | ServerToAgent::SearchArchive { .. }
        | ServerToAgent::ExportArchive { .. }
        | ServerToAgent::KeyExport { .. }
        | ServerToAgent::KeyImport { .. }
        | ServerToAgent::ChangePassphrase { .. }
        | ServerToAgent::ConfigUpdate(_)
        | ServerToAgent::UnmountArchive { .. }
        | ServerToAgent::RestartAgent
        | ServerToAgent::ScanVms { .. }
        | ServerToAgent::ScanDatabases { .. }
        | ServerToAgent::BuildVm { .. }
        | ServerToAgent::StageVm { .. }
        | ServerToAgent::ReadLiveFile { .. }
        | ServerToAgent::Ping
        | ServerToAgent::CheckBorg
        | ServerToAgent::ShuttingDown
        | ServerToAgent::UpdateAgent { .. }
        | ServerToAgent::Enrolled { .. }
        | ServerToAgent::EnrollRefused { .. } => None,
    }
}

/// Logs a job record that could not be written. The job itself goes on: a
/// record that is missing refuses a login, one too many expires.
fn log_failure(agent_id: i64, result: Result<(), ApiError>) {
    if let Err(e) = result {
        tracing::error!(agent_id, error = %e, "failed to record which jobs an agent has");
    }
}

/// Records the job `msg` is about to hand to `agent_id`'s process
/// `instance`. Returns the record's id, for [`forget`] when it is not sent
/// after all; `None` when `msg` needs no repository.
pub async fn record(
    pool: &PgPool,
    agent_id: i64,
    instance: Option<&str>,
    msg: &ServerToAgent,
) -> Option<i64> {
    let job = handed(msg)?;
    let inserted = repo_jobs::insert(
        pool,
        NewRepoJob {
            agent_id,
            repo_id: job.repo_id.0,
            kind: job.kind,
            request_id: job.request_id,
            agent_instance: instance,
        },
    )
    .await;
    match inserted {
        Ok(id) => Some(id),
        Err(e) => {
            log_failure(agent_id, Err(e));
            None
        }
    }
}

/// Forgets a job [`record`] recorded that was not sent.
pub async fn forget(pool: &PgPool, agent_id: i64, id: Option<i64>) {
    if let Some(id) = id {
        log_failure(agent_id, repo_jobs::delete(pool, id).await);
    }
}

/// A message to an agent whose job is on record, not sent yet.
#[derive(Debug)]
pub struct Prepared {
    agent_id: i64,
    msg: ServerToAgent,
    /// `None` when the agent is not connected.
    to: Option<Recipient>,
}

/// The agent process a message is meant for.
#[derive(Debug)]
struct Recipient {
    /// What the process calls itself, if it does.
    instance: Option<String>,
    /// The record of the job, if the message hands one over.
    job: Option<i64>,
}

/// Records the job `msg` hands to `agent_id`, if the agent is connected.
/// Send it with [`Prepared::send`].
pub async fn prepare(
    pool: &PgPool,
    registry: &AgentRegistry,
    agent_id: i64,
    msg: ServerToAgent,
) -> Prepared {
    let to = match registry.instance_id(agent_id).await {
        Some(instance) => {
            let job = record(pool, agent_id, instance.as_deref(), &msg).await;
            Some(Recipient { instance, job })
        }
        None => None,
    };
    Prepared { agent_id, msg, to }
}

impl Prepared {
    /// Sends the message, to the process its job is recorded for. When the
    /// agent has come back as another one meanwhile, the job is recorded
    /// again for that one.
    ///
    /// # Errors
    ///
    /// Returns the message back if the agent is not connected; its job is
    /// forgotten.
    pub async fn send(
        self,
        pool: &PgPool,
        registry: &AgentRegistry,
    ) -> Result<(), Box<SendError<ServerToAgent>>> {
        let agent_id = self.agent_id;
        let tried = self.to.as_ref().and_then(|to| to.instance.clone());
        let Err(unsent) = self.send_once(pool, registry).await else {
            return Ok(());
        };
        let replaced = registry
            .instance_id(agent_id)
            .await
            .is_some_and(|now| now != tried);
        if !replaced {
            return Err(unsent);
        }
        prepare(pool, registry, agent_id, unsent.0)
            .await
            .send_once(pool, registry)
            .await
    }

    async fn send_once(
        self,
        pool: &PgPool,
        registry: &AgentRegistry,
    ) -> Result<(), Box<SendError<ServerToAgent>>> {
        let Some(to) = self.to else {
            return Err(Box::new(SendError(self.msg)));
        };
        let sent = registry
            .send_to_instance(self.agent_id, to.instance.as_deref(), self.msg)
            .await;
        if sent.is_err() {
            forget(pool, self.agent_id, to.job).await;
        }
        sent
    }

    /// Forgets the job instead of sending it.
    pub async fn discard(self, pool: &PgPool) {
        forget(pool, self.agent_id, self.to.and_then(|to| to.job)).await;
    }
}

/// Sends `msg` to `agent_id` with the job it hands over on record.
///
/// # Errors
///
/// Returns the message back if the agent is not connected.
pub async fn send(
    pool: &PgPool,
    registry: &AgentRegistry,
    agent_id: i64,
    msg: ServerToAgent,
) -> Result<(), Box<SendError<ServerToAgent>>> {
    prepare(pool, registry, agent_id, msg)
        .await
        .send(pool, registry)
        .await
}

/// Tells `agent_id` to cancel its backups of `repo_id`. They are over for the
/// server from here on, whether the agent is there to be told or not: only
/// one that is gets to clean up after them.
///
/// # Errors
///
/// Returns the message back if the agent is not connected.
pub async fn send_cancel(
    pool: &PgPool,
    registry: &AgentRegistry,
    agent_id: i64,
    repo_id: i64,
) -> Result<(), Box<SendError<ServerToAgent>>> {
    let ended = repo_jobs::end_all(pool, agent_id, repo_id, RepoJobKind::Backup).await;
    log_failure(agent_id, ended);
    let msg = ServerToAgent::CancelBackup {
        repo_id: RepoId(repo_id),
    };
    send(pool, registry, agent_id, msg).await
}

/// Updates the jobs on record by what `agent_id` says in `msg`.
pub async fn observe(pool: &PgPool, agent_id: i64, msg: &AgentToServer) {
    let updated = match msg {
        AgentToServer::BackupStarted {
            repo_id, run_id, ..
        } => repo_jobs::mark_backup_started(pool, agent_id, repo_id.0, run_id.as_deref()).await,
        AgentToServer::BackupCompleted { report, .. } => {
            repo_jobs::end_backup(pool, agent_id, report.repo_id.0, report.run_id.as_deref()).await
        }
        // Refused as it arrived, so never one the agent already queued.
        AgentToServer::BackupRejected { repo_id, .. } => {
            repo_jobs::end_latest_backup(pool, agent_id, repo_id.0).await
        }
        AgentToServer::BackupNotRunning { repo_id } => {
            repo_jobs::end_all(pool, agent_id, repo_id.0, RepoJobKind::CancelledBackup).await
        }
        AgentToServer::CheckCompleted { repo_id, .. } => {
            repo_jobs::end_oldest(pool, agent_id, repo_id.0, RepoJobKind::Check).await
        }
        AgentToServer::VerifyCompleted { repo_id, .. } => {
            repo_jobs::end_oldest(pool, agent_id, repo_id.0, RepoJobKind::Verify).await
        }
        AgentToServer::RestoreCompleted { request_id, .. }
        | AgentToServer::RestoreTestCompleted { request_id, .. }
        | AgentToServer::DryRunResult { request_id, .. }
        | AgentToServer::DeleteArchivesResult { request_id, .. }
        | AgentToServer::OperationFailed { request_id, .. }
        | AgentToServer::UnsupportedMessage { request_id, .. }
        | AgentToServer::ArchiveUnmounted { request_id, .. } => {
            repo_jobs::end_request(pool, agent_id, request_id).await
        }
        // The agent answers a cancel while borg is still stopping, so the
        // cleanup it does then needs its login after this.
        AgentToServer::BackupCancelled { .. }
        | AgentToServer::Enroll { .. }
        | AgentToServer::Hello { .. }
        | AgentToServer::HostPolicy { .. }
        | AgentToServer::UpdateStaged { .. }
        | AgentToServer::BorgStatus { .. }
        | AgentToServer::Borg2Status { .. }
        | AgentToServer::CanaryVerified { .. }
        | AgentToServer::InitRepoCompleted { .. }
        | AgentToServer::StatusUpdate { .. }
        | AgentToServer::RestartFailed { .. }
        | AgentToServer::SearchResult { .. }
        | AgentToServer::ExportReady { .. }
        | AgentToServer::KeyExportResult { .. }
        | AgentToServer::KeyImportResult { .. }
        | AgentToServer::PassphraseChanged { .. }
        | AgentToServer::OperationProgress { .. }
        | AgentToServer::MigrateEncryptionCompleted { .. }
        | AgentToServer::BackupLog { .. }
        | AgentToServer::DatabaseDump { .. }
        | AgentToServer::VmScanResult { .. }
        | AgentToServer::DatabaseScanResult { .. }
        | AgentToServer::RunEvent { .. }
        | AgentToServer::VmSnapshotReport { .. }
        | AgentToServer::VmBuildResult { .. }
        | AgentToServer::VmStageResult { .. }
        | AgentToServer::ArchiveMounted { .. }
        | AgentToServer::ActiveMounts { .. }
        | AgentToServer::LiveFileRead { .. }
        | AgentToServer::Pong => Ok(()),
    };
    log_failure(agent_id, updated);
}

/// Forgets the job behind `request_id`, which the server gave up on.
pub async fn end_request(pool: &PgPool, agent_id: i64, request_id: &str) {
    log_failure(
        agent_id,
        repo_jobs::end_request(pool, agent_id, request_id).await,
    );
}

/// Forgets the jobs `agent_id` lost before it came back as `reconnect` says.
pub async fn settle_reconnect(pool: &PgPool, agent_id: i64, reconnect: Reconnect<'_>) {
    log_failure(
        agent_id,
        repo_jobs::delete_lost(pool, agent_id, reconnect).await,
    );
}

/// Drops records past the longest time any job has. The relay already
/// ignores one past its own.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if a database query fails.
pub async fn drop_expired(pool: &PgPool) -> Result<(), ApiError> {
    let longest = run_limit(pool)
        .await?
        .saturating_add(MARGIN)
        .max(mount_limit());
    repo_jobs::delete_before(pool, Timestamp::now().saturating_sub(longest)).await
}

/// Why no outstanding job covers a login.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum NoJob {
    /// The agent has nothing to do on any repository.
    #[error("the agent has no job that needs a repository")]
    Idle,
    /// It has, on another repository host or as another user.
    #[error("the agent's jobs use another repository host or SSH user")]
    OtherRepository,
    /// Its main connection is gone, so whatever it ran is given up on.
    #[error("the agent has not been connected to the server for minutes")]
    Away,
}

/// The jobs `agent_id` has outstanding now, each with its repository and the
/// login that takes. Left out are those past their longest time and those
/// handed to another process than the one connected.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if a database query fails.
pub async fn running(
    state: &AppState,
    agent_id: i64,
) -> Result<Result<Vec<OpenRepoJob>, NoJob>, ApiError> {
    let process = match state.registry.presence(agent_id).await {
        Presence::Connected(process) | Presence::Away(process) => process,
        Presence::Gone => return Ok(Err(NoJob::Away)),
    };
    let run_limit = run_limit(&state.pool).await?;
    let now = Timestamp::now();
    let jobs: Vec<OpenRepoJob> = repo_jobs::list(&state.pool, agent_id)
        .await?
        .into_iter()
        .filter(|job| now.since(job.since) < job.kind.longest(run_limit))
        .filter(|job| {
            job.agent_instance
                .as_ref()
                .zip(process.as_ref())
                .is_none_or(|(handed_to, now)| handed_to == now)
        })
        .collect();
    Ok(if jobs.is_empty() {
        Err(NoJob::Idle)
    } else {
        Ok(jobs)
    })
}

/// Checks that a job `agent_id` has outstanding needs a repository `needs`
/// accepts, given the host key pinned for its host, in OpenSSH format, and
/// its SSH user.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if a database query fails.
pub async fn covers_login(
    state: &AppState,
    agent_id: i64,
    needs: impl Fn(&str, &str) -> bool,
) -> Result<Result<(), NoJob>, ApiError> {
    let jobs = match running(state, agent_id).await? {
        Ok(jobs) => jobs,
        Err(none) => return Ok(Err(none)),
    };
    let covered = jobs.iter().any(|job| {
        job.ssh_host_key
            .as_deref()
            .is_some_and(|host_key| needs(host_key, &job.ssh_user))
    });
    Ok(covered.then_some(()).ok_or(NoJob::OtherRepository))
}

#[cfg(test)]
mod tests;
