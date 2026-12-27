// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Offsite copies: the repository's directory copied to S3-compatible
//! storage, on a schedule and after the server's own maintenance.
//!
//! The server does the copying, since it is the only part that reaches both
//! ends: it logs in to the repository host with the key it already has there,
//! reads the directory over SFTP and passes it on part by part. Neither the
//! host nor the agents get the bucket's credentials.
//!
//! A copy holds the repository's lock in Assimilate, and does not count if
//! borg wrote to the repository from elsewhere meanwhile; see [`copy`].
//!
//! The archives can be copied to another borg repository instead, or as well;
//! see [`repo_copy`].

mod bucket;
mod copy;
mod layout;
pub mod repo_copy;
mod source;
#[cfg(test)]
mod tests;
mod upload;

use std::net::SocketAddr;

use object_store::RetryConfig;
use shared::{
    offsite::OffsiteCopyOutcome,
    protocol::{RepoOpKind, ServerToUi},
    time::Timestamp,
};

pub use self::copy::LostData;
use self::{
    bucket::{Bucket, S3Settings},
    copy::{Copied, LockWait, LostDataReason},
    layout::RepoFile,
    source::{Source, SourceHost},
};
use crate::{
    AppState,
    api::append_only::ssh_port,
    db::{
        self,
        offsite::{BehindCopy, OffsiteCopyRow, SyncedCopy},
    },
    error::ApiError,
    maintenance,
    notifications::{self, EventType, NotificationError, net},
    ssh::SshError,
};

/// Why a repository was not copied.
#[derive(Debug, thiserror::Error)]
enum CopyError {
    #[error(transparent)]
    Ssh(#[from] SshError),
    #[error(
        "the repository host gives the server no SFTP access, which an offsite copy reads the \
         repository through ({0})"
    )]
    NoFileAccess(SshError),
    #[error("this is not a repository that can be copied: {0}")]
    NotARepository(String),
    #[error(
        "borg's lock on the repository did not go away; if nothing is using the repository, break \
         the lock"
    )]
    Locked,
    #[error("the repository was changed from outside Assimilate during the copy")]
    Changed,
    #[error(
        "{0}. Nothing was copied, and the last copy is still in the bucket. If this was intended, \
         confirm it to copy the repository as it is now"
    )]
    LostData(LostDataReason),
    #[error("the folder in the bucket holds the copy of another repository")]
    OtherRepository,
    #[error("the folder in the bucket already holds other files; choose an empty one")]
    FolderInUse,
    #[error("the copy in the bucket is unusable: {0}")]
    Bucket(String),
    #[error("the settings of the bucket are not valid: {0}")]
    Settings(String),
    #[error("the bucket refused or lost a request: {0}")]
    Store(#[from] object_store::Error),
    #[error("could not read {file} from the repository: {error}")]
    Read {
        file: RepoFile,
        error: std::io::Error,
    },
    #[error(transparent)]
    Server(#[from] ApiError),
}

impl CopyError {
    fn outcome(&self) -> OffsiteCopyOutcome {
        if matches!(self, Self::LostData(_)) {
            OffsiteCopyOutcome::NeedsConfirmation
        } else {
            OffsiteCopyOutcome::Failed
        }
    }
}

impl From<NotificationError> for CopyError {
    fn from(error: NotificationError) -> Self {
        Self::Settings(error.to_string())
    }
}

/// Copies a repository to its bucket, behind any other operation on it.
/// Nothing is returned: the outcome is recorded, and a failure is reported to
/// the notification channels.
pub async fn run(state: &AppState, repo_id: i64, actor: &str, lost_data: LostData) {
    let op = state
        .repo_op_tracker
        .set_guarded(
            repo_id,
            RepoOpKind::OffsiteCopy,
            actor.to_owned(),
            state.task_registry.clone(),
        )
        .await;
    let repo_guard = state.repo_lock.acquire(repo_id).await;
    op.begin().await;
    broadcast_op(state, repo_id).await;

    let result = execute(state, repo_id, lost_data).await;
    drop(repo_guard);
    finish(state, repo_id, actor, result).await;
    op.clear_now().await;
    broadcast_op(state, repo_id).await;
    state.ui_broadcast.send(ServerToUi::DataChanged);
}

/// Records how a copy ended and reports one that failed.
async fn finish(state: &AppState, repo_id: i64, actor: &str, result: Result<Copied, CopyError>) {
    let recorded = match result {
        Ok(copied) => {
            tracing::info!(repo_id, ?copied, "offsite copy finished");
            db::offsite::record_success(&state.pool, repo_id, synced(&copied)).await
        }
        Err(e) => {
            tracing::error!(repo_id, error = %e, "offsite copy failed");
            let error = e.to_string();
            notify(state, repo_id, EventType::OffsiteCopyFailed, &error).await;
            db::offsite::record_failure(&state.pool, repo_id, e.outcome(), &error).await
        }
    };
    let last_op = db::update_repo_last_op(
        &state.pool,
        repo_id,
        RepoOpKind::OffsiteCopy,
        Timestamp::now(),
        actor,
    );
    if let Err(e) = recorded.and(last_op.await) {
        tracing::warn!(repo_id, error = %e, "could not record an offsite copy");
    }
}

fn synced(copied: &Copied) -> SyncedCopy {
    let count = |n: u64| i64::try_from(n).unwrap_or(i64::MAX);
    SyncedCopy {
        taken_at: copied.taken_at,
        files: i64::try_from(copied.files).unwrap_or(i64::MAX),
        bytes: count(copied.bytes),
        uploaded_bytes: count(copied.uploaded_bytes),
    }
}

async fn broadcast_op(state: &AppState, repo_id: i64) {
    state.ui_broadcast.send(ServerToUi::RepoOpChanged {
        repo_id,
        op: state.repo_op_tracker.get(repo_id).await,
    });
}

async fn execute(state: &AppState, repo_id: i64, lost_data: LostData) -> Result<Copied, CopyError> {
    let settings = db::offsite::get(&state.pool, repo_id)
        .await?
        .ok_or_else(|| CopyError::Settings("the offsite copy was turned off".to_owned()))?;
    // Resolved and checked anew each time: the name may point elsewhere now.
    let (endpoint, addrs) =
        net::validate_endpoint_url(&settings.endpoint, state.private_endpoints).await?;
    copy_to((&endpoint, &addrs), state, repo_id, &settings, lost_data).await
}

/// Copies the repository to the bucket at `endpoint`, connecting only to
/// `addrs`.
async fn copy_to(
    (endpoint, addrs): (&reqwest::Url, &[SocketAddr]),
    state: &AppState,
    repo_id: i64,
    settings: &OffsiteCopyRow,
    lost_data: LostData,
) -> Result<Copied, CopyError> {
    let secret = shared::crypto::decrypt_passphrase(
        &settings.secret_access_key_encrypted,
        &state.encryption_key,
    )
    .map_err(ApiError::from)?;
    let bucket = Bucket::new(
        &S3Settings {
            endpoint,
            addrs,
            region: &settings.region,
            bucket: &settings.bucket,
            prefix: &settings.prefix,
            access_key_id: &settings.access_key_id,
            secret_access_key: &secret,
        },
        RetryConfig::default(),
    )?;

    let source = open_source(state, repo_id).await?;
    copy::copy(&source, &bucket, lost_data, LockWait::DEFAULT).await
}

async fn open_source(state: &AppState, repo_id: i64) -> Result<Source, CopyError> {
    let repo = db::get_repo_by_id(&state.pool, repo_id).await?;
    let host = db::repo_hosts::get_repo_host(&state.pool, repo.repo_host_id).await?;
    Source::open(SourceHost {
        host: &host.ssh_host,
        port: ssh_port(host.ssh_port)?,
        user: &repo.ssh_user,
        host_key: host.ssh_host_key,
        repo_path: &repo.repo_path,
    })
    .await
}

/// Runs a copy in the background.
pub fn start(state: &AppState, repo_id: i64, actor: String, lost_data: LostData) {
    let runner = state.clone();
    state
        .background_task_tracker
        .spawn_tracked(async move { run(&runner, repo_id, &actor, lost_data).await });
}

/// Copies the repository after maintenance changed it, if its settings say
/// so. Expects maintenance to have let go of the repository, or to do so soon.
pub async fn after_maintenance(state: &AppState, repo_id: i64) {
    match db::offsite::get(&state.pool, repo_id).await {
        Ok(Some(OffsiteCopyRow {
            enabled: true,
            after_maintenance: true,
            ..
        })) => start(state, repo_id, "maintenance".to_owned(), LostData::Refuse),
        Ok(_) => {}
        Err(e) => {
            tracing::warn!(repo_id, error = %e, "could not look for an offsite copy to run");
        }
    }
}

/// Starts the copies that have come due and reports those that fell behind.
pub async fn run_due(state: &AppState) {
    if let Err(e) = start_due(state).await {
        tracing::error!(error = %e, "failed to start the offsite copies that are due");
    }
    if let Err(e) = report_behind(state).await {
        tracing::error!(error = %e, "failed to look for offsite copies that are behind");
    }
    if let Err(e) = repo_copy::start_due(state).await {
        tracing::error!(error = %e, "failed to start the repository copies that are due");
    }
    if let Err(e) = repo_copy::report_behind(state).await {
        tracing::error!(error = %e, "failed to look for repository copies that are behind");
    }
}

async fn start_due(state: &AppState) -> Result<(), ApiError> {
    for due in db::offsite::list_due(&state.pool, Timestamp::now()).await? {
        // Moved on first, so the next tick does not start it a second time
        // while this copy waits or runs.
        let next = maintenance::next_cron_run(state, &due.cron_expression).await;
        db::offsite::set_next_run(&state.pool, due.repo_id, next).await?;
        start(state, due.repo_id, "scheduler".to_owned(), LostData::Refuse);
    }
    Ok(())
}

async fn report_behind(state: &AppState) -> Result<(), ApiError> {
    let behind = db::offsite::claim_behind(&state.pool, Timestamp::now()).await?;
    notify_behind(state, behind, "the offsite copy").await;
    Ok(())
}

async fn notify_behind(state: &AppState, behind: Vec<BehindCopy>, what: &str) {
    for copy in behind {
        let last = copy.last_synced_at.map_or_else(
            || "it was never copied".to_owned(),
            |at| format!("the last copy is from {at}"),
        );
        let message = format!(
            "{what} is more than {} hours behind: {last}",
            copy.max_lag_hours
        );
        notify(state, copy.repo_id, EventType::OffsiteCopyBehind, &message).await;
    }
}

async fn notify(state: &AppState, repo_id: i64, event_type: EventType, message: &str) {
    let repo_name = db::get_repo_by_id(&state.pool, repo_id)
        .await
        .map(|repo| repo.name)
        .unwrap_or_default();
    // Without a host: no agent is involved, and with one the notification
    // would link to that host instead of the repository.
    let event = maintenance::repo_alert(
        event_type,
        (repo_id, repo_name),
        String::new(),
        message.to_owned(),
    );
    if let Err(e) =
        notifications::dispatch(&state.notification_service, event, &state.task_registry).await
    {
        tracing::error!(repo_id, error = %e, "failed to report an offsite copy");
    }
}
