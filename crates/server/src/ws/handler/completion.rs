// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! A finished backup run: persisting its report, its side effects and the
//! final UI update.

use shared::{
    archive_names,
    protocol::ServerToUi,
    time::Timestamp,
    types::{BackupStatus, BackupWarningKind},
};

use super::{
    agent_text,
    backup::{resolve_agent_schedule, spawn_post_backup_indexing},
    completion_budget::CompletionKind,
    notify::{BackupCompletionNotificationArgs, dispatch_backup_completion_notification},
    quota::check_quotas_after_backup,
    validate_agent_repo,
};
use crate::{
    AppState,
    borg_failure::BorgFailure,
    db,
    ws::{completion_bus::OperationOutcome, post_backup_sync, registry::AwaitedResult},
};

async fn finalize_backup_completion(
    state: &AppState,
    hostname: &str,
    agent_id: i64,
    report_for_ui: shared::types::BackupReport,
    repo_name: String,
    settlement: BackupSettlement,
) {
    let repo_id = report_for_ui.repo_id.0;
    if let Err(e) = db::update_repo_last_op(
        &state.pool,
        repo_id,
        shared::protocol::RepoOpKind::AgentBackup,
        Timestamp::now(),
        hostname,
    )
    .await
    {
        tracing::warn!(repo_id, error = %e, "failed to persist last_op for backup");
    }
    if owns_repo_progress(state, repo_id, settlement).await {
        state
            .repo_op_tracker
            .clear_agent_backup(repo_id, agent_id)
            .await;
        state.ui_broadcast.send(ServerToUi::RepoOpChanged {
            repo_id,
            op: state.repo_op_tracker.get(repo_id).await,
        });
        state.ui_broadcast.send(ServerToUi::BackupCompleted {
            hostname: hostname.to_owned(),
            agent_id,
            target_name: repo_name,
            report: Box::new(report_for_ui),
        });
    }
    state.ui_broadcast.send(ServerToUi::DataChanged);
}

/// Whether what the server shows as going on in the repository is this run's
/// to end. The late result of a run it had given up on may arrive while a
/// later backup is running there, and must not take that one's progress down.
pub(super) async fn owns_repo_progress(
    state: &AppState,
    repo_id: i64,
    settlement: BackupSettlement,
) -> bool {
    match settlement {
        BackupSettlement::Corrected => !db::repo_has_backup_running(&state.pool, repo_id)
            .await
            .unwrap_or_else(|e| {
                tracing::error!(
                    repo_id,
                    error = %e,
                    "failed to look up whether a later backup is running; leaving its progress"
                );
                true
            }),
        BackupSettlement::Recorded
        | BackupSettlement::Superseded
        | BackupSettlement::Unrecorded => true,
    }
}

/// What became of a backup completion the server set out to record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum BackupSettlement {
    /// It settled its run.
    Recorded,
    /// It is the real result of a run the server had already marked failed
    /// on its own, and replaced that.
    Corrected,
    /// A repeat settled the run first, so this one is dropped with
    /// everything it would have set off.
    Superseded,
    /// The database would not take it. The run has finished all the same,
    /// so whoever waits on it still hears so.
    Unrecorded,
}

pub(super) async fn persist_backup_completed_report(
    state: &AppState,
    hostname: &str,
    agent_id: i64,
    status: BackupStatus,
    report: shared::types::BackupReport,
) -> BackupSettlement {
    let params = db::InsertReportParams {
        agent_id,
        repo_id: report.repo_id.0,
        schedule_id: report.schedule_id,
        started_at: report.started_at,
        finished_at: report.finished_at,
        status,
        original_size: report.original_size,
        compressed_size: report.compressed_size,
        deduplicated_size: report.deduplicated_size,
        repo_unique_csize: report.repo_unique_csize,
        files_processed: report.files_processed,
        duration_secs: report.duration_secs,
        error_message: report.error_message,
        warnings: report.warnings,
        borg_version: report.borg_version,
        matched: true,
        archive_name: report.archive_name,
        borg_command: report.borg_command,
        run_id: report.run_id,
        failed_command_source: report.failed_command_source,
    };
    match db::settle_in_flight_backup_report(&state.pool, &params).await {
        Ok(true) => BackupSettlement::Recorded,
        Ok(false) => correct_abandoned_report(state, hostname, &params).await,
        Err(e) => unrecorded(hostname, &e),
    }
}

/// Records a completion whose run is not in flight: the server may have given
/// the run up while the agent was still running it.
async fn correct_abandoned_report(
    state: &AppState,
    hostname: &str,
    params: &db::InsertReportParams,
) -> BackupSettlement {
    let agent_id = params.agent_id;
    match db::settle_abandoned_backup_report(&state.pool, params).await {
        Ok(true) => {
            tracing::info!(
                agent_id,
                hostname = %hostname,
                repo_id = params.repo_id,
                "a backup the server had given up on reported its result; report corrected"
            );
            BackupSettlement::Corrected
        }
        Ok(false) => {
            // Checked to be expected on arrival, so only a duplicate that
            // raced its original here gets this far.
            tracing::warn!(
                agent_id,
                hostname = %hostname,
                "backup completion no longer matches an in-flight run; not recorded"
            );
            BackupSettlement::Superseded
        }
        Err(e) => unrecorded(hostname, &e),
    }
}

fn unrecorded(hostname: &str, error: &crate::error::ApiError) -> BackupSettlement {
    tracing::error!(hostname = %hostname, error = %error, "failed to persist backup report");
    BackupSettlement::Unrecorded
}

/// Queues content indexing for the just-persisted archive (if the backup
/// succeeded or warned and actually persisted), and clears any pending
/// relocation flag for the agent on the same condition.
async fn handle_post_backup_report_side_effects(
    state: &AppState,
    hostname: &str,
    agent_id: i64,
    repo_id: i64,
    report_persisted: bool,
    succeeded_or_warned: bool,
    index_archive_name: Option<String>,
) {
    if report_persisted
        && succeeded_or_warned
        && let Some(archive_name) = index_archive_name
    {
        spawn_post_backup_indexing(state, repo_id, archive_name);
    }

    if succeeded_or_warned
        && let Err(e) = db::clear_relocation_for_agent(&state.pool, repo_id, agent_id).await
    {
        tracing::error!(
            hostname = %hostname,
            error = %e,
            "failed to clear relocation_pending for host"
        );
    }
}

/// What [`accepted_report`] makes of the report. One it refuses still ends the
/// job that waits for it, see [`conclude_refused`].
async fn accepted_or_ended(
    state: &AppState,
    hostname: &str,
    agent_id: i64,
    report: shared::types::BackupReport,
) -> Option<shared::types::BackupReport> {
    let reported = report.run_id.clone().map(|run_id| OperationOutcome {
        agent_id,
        repo_id: report.repo_id.0,
        kind: shared::types::ScheduleType::Backup,
        run_id: Some(run_id),
        success: !matches!(report.status, BackupStatus::Failed),
    });
    let accepted = accepted_report(state, hostname, agent_id, report).await;
    if let (None, Some(reported)) = (&accepted, reported) {
        conclude_refused(state, hostname, reported);
    }
    accepted
}

/// The report as far as the server accepts it: `None` when the agent is not
/// assigned to its repository or the report settles no run the server awaits
/// a result of, and without its schedule when that schedule does not
/// run on the agent and write into the repository. Its free text is cut to
/// the limits in [`agent_text`].
async fn accepted_report(
    state: &AppState,
    hostname: &str,
    agent_id: i64,
    report: shared::types::BackupReport,
) -> Option<shared::types::BackupReport> {
    let repo_id = report.repo_id.0;
    if !validate_agent_repo(&state.pool, agent_id, repo_id, hostname, "BackupCompleted").await {
        return None;
    }
    if !settles_awaited_run(state, hostname, agent_id, &report).await {
        return None;
    }
    let mut report = agent_text::bounded_report(report);
    report.schedule_id = resolve_agent_schedule(
        &state.pool,
        agent_id,
        repo_id,
        report.schedule_id,
        hostname,
        "BackupCompleted",
    )
    .await;
    Some(report)
}

/// Whether `report` settles a backup of `agent_id`'s the server awaits the
/// result of: the run its `run_id` names, or for a report without one, the
/// run its `BackupStarted` recorded. That run is in flight, or was marked
/// failed by the server on its own, which the agent's word then corrects.
/// Anything else - a run whose result is in, one that was cancelled, another
/// agent's or repository's, or one that never existed - is refused and logged
/// by agent and hostname only, never with the agent's own text.
async fn settles_awaited_run(
    state: &AppState,
    hostname: &str,
    agent_id: i64,
    report: &shared::types::BackupReport,
) -> bool {
    let (pool, repo_id) = (&state.pool, report.repo_id.0);
    let (run_id, started_at) = (report.run_id.as_deref(), report.started_at);
    let awaited = match db::backup_report_in_flight(pool, agent_id, repo_id, run_id, started_at)
        .await
    {
        Ok(false) => db::backup_report_abandoned(pool, agent_id, repo_id, run_id, started_at).await,
        found => found,
    };
    match awaited {
        Ok(true) => true,
        Ok(false) => {
            refuse_unsolicited(agent_id, hostname, CompletionKind::Backup);
            false
        }
        Err(e) => {
            tracing::error!(
                agent_id,
                hostname = %hostname,
                error = %e,
                "failed to look up the run a backup completion settles; ignoring it"
            );
            false
        }
    }
}

/// Ends the wait for a job whose result was refused, for example because its
/// report could not be recorded when it was queued. The agent is done with it
/// either way, so waiting on would keep the repository locked for good. A
/// result that names no job running there now ends nothing.
pub(super) fn conclude_refused(state: &AppState, hostname: &str, refused: OperationOutcome) {
    let run_id = refused.run_id.as_deref();
    let running = state.repo_lock.jobs().is_running(
        refused.agent_id,
        refused.repo_id,
        &crate::scheduler::repo_op_kind_for(refused.kind),
        run_id,
    );
    if !running {
        return;
    }
    tracing::warn!(
        hostname = %hostname,
        repo_id = refused.repo_id,
        run_id,
        "the refused result is of the job running now; ending it"
    );
    // Before the end is published, or it could take the next run's card down.
    state
        .ui_broadcast
        .clear_active_backup(refused.repo_id, refused.agent_id);
    state.completion_bus.publish(refused);
    state.ui_broadcast.send(ServerToUi::DataChanged);
}

/// Logs a completion that matches no run the server is waiting for.
pub(super) fn refuse_unsolicited(agent_id: i64, hostname: &str, kind: CompletionKind) {
    tracing::warn!(
        agent_id,
        hostname = %hostname,
        %kind,
        "refusing a completion that matches no run in flight"
    );
}

/// Notes on the run `report` settles that its archive is incomplete, before
/// the run is settled: no prune may ever find the archive on record as a
/// complete one. Returns whether the run may be settled now.
async fn mark_incomplete(
    state: &AppState,
    hostname: &str,
    agent_id: i64,
    report: &shared::types::BackupReport,
) -> bool {
    let marked = db::incomplete_archives::mark_run_incomplete(
        &state.pool,
        agent_id,
        report.repo_id.0,
        report.run_id.as_deref(),
        report.started_at,
    )
    .await;
    if let Err(e) = &marked {
        tracing::error!(
            hostname = %hostname,
            error = %e,
            "failed to record that a backup is incomplete; not recording the backup"
        );
    }
    marked.is_ok()
}

/// Writes `report` onto the run it settles. One that left an `incomplete`
/// archive is not recorded unless that is noted on the run first.
async fn settle_completion(
    state: &AppState,
    hostname: &str,
    agent_id: i64,
    report: &shared::types::BackupReport,
    incomplete: bool,
) -> BackupSettlement {
    if incomplete && !mark_incomplete(state, hostname, agent_id, report).await {
        return BackupSettlement::Unrecorded;
    }
    persist_backup_completed_report(state, hostname, agent_id, report.status, report.clone()).await
}

/// Checks a login that takes certificates after its host refused a backup with
/// `error`: its clock may have drifted, or its keys been changed.
fn check_refused_login(state: &AppState, repo_id: i64, error: Option<&str>) {
    if error.and_then(BorgFailure::from_stderr) != Some(BorgFailure::LoginRefused) {
        return;
    }
    let (state, tracker) = (state.clone(), state.background_task_tracker.clone());
    tracker.spawn_tracked(async move {
        crate::api::append_only::certificates::watch(&state, repo_id).await;
    });
}

pub(super) async fn handle_backup_completed(
    hostname: &str,
    agent_id: i64,
    state: &AppState,
    report: shared::types::BackupReport,
    warning_kind: shared::types::BackupWarningKind,
    only_canary_failed: bool,
) {
    tracing::info!(
        hostname = %hostname,
        repo_id = ?report.repo_id,
        status = ?report.status,
        "backup completed"
    );
    let Some(report) = accepted_or_ended(state, hostname, agent_id, report).await else {
        return;
    };
    let repo_id = report.repo_id.0;
    let schedule_id = report.schedule_id;
    let report_status = report.status;

    let incomplete = warning_kind == BackupWarningKind::SourceUnreadable;

    // Settled first: of two copies of one result, only the one that settles
    // the run sets anything off.
    let settlement = settle_completion(state, hostname, agent_id, &report, incomplete).await;
    let report_persisted = match settlement {
        BackupSettlement::Recorded | BackupSettlement::Corrected => true,
        BackupSettlement::Unrecorded => false,
        BackupSettlement::Superseded => return,
    };
    // A backup that wrote a canary file reports the canary's check right
    // after its result, on the same connection.
    state
        .registry
        .expect_result(agent_id, repo_id, AwaitedResult::Canary)
        .await;

    if let Some(schedule_id) = schedule_id
        && (incomplete || matches!(report_status, BackupStatus::Success | BackupStatus::Warning))
    {
        let target = crate::incomplete::FinishedTarget {
            schedule_id,
            agent_id,
            repo_id,
            started_at: report.started_at,
        };
        crate::incomplete::settle_run(&state.pool, target, incomplete).await;
    }

    // Before the completion is published: that is what lets the run's own
    // power teardown go ahead, and it must not shut the host down first.
    let finished_run = post_backup_sync::prepare(state, agent_id, hostname, &report).await;

    // A run given up on had its end published then. Its result is published
    // too, for a run given up on before it was even sent, whose dispatch is
    // still waiting - but only under its run id, or it would end the wait for
    // whichever backup came after it.
    if settlement != BackupSettlement::Corrected || report.run_id.is_some() {
        state.completion_bus.publish(OperationOutcome {
            agent_id,
            repo_id,
            kind: shared::types::ScheduleType::Backup,
            run_id: report.run_id.clone(),
            success: !matches!(report_status, BackupStatus::Failed),
        });
    }

    handle_post_backup_report_side_effects(
        state,
        hostname,
        agent_id,
        repo_id,
        report_persisted,
        matches!(report_status, BackupStatus::Success | BackupStatus::Warning),
        // One the agent could not set aside is about to be renamed, and is
        // indexed under its new name then.
        report
            .archive_name
            .clone()
            .filter(|name| !incomplete || archive_names::is_set_aside(name)),
    )
    .await;

    let repo_name = db::get_repo_name(&state.pool, repo_id)
        .await
        .unwrap_or_else(|_| repo_id.to_string());

    check_quotas_after_backup(
        state,
        hostname,
        agent_id,
        repo_id,
        schedule_id,
        report.repo_unique_csize,
        &repo_name,
    )
    .await;

    dispatch_backup_completion_notification(
        state,
        BackupCompletionNotificationArgs {
            status: report_status,
            warning_kind,
            only_canary_failed,
            hostname,
            repo_name: repo_name.clone(),
            status_str: &report_status.to_string(),
            error_message: report.error_message.clone(),
            repo_id,
            agent_id,
            schedule_id,
            archive_name: report.archive_name.clone(),
            run_id: report.run_id.clone(),
            duration_secs: report.duration_secs,
            original_size: report.original_size,
            compressed_size: report.compressed_size,
            deduplicated_size: report.deduplicated_size,
            files_processed: report.files_processed,
            warnings: report.warnings.clone(),
        },
    )
    .await;

    check_refused_login(state, repo_id, report.error_message.as_deref());
    // Whatever the outcome: a run that failed after `borg create` has still
    // changed the repository.
    post_backup_sync::spawn(state, finished_run);

    finalize_backup_completion(state, hostname, agent_id, report, repo_name, settlement).await;
}
