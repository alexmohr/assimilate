// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Backup runs starting, being rejected and being cancelled, and the content
//! indexing that follows a finished run.

use shared::{protocol::ServerToUi, time::Timestamp};
use sqlx::PgPool;

use super::{
    agent_text::{self, Logged},
    validate_agent_repo,
};
use crate::{
    AppState, archive_growth, archive_index, db,
    ws::{
        completion_bus::OperationOutcome, post_backup_sync, stopped_backup,
        ui_broadcast::ActiveBackupSnapshot,
    },
};

/// The archive a `borg create` command line writes, unless its name is too
/// long to keep (see [`agent_text::bounded_archive_name`]).
fn extract_archive_name(borg_command: &str) -> Option<String> {
    borg_command
        .split_whitespace()
        .find(|s| s.starts_with("::"))
        .map(|s| s.trim_start_matches("::").to_owned())
        .filter(|s| !s.is_empty())
        .and_then(agent_text::bounded_archive_name)
}

pub(super) struct BackupStartedArgs<'a> {
    pub(super) hostname: &'a str,
    pub(super) agent_id: i64,
    pub(super) state: &'a AppState,
    pub(super) repo_id: shared::types::RepoId,
    pub(super) schedule_id: Option<i64>,
    pub(super) started_at: Timestamp,
    pub(super) borg_command: Option<String>,
    pub(super) run_id: Option<String>,
}

pub(super) async fn handle_backup_started(args: BackupStartedArgs<'_>) {
    let BackupStartedArgs {
        hostname,
        agent_id,
        state,
        repo_id,
        schedule_id,
        started_at,
        borg_command,
        run_id,
    } = args;

    tracing::info!(
        hostname = %hostname,
        repo_id = ?repo_id,
        started_at = %started_at,
        "backup started"
    );
    if !validate_agent_repo(&state.pool, agent_id, repo_id.0, hostname, "BackupStarted").await {
        return;
    }
    let borg_command = agent_text::bounded_borg_command(borg_command);
    let schedule_id = resolve_agent_schedule(
        &state.pool,
        agent_id,
        repo_id.0,
        schedule_id,
        hostname,
        "BackupStarted",
    )
    .await;
    if let Err(e) = db::insert_backup_started(
        &state.pool,
        agent_id,
        repo_id.0,
        schedule_id,
        started_at,
        borg_command.as_deref(),
        run_id.as_deref(),
    )
    .await
    {
        tracing::error!(
            hostname = %hostname,
            error = %e,
            "failed to insert backup started row"
        );
    }
    // If the agent restarted and is starting a new backup, any existing
    // 'started' rows for this agent+repo are orphaned - fail them.
    if let Err(e) = db::fail_other_started_backups(
        &state.pool,
        agent_id,
        repo_id.0,
        run_id.as_deref(),
        started_at,
        hostname,
    )
    .await
    {
        tracing::error!(
            hostname = %hostname,
            error = %e,
            "failed to clean up orphaned backup rows"
        );
    }
    let unsent = state.repo_lock.jobs().unsent_runs(agent_id);
    crate::job_queue::reports::keep_waiting(&state.pool, agent_id, &unsent).await;
    state
        .repo_op_tracker
        .start_agent_backup(repo_id.0, agent_id, hostname.to_owned())
        .await;
    state.ui_broadcast.send(ServerToUi::RepoOpChanged {
        repo_id: repo_id.0,
        op: state.repo_op_tracker.get(repo_id.0).await,
    });
    if let Ok(target_name) = db::get_repo_name(&state.pool, repo_id.0).await {
        let archive_name = borg_command.as_deref().and_then(extract_archive_name);
        state.ui_broadcast.set_active_backup(ActiveBackupSnapshot {
            hostname: hostname.to_owned(),
            agent_id,
            target_name: target_name.clone(),
            archive_name: archive_name.clone(),
            schedule_id,
            repo_id: repo_id.0,
            progress_line: None,
            hook_lines: std::collections::VecDeque::new(),
            started_at,
        });
        state.ui_broadcast.send(ServerToUi::BackupStarted {
            hostname: hostname.to_owned(),
            agent_id,
            target_name,
            archive_name,
            schedule_id,
            started_at,
        });
    }
    state.ui_broadcast.send(ServerToUi::DataChanged);
}

/// Queues content indexing for the archive just backed up, running in the
/// background so the caller doesn't block on it.
pub(in crate::ws) fn spawn_post_backup_indexing(
    state: &AppState,
    repo_id: i64,
    archive_name: String,
) {
    let pool = state.pool.clone();
    let encryption_key = state.encryption_key;
    let repo_lock = state.repo_lock.clone();
    let background_task_tracker = state.background_task_tracker.clone();
    let task_registry = state.task_registry.clone();
    let spawner = background_task_tracker.clone();
    let state = state.clone();
    spawner.spawn_tracked(async move {
        match archive_index::ensure_indexed(
            pool,
            encryption_key,
            repo_id,
            archive_name.clone(),
            repo_lock,
            &background_task_tracker,
            task_registry,
        )
        .await
        {
            Ok(status) => {
                tracing::debug!(
                    repo_id,
                    archive_name = %archive_name,
                    status = ?status,
                    "queued archive indexing after backup"
                );
                archive_growth::queue(&state, repo_id, &archive_name).await;
            }
            Err(e) => {
                tracing::error!(
                    repo_id,
                    archive_name = %archive_name,
                    error = %e,
                    "failed to queue archive indexing after backup"
                );
            }
        }
    });
}

pub(super) async fn handle_backup_rejected(
    hostname: &str,
    agent_id: i64,
    state: &AppState,
    repo_id: shared::types::RepoId,
    reason: &str,
) {
    let logged_reason = Logged(reason);
    tracing::warn!(
        hostname = %hostname,
        repo_id = ?repo_id,
        reason = %logged_reason,
        "backup rejected by agent"
    );
    if !validate_agent_repo(&state.pool, agent_id, repo_id.0, hostname, "BackupRejected").await {
        return;
    }
    state.completion_bus.publish(OperationOutcome {
        agent_id,
        repo_id: repo_id.0,
        kind: shared::types::ScheduleType::Backup,
        run_id: None,
        success: false,
    });
}

pub(super) async fn handle_backup_cancelled(
    hostname: &str,
    agent_id: i64,
    state: &AppState,
    repo_id: shared::types::RepoId,
) {
    tracing::info!(
        hostname = %hostname,
        repo_id = ?repo_id,
        "backup cancelled by agent"
    );
    if !validate_agent_repo(
        &state.pool,
        agent_id,
        repo_id.0,
        hostname,
        "BackupCancelled",
    )
    .await
    {
        return;
    }
    let cancelled =
        stopped_backup::cancel_or_log(state, agent_id, repo_id.0, stopped_backup::Announce::Always)
            .await;
    acknowledge_cancellation(hostname, agent_id, state, repo_id).await;
    // An archive written before the abort, or one a prune removed, has
    // changed the repository as much as a run that finished. Only for a run
    // that was in flight, though: each sync queues a listing of the whole
    // repository, and an agent can send this message as often as it likes.
    if cancelled {
        post_backup_sync::spawn(
            state,
            post_backup_sync::cancelled(agent_id, hostname, repo_id.0),
        );
    }
}

/// The agent's answer to a cancel when it has no backup running for the
/// repository - it was stopped or restarted after the run was handed to it,
/// so the run will never report anything. Settles the run as cancelled.
///
/// Not checked against the agent's repository assignments the way its other
/// reports are: the update only ever touches this agent's own reports, and
/// the system reset asks every agent to cancel every repository, so each one
/// answers this for repositories it was never assigned.
pub(super) async fn handle_backup_not_running(
    hostname: &str,
    agent_id: i64,
    state: &AppState,
    repo_id: shared::types::RepoId,
) {
    match stopped_backup::cancel(
        state,
        agent_id,
        repo_id.0,
        stopped_backup::Announce::IfReportCancelled,
    )
    .await
    {
        Ok(true) => tracing::info!(
            hostname = %hostname,
            repo_id = ?repo_id,
            "agent had no backup running to cancel; settled the run as cancelled"
        ),
        Ok(false) => {}
        Err(e) => {
            tracing::error!(
                hostname = %hostname,
                repo_id = ?repo_id,
                error = %e,
                "failed to settle a backup the agent is not running"
            );
            return;
        }
    }
    acknowledge_cancellation(hostname, agent_id, state, repo_id).await;
}

/// Records that the agent has seen the cancellation, so the reconnect
/// catch-up stops repeating it.
async fn acknowledge_cancellation(
    hostname: &str,
    agent_id: i64,
    state: &AppState,
    repo_id: shared::types::RepoId,
) {
    if let Err(e) = db::acknowledge_cancellation(&state.pool, agent_id, repo_id.0).await {
        tracing::error!(
            hostname = %hostname,
            repo_id = ?repo_id,
            error = %e,
            "failed to acknowledge cancellation"
        );
    }
}

/// The schedule an agent's report about `repo_id` names, kept only if that
/// schedule runs on this agent and writes into this repository; anything else
/// is dropped to `None`, as if the run had no schedule. Reports, notifications,
/// catch-ups and quota enforcement all key off this id, so an agent must not be
/// able to point it at someone else's schedule.
///
/// Not a security event on its own: a schedule retargeted or deleted while
/// its run was in flight lands here too.
pub(super) async fn resolve_agent_schedule(
    pool: &PgPool,
    agent_id: i64,
    repo_id: i64,
    schedule_id: Option<i64>,
    hostname: &str,
    msg_type: &str,
) -> Option<i64> {
    let schedule_id = schedule_id?;
    match db::schedule_runs_agent_on_repo(pool, schedule_id, agent_id, repo_id).await {
        Ok(true) => Some(schedule_id),
        Ok(false) => {
            tracing::warn!(
                security = true,
                hostname = %hostname,
                agent_id,
                repo_id,
                schedule_id,
                msg_type = %msg_type,
                "agent named a schedule that does not run it on this repo; ignoring the schedule"
            );
            None
        }
        Err(e) => {
            tracing::error!(
                hostname = %hostname,
                agent_id,
                repo_id,
                schedule_id,
                msg_type = %msg_type,
                error = %e,
                "failed to check the schedule an agent reported; ignoring the schedule"
            );
            None
        }
    }
}

#[cfg(test)]
mod schedule_trust_tests;
