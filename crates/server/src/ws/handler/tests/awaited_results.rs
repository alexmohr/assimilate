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
