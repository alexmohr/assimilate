// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The server's backup of itself: its database, SSH keys and settings, written
//! on a schedule into repositories it already manages.
//!
//! The secret key is never part of it. An admin exports it once in a
//! [recovery kit](kit), and `server recover` puts the two together on a fresh
//! server.

pub mod bundle;
pub mod guard;
pub mod kit;
pub mod pg;
mod quota;
pub mod recover;
mod slot;
pub mod status;

use std::{collections::HashMap, path::Path};

use bundle::Sources;
use pg::{PgConnection, PgTools};
use shared::{
    borg::RepoHold,
    protocol::{RepoOpKind, ServerToUi},
    prune::Retention,
    server_backup::{ARCHIVE_PREFIX, ServerBackupOutcome, ServerBackupRefusal},
    time::Timestamp,
};
pub use slot::{RunHandle, RunSlot};
use tokio_util::sync::CancellationToken;

use crate::{
    AppState,
    api::archives::{classify_borg_error, get_repo_env},
    borg::Borg,
    db::{
        self,
        server_backup::{DestinationRow, RunResult, SettingsRow},
    },
    error::ApiError,
    notifications::{self, EventType, NotificationEvent},
};

/// What notifications call the server where they name an agent's host.
const HOSTNAME: &str = "Assimilate server";

/// How long borg waits for the repository lock before giving up.
const LOCK_WAIT_SECS: &str = "600";

/// Who the scheduler's runs are attributed to.
const SCHEDULER: &str = "scheduler";

/// One backup into one repository, as recorded in the run history.
struct Run {
    /// `None` if the history could not be written.
    id: Option<i64>,
    destination: DestinationRow,
}

fn failed(error: impl std::fmt::Display) -> RunResult {
    RunResult {
        outcome: ServerBackupOutcome::Failed,
        archive_name: None,
        size_bytes: None,
        error: Some(error.to_string()),
    }
}

fn cancelled() -> RunResult {
    RunResult {
        outcome: ServerBackupOutcome::Cancelled,
        archive_name: None,
        size_bytes: None,
        error: None,
    }
}

/// Starts the server backup if its schedule has come due.
pub async fn run_due(state: &AppState) {
    if let Err(error) = try_run_due(state, Timestamp::now()).await {
        tracing::error!(%error, "could not check whether a server backup is due");
    }
}

async fn try_run_due(state: &AppState, now: Timestamp) -> Result<(), ApiError> {
    let settings = db::server_backup::get_settings(&state.pool).await?;
    let next = crate::maintenance::next_cron_run(state, &settings.cron_expression).await;
    let due = settings.enabled && settings.next_run_at.is_some_and(|at| at <= now);
    // Moving the next run on claims this one, so that the next tick does not
    // start it again.
    if !due || !db::server_backup::claim_due(&state.pool, now, next).await? {
        return Ok(());
    }
    let Some(handle) = state.server_backup.try_start(&state.shutdown_token) else {
        tracing::warn!("the last server backup is still running, so this one is skipped");
        return Ok(());
    };
    spawn(state, SCHEDULER.to_owned(), handle);
    Ok(())
}

/// Runs a server backup in the background for whoever holds `handle`.
pub fn spawn(state: &AppState, actor: String, handle: RunHandle) {
    let runner = state.clone();
    state.background_task_tracker.spawn_tracked(async move {
        // Boxed: the run's future is large, and most of the tracker's are not.
        Box::pin(run(&runner, &actor, &handle)).await;
        // Only now is it over for whoever asks again because of the message.
        drop(handle);
        runner.ui_broadcast.send(ServerToUi::DataChanged);
    });
}

/// Backs the server up into every chosen repository: the database is dumped
/// once, then written to one after another, so that one that cannot be
/// reached does not keep the others from theirs.
///
/// Nothing here returns an error, because there is nobody to return one to:
/// each repository's outcome is recorded in the run history, and a failure
/// goes to the notification channels.
async fn run(state: &AppState, actor: &str, handle: &RunHandle) {
    let settings = db::server_backup::get_settings(&state.pool).await;
    let destinations = db::server_backup::list_destinations(&state.pool).await;
    let (settings, destinations) = match (settings, destinations) {
        (Ok(settings), Ok(destinations)) => (settings, destinations),
        (Err(error), _) | (_, Err(error)) => {
            tracing::error!(%error, "could not read the server backup's settings");
            return;
        }
    };
    let mut runs = Vec::new();
    for destination in destinations.into_iter().filter(|repo| repo.selected) {
        let id = db::server_backup::start_run(&state.pool, destination.repo_id)
            .await
            .inspect_err(|error| tracing::warn!(%error, "could not record a server backup"))
            .ok();
        runs.push(Run { id, destination });
    }
    state.ui_broadcast.send(ServerToUi::DataChanged);

    let cancel = handle.token();
    // Named before anything is written, because the backup says which archive
    // it belongs in.
    let archive = format!(
        "{ARCHIVE_PREFIX}{}",
        Timestamp::now().strftime("%Y-%m-%dT%H:%M:%S")
    );
    // Dropping this at the end of the run removes the files.
    let staged = tokio::select! {
        biased;
        () = cancel.cancelled() => Err(cancelled()),
        staged = stage(state, &archive) => staged.map_err(failed),
    };
    for run in runs {
        let result = match &staged {
            Err(result) => result.clone(),
            Ok(staging) => {
                let staged = Staged {
                    dir: staging.path(),
                    archive: &archive,
                };
                back_up_into(state, &settings, &run.destination, staged, actor, cancel).await
            }
        };
        finish(state, &run, &result, actor).await;
        match result.outcome {
            ServerBackupOutcome::Ok | ServerBackupOutcome::Warning => {
                // Boxed, as is the measuring: both would make every run's
                // future large.
                Box::pin(quota::act_on_breaches(state, &run.destination)).await;
            }
            ServerBackupOutcome::Failed | ServerBackupOutcome::Cancelled => {}
        }
    }
}

/// The files of one run's backup, and the archive they go into.
#[derive(Clone, Copy)]
struct Staged<'a> {
    dir: &'a Path,
    archive: &'a str,
}

/// Writes the files of the backup that goes into `archive` into a new staging
/// directory.
async fn stage(state: &AppState, archive: &str) -> Result<tempfile::TempDir, ApiError> {
    let staging = bundle::staging_dir().map_err(internal)?;
    let major = pg::server_major(&state.pool).await?;
    let sources = Sources {
        connection: PgConnection::of(&state.pool.connect_options()),
        tools: PgTools::from_env(major),
        key_dir: &crate::ssh::ssh_key_dir(),
        encryption_key: &state.encryption_key,
        archive_name: archive,
    };
    bundle::stage(&sources, staging.path())
        .await
        .map_err(internal)?;
    Ok(staging)
}

fn internal(error: impl std::fmt::Display) -> ApiError {
    ApiError::Internal(error.to_string())
}

/// Writes the staged files into one repository, in its queue like any other
/// operation there.
async fn back_up_into(
    state: &AppState,
    settings: &SettingsRow,
    destination: &DestinationRow,
    staged: Staged<'_>,
    actor: &str,
    cancel: &CancellationToken,
) -> RunResult {
    let repo_id = destination.repo_id;
    // Checked again here: the repository may have been re-encrypted since it
    // was chosen.
    if let Some(refusal) = ServerBackupRefusal::of(destination.encryption) {
        return failed(refusal);
    }
    if let Some(block) = quota::block(state, repo_id).await {
        return failed(format!("skipped: {block}"));
    }
    let op = state
        .repo_op_tracker
        .set_guarded(
            repo_id,
            RepoOpKind::ServerBackup,
            actor.to_owned(),
            state.task_registry.clone(),
        )
        .await;
    broadcast_op(state, repo_id).await;
    let locked = tokio::select! {
        biased;
        () = cancel.cancelled() => None,
        lock = state.repo_lock.acquire(repo_id) => Some(lock),
    };
    let result = if let Some(_lock) = locked {
        op.begin().await;
        broadcast_op(state, repo_id).await;
        let (hold, borg_gone) = RepoHold::watched();
        let writing = hold.scope(write_archive(state, settings, destination, staged));
        let result = tokio::select! {
            biased;
            () = cancel.cancelled() => cancelled(),
            result = writing => result.unwrap_or_else(failed),
        };
        // A borg that was just told to stop still holds the repository, so
        // nobody else gets it before that borg is gone.
        borg_gone.wait().await;
        result
    } else {
        cancelled()
    };
    op.clear_now().await;
    broadcast_op(state, repo_id).await;
    result
}

/// The original size borg reports for the archive it just made.
fn original_size(create_json: &[u8]) -> Option<i64> {
    serde_json::from_slice::<serde_json::Value>(create_json)
        .ok()?
        .pointer("/archive/stats/original_size")?
        .as_i64()
}

fn args(args: &[&str]) -> Vec<String> {
    args.iter().map(|arg| (*arg).to_owned()).collect()
}

async fn write_archive(
    state: &AppState,
    settings: &SettingsRow,
    destination: &DestinationRow,
    staged: Staged<'_>,
) -> Result<RunResult, ApiError> {
    let repo_id = destination.repo_id;
    let (url, env) = get_repo_env(&state.pool, &state.encryption_key, repo_id).await?;
    let borg = Borg::new().with_registry(state.task_registry.clone());
    let mut create = args(&[
        "create",
        "--json",
        "--lock-wait",
        LOCK_WAIT_SECS,
        "--compression",
        "zstd",
        "--files-cache",
        "disabled",
    ]);
    create.push(format!("{url}::{}", staged.archive));
    create.extend(args(&bundle::FILES));
    let created = run_borg(&borg, "borg create failed", &create, &env, Some(staged.dir)).await?;

    let pruned = if destination.append_only {
        // The key in use there only pretends to delete.
        Ok(())
    } else {
        prune(&borg, settings, &url, &env).await
    };
    Box::pin(quota::measure(state, repo_id, &url, &env)).await;
    Ok(RunResult {
        outcome: if pruned.is_ok() {
            ServerBackupOutcome::Ok
        } else {
            ServerBackupOutcome::Warning
        },
        archive_name: Some(staged.archive.to_owned()),
        size_bytes: original_size(&created.stdout),
        error: pruned.err().map(|error| error.to_string()),
    })
}

/// Removes the server backups the retention does not keep, and nothing else in
/// the repository.
async fn prune(
    borg: &Borg,
    settings: &SettingsRow,
    url: &str,
    env: &HashMap<String, String>,
) -> Result<(), ApiError> {
    let keep = |count: i32| u32::try_from(count).unwrap_or(0);
    let retention = Retention {
        daily: keep(settings.keep_daily),
        weekly: keep(settings.keep_weekly),
        monthly: keep(settings.keep_monthly),
        ..Retention::default()
    };
    let glob = format!("{ARCHIVE_PREFIX}*");
    let Some(prune) = crate::maintenance::prune_args(retention, &glob, url) else {
        return Ok(());
    };
    let local_time = crate::api::helpers::in_local_time(env);
    run_borg(borg, "borg prune failed", &prune, &local_time, None).await?;
    let compact = args(&["compact", "--lock-wait", LOCK_WAIT_SECS, url]);
    run_borg(borg, "borg compact failed", &compact, env, None).await?;
    Ok(())
}

/// Runs borg, in `dir` if given, and returns its output unless it failed. Exit
/// code 1 is a warning.
async fn run_borg(
    borg: &Borg,
    what: &str,
    args: &[String],
    env: &HashMap<String, String>,
    dir: Option<&Path>,
) -> Result<std::process::Output, ApiError> {
    let output = borg
        .run_in(args, env, dir)
        .await
        .map_err(|e| ApiError::Internal(format!("{what}: {e}")))?;
    match output.status.code() {
        Some(0 | 1) => Ok(output),
        code => {
            let stderr = String::from_utf8_lossy(&output.stderr);
            Err(match classify_borg_error(code.unwrap_or(-1), &stderr) {
                ApiError::Internal(message) => ApiError::Internal(format!("{what}: {message}")),
                other => other,
            })
        }
    }
}

async fn broadcast_op(state: &AppState, repo_id: i64) {
    let op = state.repo_op_tracker.get(repo_id).await;
    state
        .ui_broadcast
        .send(ServerToUi::RepoOpChanged { repo_id, op });
}

/// Records how a run ended, and tells the notification channels if it failed.
async fn finish(state: &AppState, run: &Run, result: &RunResult, actor: &str) {
    let repo = &run.destination.name;
    tracing::info!(%repo, outcome = %result.outcome, "server backup finished");
    let recorded = match run.id {
        Some(id) => db::server_backup::finish_run(&state.pool, id, result).await,
        None => Ok(()),
    };
    let last_op = db::update_repo_last_op(
        &state.pool,
        run.destination.repo_id,
        RepoOpKind::ServerBackup,
        Timestamp::now(),
        actor,
    )
    .await;
    for error in [recorded.err(), last_op.err()].into_iter().flatten() {
        tracing::warn!(%repo, %error, "could not record how a server backup ended");
    }
    let event_type = match result.outcome {
        ServerBackupOutcome::Ok | ServerBackupOutcome::Cancelled => return,
        ServerBackupOutcome::Warning => EventType::BackupWarning,
        ServerBackupOutcome::Failed => EventType::BackupFailed,
    };
    let event = notification(run, result, event_type);
    if let Err(error) =
        notifications::dispatch(&state.notification_service, event, &state.task_registry).await
    {
        tracing::error!(%repo, %error, "failed to dispatch the server backup's alert");
    }
}

fn notification(run: &Run, result: &RunResult, event_type: EventType) -> NotificationEvent {
    NotificationEvent {
        event_type,
        hostname: HOSTNAME.to_owned(),
        repo_name: run.destination.name.clone(),
        status: result.outcome.to_string(),
        error_message: result
            .error
            .as_ref()
            .map(|error| format!("backup of the server itself: {error}")),
        timestamp: Timestamp::now(),
        repo_id: Some(run.destination.repo_id),
        agent_id: None,
        schedule_id: None,
        schedule_name: None,
        archive_name: result.archive_name.clone(),
        run_id: None,
        duration_secs: None,
        original_size: result.size_bytes,
        compressed_size: None,
        deduplicated_size: None,
        files_processed: None,
        warnings: Vec::new(),
        next_run_at: None,
        activity_url: None,
    }
}

/// Cleans up after a server that was killed during a backup: its staged files
/// and its open runs.
pub async fn recover_interrupted(state: &AppState) {
    bundle::remove_leftovers(&std::env::temp_dir()).await;
    match db::server_backup::fail_interrupted_runs(&state.pool).await {
        Ok(0) => {}
        Ok(runs) => tracing::warn!(runs, "server backups were cut short by a restart"),
        Err(error) => tracing::warn!(%error, "could not end interrupted server backups"),
    }
}

#[cfg(test)]
mod tests;
