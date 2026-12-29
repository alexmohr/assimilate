// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use shared::{
    protocol::AgentToServer,
    time::Timestamp,
    types::{BackupStatus, BackupWarningKind, RepoConfig, RepoId, canary_failure_warning},
};
use tokio::sync::mpsc;
use tracing::error;

use super::{
    BackupTaskContext,
    databases::prepare_dumps,
    send_outbound,
    transport::setup_ssh_forward,
    vms::{MachinesHold, stage_machines},
};
use crate::{
    backup::{BackupEngine, BackupError, BackupResult, BackupTarget, CanaryResult, RunCanary},
    database::{DumpMonitor, PreparedDumps, ReportDump, RuntimeClients, dump_limit},
};

pub(crate) fn make_failed_report(
    repo_id: RepoId,
    schedule_id: Option<i64>,
    started_at: Timestamp,
    error_message: String,
    run_id: Option<String>,
    borg_command: Option<String>,
) -> shared::types::BackupReport {
    let finished_at = Timestamp::now();
    shared::types::BackupReport {
        id: shared::types::ReportId(0),
        agent_id: shared::types::AgentId(0),
        repo_id,
        schedule_id,
        started_at,
        finished_at,
        status: shared::types::BackupStatus::Failed,
        original_size: 0,
        compressed_size: 0,
        deduplicated_size: 0,
        repo_unique_csize: 0,
        files_processed: 0,
        duration_secs: finished_at.since(started_at).as_secs(),
        error_message: Some(error_message),
        warnings: Vec::new(),
        borg_version: None,
        archive_name: None,
        borg_command,
        run_id,
        failed_command_source: None,
    }
}

pub(super) fn spawn_log_forwarder(
    repo_id: RepoId,
    schedule_id: Option<i64>,
    outbound_tx: mpsc::Sender<AgentToServer>,
) -> (mpsc::Sender<String>, tokio::task::JoinHandle<()>) {
    let (log_tx, mut log_rx) = mpsc::channel::<String>(256);
    let handle = tokio::spawn(async move {
        while let Some(line) = log_rx.recv().await {
            let msg = AgentToServer::BackupLog {
                repo_id,
                schedule_id,
                line,
            };
            if outbound_tx.send(msg).await.is_err() {
                break;
            }
        }
    });
    (log_tx, handle)
}

pub(super) async fn run_backup_task(
    repo_id: RepoId,
    mut target: BackupTarget,
    ctx: BackupTaskContext,
    engine: &BackupEngine,
    outbound_tx: &mpsc::Sender<AgentToServer>,
) {
    let BackupTaskContext {
        hostname,
        server,
        run_id,
    } = ctx;
    let started_at = Timestamp::now();
    let schedule_id = target.schedule_id;
    let borg_command = BackupEngine::preview_create_command(&target);
    let started_msg = AgentToServer::BackupStarted {
        repo_id,
        schedule_id,
        started_at,
        borg_command: Some(borg_command.clone()),
        run_id: run_id.clone(),
    };
    send_outbound(outbound_tx, started_msg).await;
    target.run_events = run_id.clone().map(|run_id| crate::snapshot::RunEvents {
        outbound: outbound_tx.clone(),
        run_id,
        repo_id,
    });

    let mut warnings = Vec::new();
    let prepared = prepare_run(&target, schedule_id, outbound_tx, engine, &mut warnings).await;
    target.setup_warnings.extend(warnings);
    let (dumps, machines) = match prepared {
        Ok(Prepared { dumps, machines }) => (
            dumps.map(|dumps| dumps.monitored(dump_monitor(repo_id, &target, outbound_tx))),
            machines,
        ),
        Err(reason) => {
            error!(repo_id = ?repo_id, reason = %reason, "backup could not be prepared");
            let report = failed_with_setup_warnings(
                make_failed_report(
                    repo_id,
                    schedule_id,
                    started_at,
                    reason,
                    run_id,
                    Some(borg_command),
                ),
                &target.setup_warnings,
            );
            report_backup_failure(report, outbound_tx).await;
            return;
        }
    };

    let transport = setup_ssh_forward(&mut target, &hostname, &server).await;
    target.transport = Some(std::sync::Arc::new(transport));

    // Dropped with this run however it ends, a cancel included, and its file
    // with it.
    let mut canary = target
        .canary_enabled
        .then(|| RunCanary::new(engine.task_registry().clone()));

    let (log_tx, log_forwarder) = spawn_log_forwarder(repo_id, schedule_id, outbound_tx.clone());
    let completed: CompletedBackup = {
        // Held until borg has read the images; then the next run may replace
        // them.
        let _machines = machines;
        match engine
            .run_backup_with_dumps(&target, canary.as_mut(), Some(log_tx), dumps.as_ref())
            .await
        {
            Ok(result) => build_backup_report(
                repo_id,
                schedule_id,
                started_at,
                run_id.clone(),
                with_setup_warnings(result, &target.setup_warnings),
            ),
            Err(e) => {
                let failed_command_source = e.failed_command_source();
                let (reason, command) = failure_of(repo_id, e, borg_command);
                let mut report = make_failed_report(
                    repo_id,
                    schedule_id,
                    started_at,
                    reason,
                    run_id.clone(),
                    Some(command),
                );
                report.failed_command_source = failed_command_source;
                failed_with_setup_warnings(report, &target.setup_warnings).into()
            }
        }
    };

    if let Some(dumps) = dumps {
        dumps.remove().await;
    }
    // Still there if the run failed before borg was started.
    if let Some(canary) = &mut canary {
        canary.remove().await;
    }

    if let Err(e) = log_forwarder.await {
        tracing::debug!(error = %e, "log forwarder task panicked");
    }

    let (msg, canary_result) = completed.into_message();
    send_outbound(outbound_tx, msg).await;

    if let Some(token) = canary.as_ref().and_then(RunCanary::token) {
        let nonce = token.nonce.clone();
        send_canary_result(repo_id, nonce, run_id, canary_result, outbound_tx).await;
    }
}

/// Why the backup into `repo_id` that ended with `error` failed, and the borg
/// command to show for it: `planned`, unless another one failed.
fn failure_of(repo_id: RepoId, error: BackupError, planned: String) -> (String, String) {
    if let BackupError::Skipped(reason) = error {
        error!(?repo_id, %reason, "backup skipped, treating as failure");
        return (reason, planned);
    }
    error!(?repo_id, %error, "backup failed");
    let command = error.borg_command().map_or(planned, ToOwned::to_owned);
    (error.to_string(), command)
}

/// What watches the dumps of `target`'s backup into `repo_id`.
fn dump_monitor(
    repo_id: RepoId,
    target: &BackupTarget,
    outbound_tx: &mpsc::Sender<AgentToServer>,
) -> DumpMonitor {
    let reading = target.stall_timeout;
    let sending = dump_limit(reading, target.dump_stall_timeout_secs);
    let report = dump_reports(repo_id, target, outbound_tx);
    DumpMonitor::new(sending, reading, report)
}

/// Sends the reports on the dumps of `target`'s backup to the server. One
/// that sent no limit for them does not know the reports either, and gets
/// none.
pub(super) fn dump_reports(
    repo_id: RepoId,
    target: &BackupTarget,
    outbound_tx: &mpsc::Sender<AgentToServer>,
) -> Option<ReportDump> {
    target.dump_stall_timeout_secs?;
    let schedule_id = target.schedule_id;
    let outbound = outbound_tx.clone();
    Some(Box::new(move |dump| {
        let message = AgentToServer::DatabaseDump {
            repo_id,
            schedule_id,
            dump,
        };
        // One that finds the connection busy is dropped: the next one says
        // the same.
        outbound.try_send(message).ok();
    }))
}

/// What was made ready for borg to read.
struct Prepared {
    /// The database dumps to stream into the archive.
    dumps: Option<PreparedDumps<RuntimeClients>>,
    /// Keeps the staged virtual machines as they are.
    machines: MachinesHold,
}

/// Everything that happens before borg runs, returning what borg then reads.
///
/// Virtual machines are staged first, so the archive holds the images this run
/// produced. A domain that could not be staged, or a database that cannot be
/// dumped, fails the backup: an archive that quietly holds last night's image
/// or lacks a database is worse than a run the operator is told about. What is
/// selected but not on the host now is named in `warnings` instead: nothing is
/// there to back up, and the rest of the host still needs its backup.
async fn prepare_run(
    target: &BackupTarget,
    schedule_id: Option<i64>,
    outbound_tx: &mpsc::Sender<AgentToServer>,
    engine: &BackupEngine,
    warnings: &mut Vec<String>,
) -> Result<Prepared, String> {
    // Before anything runs: a backup the host refuses changes nothing.
    engine
        .host_limits()
        .check_backup(target)
        .await
        .map_err(|refusal| refusal.to_string())?;
    let machines = stage_machines(target, schedule_id, outbound_tx, engine, warnings).await?;
    let dumps = prepare_dumps(target, warnings).await?;
    Ok(Prepared { dumps, machines })
}

/// Reports a backup that failed before borg was even reached, so the run shows
/// up with its reason instead of silently never finishing.
pub(super) async fn report_backup_failure(
    report: shared::types::BackupReport,
    outbound_tx: &mpsc::Sender<AgentToServer>,
) {
    send_outbound(
        outbound_tx,
        AgentToServer::BackupCompleted {
            report,
            warning_kind: BackupWarningKind::General,
            only_canary_failed: false,
            incomplete: false,
        },
    )
    .await;
}

/// Why nothing runs for a schedule the agent's config does not hold.
pub(super) fn unknown_schedule_reason(schedule_id: i64, repo_name: &str) -> String {
    format!(
        "schedule {schedule_id} is not in this agent's configuration for repository \
         '{repo_name}', so nothing was run. It may have been changed or deleted in the meantime."
    )
}

/// Fails a run of a schedule the agent's config does not hold. Another
/// schedule's settings must never stand in for it: the run would back up the
/// wrong files and prune with the wrong retention.
///
/// The run never started, so no `BackupStarted` goes out: the server takes one
/// as the end of whatever else the agent runs on the repository.
pub(super) async fn report_unknown_schedule(
    repo: &RepoConfig,
    schedule_id: i64,
    run_id: Option<String>,
    outbound_tx: &mpsc::Sender<AgentToServer>,
) {
    let repo_id = repo.repo_id;
    let reason = unknown_schedule_reason(schedule_id, &repo.name);
    error!(
        ?repo_id,
        schedule_id, "schedule not found in config, failing the backup"
    );
    if run_id.is_none() {
        // A server that names no run has no report a completion could settle.
        send_outbound(
            outbound_tx,
            AgentToServer::BackupRejected { repo_id, reason },
        )
        .await;
        return;
    }
    let started_at = Timestamp::now();
    let report = make_failed_report(repo_id, Some(schedule_id), started_at, reason, run_id, None);
    report_backup_failure(report, outbound_tx).await;
}

pub(super) async fn send_canary_result(
    repo_id: RepoId,
    nonce: String,
    run_id: Option<String>,
    result: Option<CanaryResult>,
    outbound_tx: &mpsc::Sender<AgentToServer>,
) {
    let Some(result) = result else { return };
    let msg = AgentToServer::CanaryVerified {
        repo_id,
        success: result.success,
        nonce,
        archive_name: result.archive_name,
        error_message: result.error_message,
        run_id,
    };
    send_outbound(outbound_tx, msg).await;
}

/// Everything a finished backup task reports back to the server.
pub(super) struct CompletedBackup {
    report: shared::types::BackupReport,
    warning_kind: BackupWarningKind,
    canary_result: Option<CanaryResult>,
}

impl CompletedBackup {
    /// The message that reports this run, and the canary result that is sent
    /// on its own once the report is out. A failed canary makes a run that
    /// was otherwise fine a warning, and leads the run's warnings.
    fn into_message(self) -> (AgentToServer, Option<CanaryResult>) {
        let Self {
            mut report,
            warning_kind,
            canary_result,
        } = self;
        let mut only_canary_failed = false;
        if let Some(failed) = canary_result.as_ref().filter(|canary| !canary.success) {
            let warning =
                canary_failure_warning(&failed.archive_name, failed.error_message.as_deref());
            if report.status == BackupStatus::Success {
                report.status = BackupStatus::Warning;
                only_canary_failed = true;
            }
            report.error_message.get_or_insert_with(|| warning.clone());
            report.warnings.insert(0, warning);
        }
        let (warning_kind, incomplete) = warning_kind.to_wire();
        let msg = AgentToServer::BackupCompleted {
            report,
            warning_kind,
            only_canary_failed,
            incomplete,
        };
        (msg, canary_result)
    }
}

/// A run that failed warned about nothing and verified no canary.
impl From<shared::types::BackupReport> for CompletedBackup {
    fn from(report: shared::types::BackupReport) -> Self {
        Self {
            report,
            warning_kind: BackupWarningKind::General,
            canary_result: None,
        }
    }
}

/// A run that left out what its schedule asked for says so on its report,
/// and reads as a warning rather than a clean success.
fn with_setup_warnings(mut result: BackupResult, setup_warnings: &[String]) -> BackupResult {
    if !setup_warnings.is_empty() {
        result.warnings.extend(setup_warnings.iter().cloned());
        if result.status == shared::types::BackupStatus::Success {
            result.status = shared::types::BackupStatus::Warning;
        }
    }
    result
}

/// A failed or skipped run still says what it left out by the host's own
/// settings: the operator reading why it failed should also learn that, say,
/// its database dumps were never going to run on this host.
fn failed_with_setup_warnings(
    mut report: shared::types::BackupReport,
    setup_warnings: &[String],
) -> shared::types::BackupReport {
    report.warnings.extend(setup_warnings.iter().cloned());
    report
}

pub(super) fn build_backup_report(
    repo_id: RepoId,
    schedule_id: Option<i64>,
    started_at: Timestamp,
    run_id: Option<String>,
    result: BackupResult,
) -> CompletedBackup {
    let finished_at = Timestamp::now();
    let report = shared::types::BackupReport {
        id: shared::types::ReportId(0),
        agent_id: shared::types::AgentId(0),
        repo_id,
        schedule_id,
        started_at,
        finished_at,
        status: result.status,
        original_size: result.original_size,
        compressed_size: result.compressed_size,
        deduplicated_size: result.deduplicated_size,
        repo_unique_csize: result.repo_unique_csize,
        files_processed: result.files_processed,
        duration_secs: result.duration_secs,
        error_message: result.error_message,
        warnings: result.warnings,
        borg_version: None,
        archive_name: result.archive_name,
        borg_command: result.borg_command,
        run_id,
        failed_command_source: result.failed_command_source,
    };
    CompletedBackup {
        report,
        warning_kind: result.warning_kind,
        canary_result: result.canary_result,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn result(status: BackupStatus, warnings: &[&str]) -> BackupResult {
        BackupResult {
            status,
            original_size: 0,
            compressed_size: 0,
            deduplicated_size: 0,
            repo_unique_csize: 0,
            files_processed: 0,
            duration_secs: 0,
            error_message: None,
            warnings: warnings.iter().map(|w| (*w).to_owned()).collect(),
            warning_kind: BackupWarningKind::General,
            archive_name: None,
            borg_command: None,
            failed_command_source: None,
            canary_result: None,
        }
    }

    #[test]
    fn setup_warnings_turn_a_clean_success_into_a_warning() {
        let out = with_setup_warnings(
            result(BackupStatus::Success, &[]),
            &["database dump skipped".to_owned()],
        );
        assert_eq!(out.status, BackupStatus::Warning);
        assert_eq!(out.warnings, vec!["database dump skipped".to_owned()]);
    }

    #[test]
    fn setup_warnings_are_added_without_masking_a_worse_status() {
        let out = with_setup_warnings(
            result(BackupStatus::Failed, &["borg: file vanished"]),
            &["vm skipped".to_owned()],
        );
        assert_eq!(out.status, BackupStatus::Failed);
        assert_eq!(
            out.warnings,
            vec!["borg: file vanished".to_owned(), "vm skipped".to_owned()]
        );
    }

    #[test]
    fn no_setup_warnings_leave_the_result_as_it_was() {
        let out = with_setup_warnings(result(BackupStatus::Success, &[]), &[]);
        assert_eq!(out.status, BackupStatus::Success);
        assert_eq!(out.warnings, Vec::<String>::new());
    }

    /// The report and `only_canary_failed` a run ending in `status` sends
    /// when its canary check ended in `canary_error`.
    fn sent_with_canary(
        status: BackupStatus,
        warnings: &[&str],
        canary_error: Option<&str>,
    ) -> (shared::types::BackupReport, bool) {
        let mut result = result(status, warnings);
        result.canary_result = Some(CanaryResult {
            success: canary_error.is_none(),
            archive_name: "nightly-1".to_owned(),
            error_message: canary_error.map(ToOwned::to_owned),
        });
        let completed = build_backup_report(RepoId(1), None, Timestamp::now(), None, result);
        let (msg, canary) = completed.into_message();
        assert!(canary.is_some(), "the result is sent on its own as well");
        let mut msg = serde_json::to_value(msg).unwrap();
        let mut sent = |field: &str| msg.pointer_mut(field).unwrap().take();
        let report = serde_json::from_value(sent("/payload/report")).unwrap();
        let only_canary_failed = sent("/payload/only_canary_failed") == serde_json::json!(true);
        (report, only_canary_failed)
    }

    #[test]
    fn a_failed_canary_makes_a_clean_run_a_warning_that_says_why() {
        let (report, only_canary) = sent_with_canary(BackupStatus::Success, &[], Some("exit 2"));
        assert_eq!(report.status, BackupStatus::Warning);
        let warning = canary_failure_warning("nightly-1", Some("exit 2"));
        assert_eq!(report.error_message.as_ref(), Some(&warning));
        assert_eq!(report.warnings, vec![warning]);
        assert!(only_canary);
    }

    #[test]
    fn a_failed_canary_leads_the_warnings_a_run_already_had() {
        let (report, only_canary) =
            sent_with_canary(BackupStatus::Warning, &["file changed"], Some("exit 2"));
        assert_eq!(report.status, BackupStatus::Warning);
        assert_eq!(
            report.warnings,
            vec![
                canary_failure_warning("nightly-1", Some("exit 2")),
                "file changed".to_owned()
            ]
        );
        assert!(!only_canary, "the run's own warning is still notified");
    }

    #[test]
    fn a_passed_canary_leaves_the_run_as_it_was() {
        let (report, only_canary) = sent_with_canary(BackupStatus::Success, &[], None);
        assert_eq!(report.status, BackupStatus::Success);
        assert_eq!(report.warnings, Vec::<String>::new());
        assert!(!only_canary);
    }

    #[tokio::test]
    async fn the_canary_result_names_its_run() {
        let (tx, mut rx) = mpsc::channel(1);
        let result = CanaryResult {
            success: true,
            archive_name: "nightly-1".to_owned(),
            error_message: None,
        };
        send_canary_result(
            RepoId(1),
            "nonce".to_owned(),
            Some("run-1".to_owned()),
            Some(result),
            &tx,
        )
        .await;
        assert!(matches!(
            rx.try_recv(),
            Ok(AgentToServer::CanaryVerified { run_id: Some(run_id), .. }) if run_id == "run-1"
        ));
    }

    fn failed(reason: &str) -> shared::types::BackupReport {
        make_failed_report(
            RepoId(1),
            Some(2),
            Timestamp::now(),
            reason.to_owned(),
            Some("run-1".to_owned()),
            None,
        )
    }

    #[test]
    fn a_failed_run_still_carries_what_the_host_left_out() {
        let out = failed_with_setup_warnings(
            failed("borg exited with code 2"),
            &[crate::executor::transport::DATABASES_OFF_WARNING.to_owned()],
        );
        assert_eq!(out.status, BackupStatus::Failed);
        assert_eq!(
            out.error_message.as_deref(),
            Some("borg exited with code 2")
        );
        assert_eq!(
            out.warnings,
            vec![crate::executor::transport::DATABASES_OFF_WARNING.to_owned()]
        );
    }

    #[test]
    fn a_failed_run_without_setup_warnings_has_none() {
        let out = failed_with_setup_warnings(failed("staging failed"), &[]);
        assert_eq!(out.status, BackupStatus::Failed);
        assert_eq!(out.warnings, Vec::<String>::new());
    }
}
