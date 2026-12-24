// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Backups the server marked failed on its own although the agent was still
//! running them: their real result corrects the report, once, without taking
//! down whatever runs in the repository by then (#781).

use shared::types::ReportStatus;

use super::*;

/// A Hello from an agent too old to name its process: every reconnect looks
/// like a new process to the server.
fn anonymous_hello(hostname: &str) -> Message {
    let hello = hello_frame(hostname, SOCKET_TOKEN);
    let mut hello: serde_json::Value =
        serde_json::from_str(hello.to_text().expect("a text frame")).expect("parse the hello");
    hello
        .pointer_mut("/payload")
        .and_then(serde_json::Value::as_object_mut)
        .expect("a hello payload")
        .remove("instance_id");
    Message::Text(hello.to_string().into())
}

/// Has `agent` connected, then connecting again before the server saw the
/// first connection close.
async fn replace_connection(state: &AppState, agent: &crate::db::AgentRow) {
    let (lingering, _rx) = mpsc::channel(1);
    let registry = &state.registry;
    registry
        .register(agent.id, lingering, false, None, None)
        .await;
    let hello = frames(vec![anonymous_hello(&agent.hostname)]);
    let (sink, _sent) = recording_sink();
    Box::pin(serve_agent(ClientIp::default(), sink, hello, state.clone())).await;
}

/// Starts `run_id` the way an agent does.
async fn start_run(state: &AppState, agent: &crate::db::AgentRow, repo_id: i64, run_id: &str) {
    expect_backup_run(&state.pool, agent.id, repo_id, run_id).await;
    report_started(state, agent, repo_id, run_id).await;
}

async fn report_started(state: &AppState, agent: &crate::db::AgentRow, repo_id: i64, run_id: &str) {
    let started = wire(&AgentToServer::BackupStarted {
        repo_id: RepoId(repo_id),
        schedule_id: None,
        started_at: Timestamp::now(),
        borg_command: Some("borg create ::late /home".into()),
        run_id: Some(run_id.to_owned()),
    });
    handle_agent_message(&started, &agent.hostname, agent.id, state).await;
}

/// The runs of `agent_id` and how they stand.
async fn runs_of(pool: &PgPool, agent_id: i64) -> Vec<(Option<String>, ReportStatus)> {
    let mut runs: Vec<_> = reports_of(pool, agent_id)
        .await
        .into_iter()
        .map(|report| (report.run_id, report.status))
        .collect();
    runs.sort_by(|(a, _), (b, _)| a.cmp(b));
    runs
}

fn run(run_id: &str, status: ReportStatus) -> (Option<String>, ReportStatus) {
    (Some(run_id.to_owned()), status)
}

/// The issue's scenario: the connection of an agent that cannot name its
/// process is replaced while it backs up, so the server gives the backup up.
/// The result then arrives on the new connection: it is recorded, announced
/// and notified, and a resent copy of it is refused.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_backup_given_up_on_reconnect_is_corrected_by_its_result(pool: PgPool) {
    let agent = socket_agent(&pool, "blipped-host").await;
    let (_owner, repo, _schedule) = create_agent_repo_schedule(&pool).await;
    let schedule = add_schedule(
        &pool,
        repo.id,
        agent.id,
        ScheduleType::Backup,
        "blipped-nightly",
    )
    .await;
    let _gate = crate::borg::acquire_test_binary_gate().await;
    let _borg_guard = crate::borg::override_binary_for_tests(write_fake_borg_binary().await);
    let state = build_test_state(pool.clone());
    start_run(&state, &agent, repo.id, "run-late").await;
    let mut outcomes = state.completion_bus.subscribe();
    replace_connection(&state, &agent).await;
    assert_eq!(
        runs_of(&pool, agent.id).await,
        [run("run-late", ReportStatus::Failed)]
    );
    assert!(!outcomes.try_recv().expect("given up on").success);

    let result = backup_report_message(
        agent.id,
        repo.id,
        Some(schedule.id),
        Some("run-late"),
        BackupStatus::Success,
    );
    let mut ui = state.ui_broadcast.subscribe();
    let ((_, deliveries), logs) = crate::test_support::formatted_logs_while(Box::pin(
        deliver_agent_message_with_state(&state, &agent, &result, &["backup_success"]),
    ))
    .await;

    assert!(logs.contains("report corrected"), "{logs}");
    assert_eq!(deliveries, ["backup_success".to_owned()]);
    let outcome = outcomes.try_recv().expect("the result is published");
    assert_eq!(outcome.run_id.as_deref(), Some("run-late"));
    assert!(outcome.success);
    assert!(
        drain_ui(&mut ui)
            .iter()
            .any(|event| matches!(event, ServerToUi::BackupCompleted { .. }))
    );
    let reports = reports_of(&pool, agent.id).await;
    assert_eq!(reports.len(), 1, "{reports:?}");
    let report = reports.first().unwrap();
    assert_eq!(report.status, ReportStatus::Success);
    assert_eq!(report.error_message, None);

    // The same agent sends it again, and then one that would fail the run.
    for status in [BackupStatus::Success, BackupStatus::Failed] {
        let repeat = backup_report_message(
            agent.id,
            repo.id,
            Some(schedule.id),
            Some("run-late"),
            status,
        );
        let ((), logs) = crate::test_support::formatted_logs_while(Box::pin(handle_agent_message(
            &repeat,
            &agent.hostname,
            agent.id,
            &state,
        )))
        .await;
        assert!(
            logs.contains("refusing a completion that matches no run in flight"),
            "{logs}"
        );
    }
    assert!(outcomes.try_recv().is_err());
    assert_eq!(
        runs_of(&pool, agent.id).await,
        [run("run-late", ReportStatus::Success)]
    );
}

/// By the time the late result arrives a later backup runs in the
/// repository. The late one is recorded, but the later one keeps its progress
/// card, its entry as the repository's operation, and whoever waits on it.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_late_result_leaves_the_backup_running_now_alone(pool: PgPool) {
    let (agent, repo, _schedule) = create_agent_repo_schedule(&pool).await;
    let _gate = crate::borg::acquire_test_binary_gate().await;
    let _borg_guard = crate::borg::override_binary_for_tests(write_fake_borg_binary().await);
    let state = build_test_state(pool.clone());
    start_run(&state, &agent, repo.id, "run-1").await;
    // Starting it gives up on the first.
    start_run(&state, &agent, repo.id, "run-2").await;
    let mut outcomes = state.completion_bus.subscribe();
    let mut ui = state.ui_broadcast.subscribe();

    let result = backup_report_message(
        agent.id,
        repo.id,
        None,
        Some("run-1"),
        BackupStatus::Warning,
    );
    handle_agent_message(&result, &agent.hostname, agent.id, &state).await;

    assert_eq!(
        runs_of(&pool, agent.id).await,
        [
            run("run-1", ReportStatus::Warning),
            run("run-2", ReportStatus::Started)
        ]
    );
    let outcome = outcomes.try_recv().expect("the result is published");
    let awaited = |run_id| crate::ws::completion_bus::AwaitedOperation {
        agent_id: agent.id,
        repo_id: repo.id,
        kind: ScheduleType::Backup,
        run_id: Some(run_id),
    };
    assert!(outcome.concludes(awaited("run-1")));
    assert!(!outcome.concludes(awaited("run-2")));
    assert!(state.repo_op_tracker.get(repo.id).await.is_some());
    assert_eq!(state.ui_broadcast.current_active_backups().len(), 1);
    let pushed = drain_ui(&mut ui);
    assert!(
        pushed
            .iter()
            .all(|event| !matches!(event, ServerToUi::BackupCompleted { .. })),
        "{pushed:?}"
    );
    assert!(
        pushed
            .iter()
            .any(|event| matches!(event, ServerToUi::DataChanged))
    );
    state
        .background_task_tracker
        .assert_idle(Duration::from_secs(30))
        .await;
}

/// Two runs wait on the agent. Starting the first gives up on the second,
/// which the agent has queued: once it starts, it is running again rather
/// than failed, and its result settles it like any other.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_queued_run_given_up_too_early_runs_once_it_starts(pool: PgPool) {
    let (agent, repo, _schedule) = create_agent_repo_schedule(&pool).await;
    let _gate = crate::borg::acquire_test_binary_gate().await;
    let _borg_guard = crate::borg::override_binary_for_tests(write_fake_borg_binary().await);
    let state = build_test_state(pool.clone());
    expect_backup_run(&pool, agent.id, repo.id, "run-queued").await;
    start_run(&state, &agent, repo.id, "run-first").await;
    assert_eq!(
        runs_of(&pool, agent.id).await,
        [
            run("run-first", ReportStatus::Started),
            run("run-queued", ReportStatus::Failed)
        ]
    );
    let finished = |run_id| {
        // Each run its own start time: a report is unique by it.
        let msg =
            backup_report_message(agent.id, repo.id, None, Some(run_id), BackupStatus::Success);
        wire(&AgentToServer::BackupCompleted {
            report: BackupReport {
                started_at: Timestamp::now(),
                finished_at: Timestamp::now(),
                ..report_in(&msg)
            },
            warning_kind: shared::types::BackupWarningKind::General,
            only_canary_failed: false,
            incomplete: false,
        })
    };
    handle_agent_message(&finished("run-first"), &agent.hostname, agent.id, &state).await;

    report_started(&state, &agent, repo.id, "run-queued").await;

    let reports = reports_of(&pool, agent.id).await;
    let queued = reports
        .iter()
        .find(|report| report.run_id.as_deref() == Some("run-queued"))
        .expect("the queued run");
    assert_eq!(queued.status, ReportStatus::Started);
    assert_eq!(queued.error_message, None);
    handle_agent_message(&finished("run-queued"), &agent.hostname, agent.id, &state).await;
    assert_eq!(
        runs_of(&pool, agent.id).await,
        [
            run("run-first", ReportStatus::Success),
            run("run-queued", ReportStatus::Success)
        ]
    );
    assert!(state.repo_op_tracker.get(repo.id).await.is_none());
    state
        .background_task_tracker
        .assert_idle(Duration::from_secs(30))
        .await;
}

/// A backup the agent started without a run id is corrected too, but its
/// result, naming no run, ends nobody's wait.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_late_result_without_a_run_id_is_recorded_unpublished(pool: PgPool) {
    let (agent, repo, _schedule) = create_agent_repo_schedule(&pool).await;
    let _gate = crate::borg::acquire_test_binary_gate().await;
    let _borg_guard = crate::borg::override_binary_for_tests(write_fake_borg_binary().await);
    let state = build_test_state(pool.clone());
    expect_backup(&pool, agent.id, repo.id).await;
    crate::db::fail_started_backups_for_agent_reconnect(&pool, agent.id, &agent.hostname)
        .await
        .expect("give the backup up");
    let mut outcomes = state.completion_bus.subscribe();

    let result = backup_report_message(agent.id, repo.id, None, None, BackupStatus::Success);
    handle_agent_message(&result, &agent.hostname, agent.id, &state).await;

    assert_eq!(
        runs_of(&pool, agent.id).await,
        [(None, ReportStatus::Success)]
    );
    assert!(outcomes.try_recv().is_err());
    state
        .background_task_tracker
        .assert_idle(Duration::from_secs(30))
        .await;
}

/// Only the agent whose run was given up may correct it: another agent that
/// backs up the same repository and knows the run id is refused.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn another_agent_cannot_correct_a_run_given_up_on(pool: PgPool) {
    let (agent, repo, _schedule) = create_agent_repo_schedule(&pool).await;
    let rogue = crate::db::insert_agent(&pool, "late-rogue", None, "hash", None, None)
        .await
        .expect("insert agent");
    add_schedule(
        &pool,
        repo.id,
        rogue.id,
        ScheduleType::Backup,
        "rogue-nightly",
    )
    .await;
    let state = build_test_state(pool.clone());
    start_run(&state, &agent, repo.id, "run-given-up").await;
    crate::db::fail_started_backups_for_agent_restart(&pool, agent.id, &agent.hostname)
        .await
        .expect("give the backup up");
    let mut outcomes = state.completion_bus.subscribe();

    let forged = backup_report_message(
        rogue.id,
        repo.id,
        None,
        Some("run-given-up"),
        BackupStatus::Success,
    );
    let ((), logs) = crate::test_support::formatted_logs_while(Box::pin(handle_agent_message(
        &forged,
        &rogue.hostname,
        rogue.id,
        &state,
    )))
    .await;

    assert!(
        logs.contains("refusing a completion that matches no run in flight"),
        "{logs}"
    );
    assert!(outcomes.try_recv().is_err());
    assert_eq!(
        runs_of(&pool, agent.id).await,
        [run("run-given-up", ReportStatus::Failed)]
    );
    assert!(reports_of(&pool, rogue.id).await.is_empty());
}

/// A correction the database refuses is logged and the report stays as it
/// was. The run has finished all the same, so its end is still published.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_correction_that_cannot_be_written_is_logged(pool: PgPool) {
    let (agent, repo, _schedule) = create_agent_repo_schedule(&pool).await;
    let _gate = crate::borg::acquire_test_binary_gate().await;
    let _borg_guard = crate::borg::override_binary_for_tests(write_fake_borg_binary().await);
    let state = build_test_state(pool.clone());
    start_run(&state, &agent, repo.id, "run-late").await;
    crate::db::fail_started_backups_for_agent_restart(&pool, agent.id, &agent.hostname)
        .await
        .expect("give the backup up");
    sqlx::query!(
        "ALTER TABLE backup_reports ADD CONSTRAINT test_no_success CHECK (status <> 'success')"
    )
    .execute(&pool)
    .await
    .expect("add constraint");
    let mut outcomes = state.completion_bus.subscribe();

    let result = backup_report_message(
        agent.id,
        repo.id,
        None,
        Some("run-late"),
        BackupStatus::Success,
    );
    let ((), logs) = crate::test_support::formatted_logs_while(Box::pin(handle_agent_message(
        &result,
        &agent.hostname,
        agent.id,
        &state,
    )))
    .await;

    assert!(logs.contains("failed to persist backup report"), "{logs}");
    assert!(outcomes.try_recv().is_ok());
    assert_eq!(
        runs_of(&pool, agent.id).await,
        [run("run-late", ReportStatus::Failed)]
    );
    state
        .background_task_tracker
        .assert_idle(Duration::from_secs(30))
        .await;
}

/// When the server cannot tell whether a later backup is running, a late
/// result leaves the repository's progress alone.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn progress_is_left_alone_when_a_later_backup_cannot_be_ruled_out(pool: PgPool) {
    use super::super::completion::{BackupSettlement, owns_repo_progress};

    let state = build_test_state(pool.clone());
    pool.close().await;

    let (owns, logs) = crate::test_support::formatted_logs_while(Box::pin(owns_repo_progress(
        &state,
        1,
        BackupSettlement::Corrected,
    )))
    .await;

    assert!(!owns);
    assert!(
        logs.contains("failed to look up whether a later backup is running"),
        "{logs}"
    );
    assert!(owns_repo_progress(&state, 1, BackupSettlement::Recorded).await);
}
