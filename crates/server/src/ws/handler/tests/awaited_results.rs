// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Verify and canary results count only when the server is waiting on them:
//! a verify it sent the agent, the canary of a backup that just settled.

use super::*;

const MISMATCH: &str = "archive data mismatch";

fn verify_completed(repo_id: i64) -> String {
    wire(&AgentToServer::VerifyCompleted {
        repo_id: RepoId(repo_id),
        success: false,
        duration_secs: 9,
        error_message: Some(MISMATCH.to_owned()),
        files_verified: 12,
    })
}

fn canary(repo_id: i64, nonce: String, archive_name: String, error: Option<String>) -> String {
    wire(&AgentToServer::CanaryVerified {
        repo_id: RepoId(repo_id),
        success: error.is_none(),
        nonce,
        archive_name,
        error_message: error,
        run_id: None,
    })
}

async fn canaries_of(pool: &PgPool, schedule_id: i64) -> Vec<crate::db::CanaryResultRow> {
    crate::db::list_canary_results(pool, schedule_id, 10)
        .await
        .expect("list canary results")
}

/// What the server logs while `agent` reports `msg`.
async fn logs_of(state: &AppState, agent: &crate::db::AgentRow, msg: &str) -> String {
    let ((), logs) = crate::test_support::formatted_logs_while(Box::pin(handle_agent_message(
        msg,
        &agent.hostname,
        agent.id,
        state,
    )))
    .await;
    logs
}

/// Has `agent` connected, so a request the server sends it goes out.
async fn connect(state: &AppState, agent_id: i64) -> mpsc::Receiver<ServerToAgent> {
    let (tx, rx) = mpsc::channel(8);
    state
        .registry
        .register(agent_id, tx, true, None, None)
        .await;
    rx
}

/// A verify result nobody asked for is refused before it sets anything off,
/// and logged by agent alone; one for a verify the server sent is published
/// and pushed, once.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_verify_result_counts_only_for_a_verify_that_was_sent(pool: PgPool) {
    let (agent, repo, _schedule) = create_agent_repo_schedule(&pool).await;
    let state = build_test_state(pool);
    let mut outcomes = state.completion_bus.subscribe();
    let mut ui = state.ui_broadcast.subscribe();
    let result = verify_completed(repo.id);

    let logs = logs_of(&state, &agent, &result).await;
    assert!(outcomes.try_recv().is_err());
    assert!(drain_ui(&mut ui).is_empty());
    assert!(logs.contains("kind=verify"), "{logs}");
    assert!(logs.contains(&format!("agent_id={}", agent.id)), "{logs}");
    assert!(!logs.contains(MISMATCH), "{logs}");

    let mut agent_rx = connect(&state, agent.id).await;
    state
        .registry
        .send_to(
            agent.id,
            ServerToAgent::RunVerifyNow {
                repo_id: RepoId(repo.id),
                request_id: None,
            },
        )
        .await
        .expect("send the verify");
    assert!(matches!(
        agent_rx.try_recv(),
        Ok(ServerToAgent::RunVerifyNow { .. })
    ));
    handle_agent_message(&result, &agent.hostname, agent.id, &state).await;
    handle_agent_message(&result, &agent.hostname, agent.id, &state).await;

    let outcome = outcomes.try_recv().expect("the result is published");
    assert_eq!((outcome.repo_id, outcome.success), (repo.id, false));
    assert!(
        outcomes.try_recv().is_err(),
        "the repeat must not be published"
    );
    let pushed = drain_ui(&mut ui);
    assert_eq!(
        pushed
            .iter()
            .filter(|event| matches!(event, ServerToUi::VerifyCompleted { .. }))
            .count(),
        1
    );
}

/// How a check and a verify ended is kept for the protection score, but only
/// if the server asked for it.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn an_awaited_check_or_verify_result_is_remembered(pool: PgPool) {
    let (agent, repo, _schedule) = create_agent_repo_schedule(&pool).await;
    let state = build_test_state(pool.clone());
    let checks = async || {
        let checks = crate::db::repo_checks::list(&pool).await.expect("checks");
        let of_repo = checks.into_iter().find(|c| c.repo_id == repo.id);
        let checks = of_repo.expect("the repository is listed");
        (checks.failed, checks.last_passed_at.is_some())
    };

    let passed = check_completed(repo.id, true);
    handle_agent_message(&passed, &agent.hostname, agent.id, &state).await;
    assert_eq!(checks().await, (false, false), "nobody asked");

    for (kind, message, expected) in [
        (AwaitedResult::Check, passed, (false, true)),
        (
            AwaitedResult::Verify,
            verify_completed(repo.id),
            (true, true),
        ),
    ] {
        state.registry.expect_result(agent.id, repo.id, kind).await;
        handle_agent_message(&message, &agent.hostname, agent.id, &state).await;
        assert_eq!(checks().await, expected);
    }
}

/// A canary result with no backup before it is refused: nothing is stored
/// or pushed. The one that follows a backup's result is stored, and a second
/// one after the same backup is refused.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_canary_result_counts_only_after_a_backup_settles(pool: PgPool) {
    let (agent, repo, schedule) = create_agent_repo_schedule(&pool).await;
    let _gate = crate::borg::acquire_test_binary_gate().await;
    let _borg_guard = crate::borg::override_binary_for_tests(write_fake_borg_binary().await);
    let state = build_test_state(pool.clone());
    let mut ui = state.ui_broadcast.subscribe();
    let result = canary(
        repo.id,
        "nonce-1".to_owned(),
        "nightly-1".to_owned(),
        Some("canary content mismatch".to_owned()),
    );

    let logs = logs_of(&state, &agent, &result).await;
    assert!(canaries_of(&pool, schedule.id).await.is_empty());
    assert!(drain_ui(&mut ui).is_empty());
    assert!(logs.contains("kind=canary"), "{logs}");
    assert!(!logs.contains("canary content mismatch"), "{logs}");

    expect_backup_run(&pool, agent.id, repo.id, "run-canary").await;
    let backup = backup_report_message(
        agent.id,
        repo.id,
        Some(schedule.id),
        Some("run-canary"),
        BackupStatus::Success,
    );
    handle_agent_message(&backup, &agent.hostname, agent.id, &state).await;
    handle_agent_message(&result, &agent.hostname, agent.id, &state).await;
    handle_agent_message(&result, &agent.hostname, agent.id, &state).await;
    state
        .background_task_tracker
        .assert_idle(Duration::from_secs(30))
        .await;

    let stored = canaries_of(&pool, schedule.id).await;
    assert_eq!(stored.len(), 1, "{stored:?}");
    let stored = stored.first().unwrap();
    assert_eq!(stored.canary_filename.as_deref(), Some("nonce-1"));
    assert_eq!(stored.archive_name.as_deref(), Some("nightly-1"));
    assert_eq!(
        drain_ui(&mut ui)
            .iter()
            .filter(|event| matches!(event, ServerToUi::CanaryVerified { .. }))
            .count(),
        1
    );
}

/// A verify or canary result past the session's budget is dropped like any
/// other completion, without using up the result the server waits on.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn verify_and_canary_results_past_a_sessions_budget_are_dropped(pool: PgPool) {
    let (agent, repo, schedule) = create_agent_repo_schedule(&pool).await;
    let state = build_test_state(pool.clone());
    let mut outcomes = state.completion_bus.subscribe();
    let mut completions = CompletionBudget::new();
    let spent = check_completed(repo.id, true);
    for _ in 0..super::super::completion_budget::COMPLETION_BURST {
        handle_session_message(&spent, &agent.hostname, agent.id, &state, &mut completions).await;
    }
    let mut ui = state.ui_broadcast.subscribe();

    for (kind, result) in [
        (AwaitedResult::Verify, verify_completed(repo.id)),
        (
            AwaitedResult::Canary,
            canary(repo.id, "nonce-1".to_owned(), String::new(), None),
        ),
    ] {
        state.registry.expect_result(agent.id, repo.id, kind).await;
        handle_session_message(&result, &agent.hostname, agent.id, &state, &mut completions).await;
        assert!(
            state.registry.take_awaited(agent.id, repo.id, kind).await,
            "the dropped {kind:?} result must not have used up the one it answers"
        );
    }

    assert!(outcomes.try_recv().is_err());
    assert!(drain_ui(&mut ui).is_empty());
    assert!(canaries_of(&pool, schedule.id).await.is_empty());
}

/// A canary result's error message and nonce are cut to their limits before
/// they are stored or pushed, and an over-long archive name is dropped.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn an_over_long_canary_result_is_cut_on_receipt(pool: PgPool) {
    use super::super::agent_text::{
        MAX_ARCHIVE_NAME_CHARS, MAX_CANARY_NONCE_CHARS, MAX_ERROR_MESSAGE_CHARS,
    };
    let (agent, repo, schedule) = create_agent_repo_schedule(&pool).await;
    let state = build_test_state(pool.clone());
    let mut ui = state.ui_broadcast.subscribe();
    let cut_to = |max: usize| max.saturating_add("...".len());

    state
        .registry
        .expect_result(agent.id, repo.id, AwaitedResult::Canary)
        .await;
    let result = canary(
        repo.id,
        "n".repeat(MAX_CANARY_NONCE_CHARS * 2),
        "a".repeat(MAX_ARCHIVE_NAME_CHARS + 1),
        Some("e".repeat(MAX_ERROR_MESSAGE_CHARS * 2)),
    );
    handle_agent_message(&result, &agent.hostname, agent.id, &state).await;

    let stored = canaries_of(&pool, schedule.id).await;
    let stored = stored.first().expect("the canary result is stored");
    assert_eq!(
        stored.canary_filename.as_ref().map(|n| n.chars().count()),
        Some(cut_to(MAX_CANARY_NONCE_CHARS))
    );
    assert_eq!(
        stored.error_message.as_ref().map(|e| e.chars().count()),
        Some(cut_to(MAX_ERROR_MESSAGE_CHARS))
    );
    assert_eq!(
        stored.archive_name, None,
        "an archive name is dropped rather than cut to some other archive's"
    );
    assert!(drain_ui(&mut ui).iter().any(|event| matches!(
        event,
        ServerToUi::CanaryVerified { error_message: Some(error), .. }
            if error.chars().count() == cut_to(MAX_ERROR_MESSAGE_CHARS)
    )));
}

/// A check and a verify of `repo_id` sent to `agent_id`'s current
/// connection.
async fn ask_check_and_verify(state: &AppState, agent_id: i64, repo_id: i64) {
    for request in [
        ServerToAgent::RunCheckNow {
            repo_id: RepoId(repo_id),
            request_id: None,
        },
        ServerToAgent::RunVerifyNow {
            repo_id: RepoId(repo_id),
            request_id: None,
        },
    ] {
        state
            .registry
            .send_to(agent_id, request)
            .await
            .expect("send the request");
    }
}

/// Whether `agent_id` still owes a check and a verify of `repo_id`.
async fn owes_check_and_verify(state: &AppState, agent_id: i64, repo_id: i64) -> [bool; 2] {
    [
        state
            .registry
            .take_awaited(agent_id, repo_id, AwaitedResult::Check)
            .await,
        state
            .registry
            .take_awaited(agent_id, repo_id, AwaitedResult::Verify)
            .await,
    ]
}

/// An agent that comes back as a new process never reports what its
/// previous process was asked for, so those results are no longer awaited.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_restarted_agent_owes_nothing_its_previous_process_was_asked(pool: PgPool) {
    let agent = socket_agent(&pool, "restarted-results-host").await;
    let (_owner, repo, _schedule) = create_agent_repo_schedule(&pool).await;
    let state = build_test_state(pool);
    let (old_tx, _old_rx) = mpsc::channel(4);
    state
        .registry
        .register(agent.id, old_tx, false, None, Some("instance-0".into()))
        .await;
    state
        .registry
        .record_instance(agent.id, Some("instance-0"))
        .await;
    ask_check_and_verify(&state, agent.id, repo.id).await;
    state.registry.unregister(agent.id).await;

    let (sink, _sent) = recording_sink();
    Box::pin(serve_agent(
        ClientIp::default(),
        sink,
        frames(vec![hello_frame("restarted-results-host", SOCKET_TOKEN)]),
        state.clone(),
    ))
    .await;

    assert_eq!(
        owes_check_and_verify(&state, agent.id, repo.id).await,
        [false, false]
    );
}

/// The same agent process reconnecting carries on with what it was asked,
/// and reports it on its new connection.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_reconnecting_agent_process_still_owes_what_it_was_asked(pool: PgPool) {
    let agent = socket_agent(&pool, "blip-results-host").await;
    let (_owner, repo, _schedule) = create_agent_repo_schedule(&pool).await;
    let state = build_test_state(pool);
    let (old_tx, _old_rx) = mpsc::channel(4);
    state
        .registry
        .register(agent.id, old_tx, false, None, Some("instance-1".into()))
        .await;
    state
        .registry
        .record_instance(agent.id, Some("instance-1"))
        .await;
    ask_check_and_verify(&state, agent.id, repo.id).await;

    let (sink, _sent) = recording_sink();
    Box::pin(serve_agent(
        ClientIp::default(),
        sink,
        frames(vec![hello_frame("blip-results-host", SOCKET_TOKEN)]),
        state.clone(),
    ))
    .await;

    assert_eq!(
        owes_check_and_verify(&state, agent.id, repo.id).await,
        [true, true]
    );
}

const CANARY_ERROR: &str = "borg extract canary exited with code 2";
const CANARY_EVENTS: &[&str] = &["backup_success", "backup_warning", "canary_failed"];

/// A failed canary check of `archive_name`, for `run_id` if the agent is new
/// enough to name it.
fn failed_canary(repo_id: i64, archive_name: &str, run_id: Option<&str>) -> String {
    wire(&AgentToServer::CanaryVerified {
        repo_id: RepoId(repo_id),
        success: false,
        nonce: "nonce-1".to_owned(),
        archive_name: archive_name.to_owned(),
        error_message: Some(CANARY_ERROR.to_owned()),
        run_id: run_id.map(str::to_owned),
    })
}

/// A finished run of `agent_id` on `repo_id` that wrote `archive_name`.
async fn finished_run(
    pool: &PgPool,
    (agent_id, repo_id, schedule_id): (i64, i64, i64),
    run_id: &str,
    status: BackupStatus,
    archive_name: &str,
    warnings: &[String],
) {
    let id = sqlx::query_scalar!(
        "INSERT INTO backup_reports (agent_id, repo_id, schedule_id, started_at, finished_at, \
         status, run_id, archive_name, warnings) VALUES ($1, $2, $3, NOW(), NOW(), $4, $5, $6, \
         $7) RETURNING id",
        agent_id,
        repo_id,
        schedule_id,
        status.to_string(),
        run_id,
        archive_name,
        warnings,
    )
    .fetch_one(pool)
    .await
    .expect("insert the run");
    assert!(id > 0);
}

async fn report_of(pool: &PgPool, schedule_id: i64, run_id: &str) -> crate::db::ReportRow {
    crate::db::list_reports_for_schedule(pool, schedule_id, 50, 0)
        .await
        .expect("list reports")
        .into_iter()
        .find(|report| report.run_id.as_deref() == Some(run_id))
        .expect("the run has a report")
}

/// A failed canary, from an agent that names the run and from one too old to,
/// turns the run it belongs to into a warning that says why, is filed under
/// that run's schedule although another one backs up to the same repository,
/// and goes out as an event of its own.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_failed_canary_marks_its_own_run_and_notifies(pool: PgPool) {
    let (agent, repo, first) = create_agent_repo_schedule(&pool).await;
    let second = add_schedule(
        &pool,
        repo.id,
        agent.id,
        ScheduleType::Backup,
        "second-backup-schedule",
    )
    .await;
    let mut statuses = Vec::new();
    for schedule_id in [first.id, second.id] {
        for named in [true, false] {
            let run_id = format!("run-{schedule_id}-{named}");
            let archive = format!("nightly-{schedule_id}-{named}");
            let ids = (agent.id, repo.id, schedule_id);
            finished_run(&pool, ids, &run_id, BackupStatus::Success, &archive, &[]).await;
            let state = build_test_state(pool.clone());
            state
                .registry
                .expect_result(agent.id, repo.id, AwaitedResult::Canary)
                .await;
            let msg = failed_canary(repo.id, &archive, named.then_some(run_id.as_str()));
            let (channel_id, deliveries) =
                deliver_agent_message_with_state(&state, &agent, &msg, CANARY_EVENTS).await;
            assert_eq!(deliveries, vec!["canary_failed".to_owned()]);
            sqlx::query!(
                "DELETE FROM notification_channels WHERE id = $1",
                channel_id
            )
            .execute(&pool)
            .await
            .expect("drop the channel");

            let report = report_of(&pool, schedule_id, &run_id).await;
            assert_eq!(report.status, shared::types::ReportStatus::Warning);
            assert_eq!(report.canary_passed, Some(false));
            let warning = shared::types::canary_failure_warning(&archive, Some(CANARY_ERROR));
            assert_eq!(report.warnings, vec![warning.clone()]);
            assert_eq!(report.error_message, Some(warning));
            statuses.push(report.status);
        }
        assert_eq!(canaries_of(&pool, schedule_id).await.len(), 2);
    }
    assert_eq!(statuses, [shared::types::ReportStatus::Warning; 4]);
}

/// The whole exchange of a current agent: its report already carries the
/// failed canary, so no success or plain warning goes out for it, and the
/// result that follows sends the one notification without repeating the
/// warning.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_failed_canary_is_told_once_for_a_run_that_only_failed_that(pool: PgPool) {
    let (agent, repo, schedule) = create_agent_repo_schedule(&pool).await;
    let _gate = crate::borg::acquire_test_binary_gate().await;
    let _borg_guard = crate::borg::override_binary_for_tests(write_fake_borg_binary().await);
    let warning = shared::types::canary_failure_warning("nightly-1", Some(CANARY_ERROR));
    expect_backup_run(&pool, agent.id, repo.id, "run-1").await;
    let mut backup: serde_json::Value = serde_json::from_str(&backup_report_message(
        agent.id,
        repo.id,
        Some(schedule.id),
        Some("run-1"),
        BackupStatus::Warning,
    ))
    .unwrap();
    for (pointer, value) in [
        ("/payload/only_canary_failed", serde_json::json!(true)),
        ("/payload/report/warnings", serde_json::json!([warning])),
        (
            "/payload/report/archive_name",
            serde_json::json!("nightly-1"),
        ),
    ] {
        *backup.pointer_mut(pointer).expect("the field is sent") = value;
    }
    let state = build_test_state(pool.clone());
    let (channel_id, deliveries) =
        deliver_agent_message_with_state(&state, &agent, &backup.to_string(), CANARY_EVENTS).await;
    assert_eq!(deliveries, Vec::<String>::new());

    let canary_state = AppState {
        task_registry: build_test_state(pool.clone()).task_registry,
        ..state
    };
    let result = failed_canary(repo.id, "nightly-1", Some("run-1"));
    handle_agent_message(&result, &agent.hostname, agent.id, &canary_state).await;
    canary_state
        .background_task_tracker
        .assert_idle(Duration::from_secs(30))
        .await;
    canary_state
        .task_registry
        .shutdown(Duration::from_secs(30))
        .await;
    let deliveries: Vec<String> = sqlx::query_scalar!(
        "SELECT event_type FROM notification_deliveries WHERE channel_id = $1",
        channel_id,
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(deliveries, vec!["canary_failed".to_owned()]);
    let report = report_of(&pool, schedule.id, "run-1").await;
    assert_eq!(report.warnings, vec![warning]);
    assert_eq!(report.canary_passed, Some(false));
}

/// A canary result naming a run that is another agent's, on another
/// repository, or still running is refused: no run changes and nothing is
/// stored or pushed.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_canary_result_for_a_foreign_run_is_refused(pool: PgPool) {
    let (agent, repo, schedule) = create_agent_repo_schedule(&pool).await;
    let other = crate::db::insert_agent(&pool, "other-canary-host", None, "hash", None, None)
        .await
        .expect("insert agent");
    let other_repo = insert_test_repo(&pool, "other-canary-repo", "/o", "u", "h").await;
    let success = BackupStatus::Success;
    let sid = schedule.id;
    finished_run(&pool, (other.id, repo.id, sid), "theirs", success, "a", &[]).await;
    let elsewhere = (agent.id, other_repo.id, sid);
    finished_run(&pool, elsewhere, "elsewhere", success, "b", &[]).await;
    expect_backup_run(&pool, agent.id, repo.id, "running").await;
    let state = build_test_state(pool.clone());
    let mut ui = state.ui_broadcast.subscribe();

    for run_id in ["theirs", "elsewhere", "running", "unknown"] {
        state
            .registry
            .expect_result(agent.id, repo.id, AwaitedResult::Canary)
            .await;
        let logs = logs_of(&state, &agent, &failed_canary(repo.id, "a", Some(run_id))).await;
        assert!(logs.contains("kind=canary"), "{run_id}: {logs}");
        assert!(!logs.contains(CANARY_ERROR), "{run_id}: {logs}");
    }

    assert!(canaries_of(&pool, sid).await.is_empty());
    assert!(drain_ui(&mut ui).is_empty());
    for run_id in ["theirs", "elsewhere"] {
        let report = report_of(&pool, sid, run_id).await;
        assert_eq!(report.status, shared::types::ReportStatus::Success);
        assert_eq!(report.canary_passed, None);
    }
}

/// A passed canary is noted on its run and changes nothing else; a failed one
/// joins the warnings a run already had, and never softens a failed run.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_canary_result_keeps_what_its_run_already_said(pool: PgPool) {
    let (agent, repo, schedule) = create_agent_repo_schedule(&pool).await;
    let ids = (agent.id, repo.id, schedule.id);
    let had = ["file changed".to_owned()];
    let expected = [
        (BackupStatus::Success, None, vec!["file changed"]),
        (
            BackupStatus::Warning,
            Some("bad canary"),
            vec!["bad canary", "file changed"],
        ),
        (
            BackupStatus::Failed,
            Some("bad canary"),
            vec!["bad canary", "file changed"],
        ),
    ];
    for (status, failure, warnings) in expected {
        let run_id = status.to_string();
        finished_run(&pool, ids, &run_id, status, &run_id, &had).await;
        let outcome = crate::db::CanaryOutcome {
            agent_id: agent.id,
            repo_id: repo.id,
            run_id: Some(&run_id),
            archive_name: None,
            failure,
        };
        crate::db::record_canary_on_run(&pool, &outcome)
            .await
            .expect("record the canary")
            .expect("the run is found");
        let report = report_of(&pool, schedule.id, &run_id).await;
        assert_eq!(report.status.to_string(), status.to_string());
        assert_eq!(report.warnings, warnings);
        assert_eq!(report.canary_passed, Some(failure.is_none()));
    }
}

/// A failed canary is told even when its run cannot be read from the
/// database, or when the run belongs to no schedule to file the result under.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_failed_canary_is_told_without_a_run_or_a_schedule(pool: PgPool) {
    let (agent, repo, schedule) = create_agent_repo_schedule(&pool).await;
    let ids = (agent.id, repo.id, schedule.id);
    finished_run(&pool, ids, "manual", BackupStatus::Success, "manual-1", &[]).await;
    sqlx::query!("UPDATE backup_reports SET schedule_id = NULL WHERE run_id = 'manual'")
        .execute(&pool)
        .await
        .expect("make it a run of no schedule");

    let msg = failed_canary(repo.id, "manual-1", Some("manual"));
    for unreadable in [false, true] {
        if unreadable {
            hide_table(&pool, Hidden::BackupReports).await;
        }
        let state = build_test_state(pool.clone());
        state
            .registry
            .expect_result(agent.id, repo.id, AwaitedResult::Canary)
            .await;
        let ((channel_id, deliveries), logs) = crate::test_support::formatted_logs_while(Box::pin(
            deliver_agent_message_with_state(&state, &agent, &msg, CANARY_EVENTS),
        ))
        .await;
        assert_eq!(deliveries, vec!["canary_failed".to_owned()]);
        assert_eq!(
            logs.contains("failed to record canary result on its run"),
            unreadable
        );
        let stored = canaries_of(&pool, schedule.id).await.len();
        assert_eq!(
            stored,
            usize::from(unreadable),
            "filed by the schedule guess only"
        );
        sqlx::query!(
            "DELETE FROM notification_channels WHERE id = $1",
            channel_id
        )
        .execute(&pool)
        .await
        .expect("drop the channel");
    }
}
