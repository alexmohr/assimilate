// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Settling a backup that ends without a completion report of its own: one
//! the user cancelled, or one that was lost when its agent stopped or
//! restarted. Nothing else will ever announce its end, so whatever still
//! treats it as running - a dispatch task waiting on the completion bus, the
//! repository's op tracker, the UI's progress card - has to be told here.

use shared::protocol::{ServerToAgent, ServerToUi};
use tokio::sync::mpsc::error::SendError;

use crate::{
    AppState, db, error::ApiError, job_queue::CancelScope, repo_jobs,
    ws::completion_bus::OperationOutcome,
};

/// Whether [`cancel`] announces the end of a backup it found nothing in
/// flight for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Announce {
    /// Always: the user asked for this cancel, and a card still showing a
    /// backup for the repository must go even if its report was settled.
    Always,
    /// Only when a report was actually cancelled. For the agent's own
    /// "nothing running here" answer, which the system reset draws for every
    /// repository at once.
    IfReportCancelled,
}

/// Asks `agent_id` to cancel its backup of `repo_id`, the way a user's Cancel
/// does.
///
/// A run whose report is still `pending` is cancelled here and now rather
/// than once the agent answers: its trigger may not have been sent yet, and
/// the agent cannot cancel a run it has not been given - it would answer that
/// nothing is running, then run the backup when its trigger arrives. Cancelled
/// first, the run's trigger is never sent (see
/// [`crate::run_dispatch::send_trigger`]); if it already was, the agent has it
/// by the time this `CancelBackup` reaches it, and cancels it.
///
/// # Errors
///
/// Returns the `CancelBackup` back if the agent is not connected; the caller
/// settles the run itself then, and nothing has been announced.
pub async fn request_cancel(
    state: &AppState,
    agent_id: i64,
    repo_id: i64,
) -> Result<(), Box<SendError<ServerToAgent>>> {
    request_cancel_of(state, agent_id, repo_id, CancelScope::Backup).await
}

/// Asks as [`request_cancel`] does, but only for the runs `scope` covers: any
/// other run that waits in the queue for the same agent and repository stays
/// there, and a backup of another schedule keeps running.
///
/// # Errors
///
/// Returns the `CancelBackup` back if the agent is not connected; the caller
/// settles the run itself then, and nothing has been announced.
pub async fn request_cancel_of(
    state: &AppState,
    agent_id: i64,
    repo_id: i64,
    scope: CancelScope,
) -> Result<(), Box<SendError<ServerToAgent>>> {
    let jobs = state.repo_lock.jobs();
    let spared = jobs.runs_spared(agent_id, repo_id, scope);
    if let CancelScope::Schedule(schedule_id) = scope {
        crate::open_checks::cancel_unsent(&state.pool, agent_id, repo_id, schedule_id).await;
    }
    let undispatched =
        db::dispatch::cancel_pending_backup_reports_except(&state.pool, agent_id, repo_id, &spared)
            .await
            .unwrap_or_else(|e| {
                tracing::error!(
                    agent_id,
                    repo_id,
                    error = %e,
                    "failed to cancel pending backup reports; asking the agent all the same"
                );
                Vec::new()
            });
    // Nothing is left to wait for, so they need not hold up the queue.
    let withdrawn = jobs.withdraw_for_target(agent_id, repo_id, scope);
    tracing::debug!(
        agent_id,
        repo_id,
        withdrawn,
        "took cancelled jobs out of the queue"
    );
    if jobs.runs_outside(agent_id, repo_id, scope) {
        // The agent would stop that backup, and announcing an end would be
        // taken for its end.
        state.ui_broadcast.send(ServerToUi::DataChanged);
        return Ok(());
    }
    repo_jobs::send_cancel(&state.pool, &state.registry, agent_id, repo_id).await?;
    if !undispatched.is_empty() {
        announce_stopped(
            state,
            agent_id,
            repo_id,
            undispatched.into_iter().flatten().next(),
        )
        .await;
    }
    Ok(())
}

/// Cancels `agent_id`'s in-flight backup report for `repo_id` and announces
/// the backup's end per `announce`. Returns whether a report was cancelled.
/// The queue's other runs are left alone: it is not them that ended.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the report could not be updated.
pub async fn cancel(
    state: &AppState,
    agent_id: i64,
    repo_id: i64,
    announce: Announce,
) -> Result<bool, ApiError> {
    let others = state
        .repo_lock
        .jobs()
        .runs_spared(agent_id, repo_id, CancelScope::Running);
    let schedules =
        db::cancel_backup_report_except(&state.pool, agent_id, repo_id, &others).await?;
    let cancelled = !schedules.is_empty();
    if cancelled || matches!(announce, Announce::Always) {
        announce_stopped(
            state,
            agent_id,
            repo_id,
            schedules.into_iter().flatten().next(),
        )
        .await;
    }
    Ok(cancelled)
}

/// Cancels as [`cancel`] does, but never fails: a report that cannot be
/// updated is logged, and the backup's end is announced all the same, since
/// whatever waits on it must still hear that it is over. Returns whether a
/// report is known to have been cancelled.
pub async fn cancel_or_log(
    state: &AppState,
    agent_id: i64,
    repo_id: i64,
    announce: Announce,
) -> bool {
    match cancel(state, agent_id, repo_id, announce).await {
        Ok(cancelled) => cancelled,
        Err(e) => {
            tracing::error!(
                agent_id,
                repo_id,
                error = %e,
                "failed to update cancelled backup report"
            );
            announce_stopped(state, agent_id, repo_id, None).await;
            false
        }
    }
}

/// Announces that `agent_id`'s backup of `repo_id` is over without a
/// completion: wakes anything waiting on it, releases the repository's op
/// tracker entry if this backup still holds it, and tells the UI to drop it.
pub async fn announce_stopped(
    state: &AppState,
    agent_id: i64,
    repo_id: i64,
    schedule_id: Option<i64>,
) {
    state.completion_bus.publish(OperationOutcome {
        agent_id,
        repo_id,
        kind: shared::types::ScheduleType::Backup,
        run_id: None,
        success: false,
    });
    if state
        .repo_op_tracker
        .clear_agent_backup(repo_id, agent_id)
        .await
    {
        state.ui_broadcast.send(ServerToUi::RepoOpChanged {
            repo_id,
            op: state.repo_op_tracker.get(repo_id).await,
        });
    }
    match stopped_event(state, agent_id, repo_id, schedule_id).await {
        Ok(event) => state.ui_broadcast.send(event),
        Err(e) => {
            tracing::warn!(
                agent_id,
                repo_id,
                error = %e,
                "failed to name a stopped backup for the UI; clearing it silently"
            );
            state.ui_broadcast.clear_active_backup(repo_id, agent_id);
        }
    }
    state.ui_broadcast.send(ServerToUi::DataChanged);
}

async fn stopped_event(
    state: &AppState,
    agent_id: i64,
    repo_id: i64,
    schedule_id: Option<i64>,
) -> Result<ServerToUi, ApiError> {
    let agent = db::get_agent_by_id(&state.pool, agent_id).await?;
    let repo = db::get_repo_by_id(&state.pool, repo_id).await?;
    Ok(ServerToUi::BackupStopped {
        hostname: agent.hostname,
        agent_id,
        target_name: repo.name,
        repo_id,
        schedule_id,
    })
}

#[cfg(test)]
mod tests {
    use shared::time::Timestamp;
    use sqlx::PgPool;

    use super::*;
    use crate::ws::{completion_bus::OperationOutcome, ui_broadcast::ActiveBackupSnapshot};

    const KEY: &[u8] = b"stopped-backup-test-secret-key";

    fn build_test_state(pool: PgPool) -> AppState {
        crate::test_support::build_test_state(pool, KEY)
    }

    async fn agent_and_repo(pool: &PgPool) -> (i64, i64) {
        let agent = db::insert_agent(pool, "stopped-host", None, "hash", None, None)
            .await
            .unwrap();
        let passphrase_encrypted = shared::crypto::encrypt_passphrase(
            "test-passphrase",
            &shared::crypto::derive_key(KEY).unwrap(),
        )
        .unwrap();
        let repo = db::insert_repo(
            pool,
            &db::InsertRepoParams {
                name: "stopped-repo",
                repo_path: "/backups/stopped",
                ssh_user: "user",
                ssh_host: "host.local",
                ssh_port: 22,
                passphrase_encrypted: &passphrase_encrypted,
                compression: "lz4",
                encryption: "repokey",
                owner_id: None,
                sync_schedule: None,
            },
        )
        .await
        .unwrap();
        (agent.id, repo.id)
    }

    fn snapshot(agent_id: i64, repo_id: i64) -> ActiveBackupSnapshot {
        ActiveBackupSnapshot {
            hostname: "stopped-host".to_owned(),
            agent_id,
            target_name: "stopped-repo".to_owned(),
            archive_name: None,
            schedule_id: None,
            repo_id,
            progress_line: None,
            hook_lines: std::collections::VecDeque::new(),
            started_at: Timestamp::now(),
        }
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn cancel_settles_a_started_report_and_tells_everyone(pool: PgPool) {
        let state = build_test_state(pool.clone());
        let (agent_id, repo_id) = agent_and_repo(&pool).await;
        db::insert_backup_started(&pool, agent_id, repo_id, None, Timestamp::now(), None, None)
            .await
            .unwrap();
        state
            .repo_op_tracker
            .set(
                repo_id,
                shared::protocol::RepoOpKind::AgentBackup,
                "stopped-host".to_owned(),
                Some(agent_id),
            )
            .await;
        state
            .ui_broadcast
            .set_active_backup(snapshot(agent_id, repo_id));
        let mut ui = state.ui_broadcast.subscribe();
        let mut outcomes = state.completion_bus.subscribe();

        let cancelled = cancel(&state, agent_id, repo_id, Announce::IfReportCancelled)
            .await
            .unwrap();

        assert!(cancelled);
        let reports = db::list_reports_for_agent(&pool, agent_id, None, 10, 0, None)
            .await
            .unwrap();
        assert!(matches!(
            reports.first().map(|r| &r.status),
            Some(shared::types::ReportStatus::Cancelled)
        ));
        let OperationOutcome {
            agent_id: outcome_agent,
            repo_id: outcome_repo,
            kind,
            run_id: _,
            success,
        } = outcomes.try_recv().unwrap();
        assert_eq!(
            (outcome_agent, outcome_repo, success),
            (agent_id, repo_id, false)
        );
        assert_eq!(kind, shared::types::ScheduleType::Backup);
        assert!(state.repo_op_tracker.get(repo_id).await.is_none());
        assert!(state.ui_broadcast.current_active_backups().is_empty());
        let events: Vec<ServerToUi> = std::iter::from_fn(|| ui.try_recv().ok()).collect();
        assert!(events.iter().any(|e| matches!(
            e,
            ServerToUi::BackupStopped { hostname, agent_id: a, target_name, repo_id: r, .. }
                if hostname == "stopped-host"
                    && *a == agent_id
                    && target_name == "stopped-repo"
                    && *r == repo_id
        )));
        assert!(
            events
                .iter()
                .any(|e| matches!(e, ServerToUi::RepoOpChanged { op: None, .. }))
        );
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn cancel_with_nothing_in_flight_stays_quiet_unless_asked(pool: PgPool) {
        let state = build_test_state(pool.clone());
        let (agent_id, repo_id) = agent_and_repo(&pool).await;
        let mut ui = state.ui_broadcast.subscribe();

        let cancelled = cancel(&state, agent_id, repo_id, Announce::IfReportCancelled)
            .await
            .unwrap();
        assert!(!cancelled);
        assert!(ui.try_recv().is_err());

        state
            .ui_broadcast
            .set_active_backup(snapshot(agent_id, repo_id));
        let cancelled = cancel(&state, agent_id, repo_id, Announce::Always)
            .await
            .unwrap();
        assert!(!cancelled);
        assert!(state.ui_broadcast.current_active_backups().is_empty());
        let events: Vec<ServerToUi> = std::iter::from_fn(|| ui.try_recv().ok()).collect();
        assert!(
            events
                .iter()
                .any(|e| matches!(e, ServerToUi::BackupStopped { .. }))
        );
    }

    /// A report the database will not update is logged, and the backup's end
    /// is still announced.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn cancel_or_log_announces_even_when_the_report_cannot_be_updated(pool: PgPool) {
        let state = build_test_state(pool.clone());
        let (agent_id, repo_id) = agent_and_repo(&pool).await;
        db::insert_backup_started(&pool, agent_id, repo_id, None, Timestamp::now(), None, None)
            .await
            .unwrap();
        sqlx::query!(
            "ALTER TABLE backup_reports ADD CONSTRAINT test_rejects_writes CHECK (false) NOT VALID"
        )
        .execute(&pool)
        .await
        .unwrap();
        let mut outcomes = state.completion_bus.subscribe();
        let mut ui = state.ui_broadcast.subscribe();

        let (cancelled, logs) = crate::test_support::formatted_logs_while(cancel_or_log(
            &state,
            agent_id,
            repo_id,
            Announce::IfReportCancelled,
        ))
        .await;

        assert!(!cancelled);
        assert!(
            logs.contains("failed to update cancelled backup report"),
            "{logs}"
        );
        assert!(!outcomes.try_recv().unwrap().success);
        let events: Vec<ServerToUi> = std::iter::from_fn(|| ui.try_recv().ok()).collect();
        assert!(
            events
                .iter()
                .any(|e| matches!(e, ServerToUi::BackupStopped { .. }))
        );
    }

    /// Cancelling a check schedule calls off the run that waits for its agent,
    /// and leaves those of other schedules.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_queued_check_can_be_cancelled(pool: PgPool) {
        let state = build_test_state(pool.clone());
        let (agent_id, repo_id) = agent_and_repo(&pool).await;
        let mut schedules = Vec::new();
        for name in ["cancelled", "kept"] {
            let schedule_id =
                crate::test_support::insert_agent_schedule(&pool, repo_id, agent_id, name).await;
            let run = db::PendingRun {
                agent_id,
                repo_id,
                schedule_id: Some(schedule_id),
                run_id: name,
                triggered_at: Timestamp::now(),
            };
            db::insert_pending_run(
                &pool,
                shared::types::ScheduleType::Check,
                run,
                db::PendingTrigger::Manual,
            )
            .await
            .unwrap();
            schedules.push(schedule_id);
        }

        let cancelled = *schedules.first().unwrap();
        let asked =
            request_cancel_of(&state, agent_id, repo_id, CancelScope::Schedule(cancelled)).await;

        assert!(asked.is_err(), "the agent is away");
        let left: Vec<_> = crate::open_checks::queued_for_agent(&pool, agent_id)
            .await
            .into_iter()
            .map(|check| check.run_id)
            .collect();
        assert_eq!(left, ["kept"]);
    }

    /// Registers a connection for `agent_id`, returning what is sent to it.
    async fn connect(
        state: &AppState,
        agent_id: i64,
    ) -> tokio::sync::mpsc::Receiver<ServerToAgent> {
        let (tx, rx) = tokio::sync::mpsc::channel(8);
        state
            .registry
            .register(agent_id, tx, false, None, None)
            .await;
        rx
    }

    /// A run still `pending` may not have been sent to the agent yet, which
    /// then could not cancel it; it is settled here, and its end announced.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn request_cancel_settles_a_run_that_has_not_started(pool: PgPool) {
        let state = build_test_state(pool.clone());
        let (agent_id, repo_id) = agent_and_repo(&pool).await;
        db::insert_backup_pending(
            &pool,
            agent_id,
            repo_id,
            None,
            "run-early",
            Timestamp::now(),
        )
        .await
        .unwrap();
        let mut agent = connect(&state, agent_id).await;
        let mut ui = state.ui_broadcast.subscribe();
        let mut outcomes = state.completion_bus.subscribe();

        request_cancel(&state, agent_id, repo_id).await.unwrap();

        let reports = db::list_reports_for_agent(&pool, agent_id, None, 10, 0, None)
            .await
            .unwrap();
        assert!(matches!(
            reports.as_slice(),
            [report] if matches!(report.status, shared::types::ReportStatus::Cancelled)
        ));
        assert!(matches!(
            agent.try_recv(),
            Ok(ServerToAgent::CancelBackup { repo_id: r }) if r.0 == repo_id
        ));
        let woken = outcomes.try_recv().unwrap();
        assert_eq!(
            (woken.agent_id, woken.repo_id, woken.success),
            (agent_id, repo_id, false),
            "whatever waits on the run must hear it is over"
        );
        assert!(
            std::iter::from_fn(|| ui.try_recv().ok()).any(
                |event| matches!(event, ServerToUi::BackupStopped { repo_id: r, .. } if r == repo_id)
            ),
            "the UI must drop the run"
        );
    }

    /// A backup the agent is running is the agent's to cancel: its report
    /// stays as it is until the agent says the backup stopped.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn request_cancel_leaves_a_running_backup_to_the_agent(pool: PgPool) {
        let state = build_test_state(pool.clone());
        let (agent_id, repo_id) = agent_and_repo(&pool).await;
        db::insert_backup_started(&pool, agent_id, repo_id, None, Timestamp::now(), None, None)
            .await
            .unwrap();
        let mut agent = connect(&state, agent_id).await;
        let mut ui = state.ui_broadcast.subscribe();

        request_cancel(&state, agent_id, repo_id).await.unwrap();

        let reports = db::list_reports_for_agent(&pool, agent_id, None, 10, 0, None)
            .await
            .unwrap();
        assert!(matches!(
            reports.as_slice(),
            [report] if matches!(report.status, shared::types::ReportStatus::Started)
        ));
        assert!(matches!(
            agent.try_recv(),
            Ok(ServerToAgent::CancelBackup { .. })
        ));
        assert!(ui.try_recv().is_err(), "nothing has stopped yet");
    }

    /// A pending report the database will not update is logged, and the
    /// agent is still asked to cancel.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn request_cancel_asks_the_agent_even_when_the_report_cannot_be_updated(pool: PgPool) {
        let state = build_test_state(pool.clone());
        let (agent_id, repo_id) = agent_and_repo(&pool).await;
        db::insert_backup_pending(
            &pool,
            agent_id,
            repo_id,
            None,
            "run-stuck",
            Timestamp::now(),
        )
        .await
        .unwrap();
        sqlx::query!(
            "ALTER TABLE backup_reports ADD CONSTRAINT test_rejects_writes CHECK (false) NOT VALID"
        )
        .execute(&pool)
        .await
        .unwrap();
        let mut agent = connect(&state, agent_id).await;

        let (result, logs) =
            crate::test_support::formatted_logs_while(request_cancel(&state, agent_id, repo_id))
                .await;

        assert!(result.is_ok());
        assert!(
            logs.contains("failed to cancel pending backup reports"),
            "{logs}"
        );
        assert!(matches!(
            agent.try_recv(),
            Ok(ServerToAgent::CancelBackup { .. })
        ));
    }

    /// A backup whose agent or repository is gone cannot be named for the UI;
    /// it is cleared from the active backups without an event of its own.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn announce_clears_a_backup_it_cannot_name(pool: PgPool) {
        let state = build_test_state(pool);
        state.ui_broadcast.set_active_backup(snapshot(9999, 77));
        let mut ui = state.ui_broadcast.subscribe();

        let ((), logs) =
            crate::test_support::formatted_logs_while(announce_stopped(&state, 9999, 77, None))
                .await;

        assert!(logs.contains("failed to name a stopped backup"), "{logs}");
        assert!(state.ui_broadcast.current_active_backups().is_empty());
        let events: Vec<ServerToUi> = std::iter::from_fn(|| ui.try_recv().ok()).collect();
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, ServerToUi::BackupStopped { .. }))
        );
        assert!(events.iter().any(|e| matches!(e, ServerToUi::DataChanged)));
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn announce_leaves_another_operation_on_the_repo_alone(pool: PgPool) {
        let state = build_test_state(pool.clone());
        let (agent_id, repo_id) = agent_and_repo(&pool).await;
        state
            .repo_op_tracker
            .set(
                repo_id,
                shared::protocol::RepoOpKind::ServerSync,
                "server".to_owned(),
                None,
            )
            .await;

        announce_stopped(&state, agent_id, repo_id, None).await;

        assert!(state.repo_op_tracker.get(repo_id).await.is_some());
    }
}
