// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Two agents that share a repository, and even a hostname: what one reports
//! must never be put down to the other, nor take down its running backup
//! (#792).

use shared::protocol::RepoOpKind;

use super::*;

/// Two agents of one name, in different domains, that both back up into one
/// repository.
struct Twins {
    first: crate::db::AgentRow,
    second: crate::db::AgentRow,
    repo_id: i64,
}

async fn twins(pool: &PgPool) -> Twins {
    let (first, repo, _schedule) = create_agent_repo_schedule(pool).await;
    let second = crate::db::insert_agent(
        pool,
        &first.hostname,
        None,
        "hash",
        None,
        Some("two.example"),
    )
    .await
    .expect("insert agent");
    add_schedule(
        pool,
        repo.id,
        second.id,
        ScheduleType::Backup,
        "second-nightly",
    )
    .await;
    Twins {
        first,
        second,
        repo_id: repo.id,
    }
}

async fn start_backup(state: &AppState, agent: &crate::db::AgentRow, repo_id: i64) {
    let run_id = run_id_of(agent);
    expect_backup_run(&state.pool, agent.id, repo_id, &run_id).await;
    let started = wire(&AgentToServer::BackupStarted {
        repo_id: RepoId(repo_id),
        schedule_id: None,
        started_at: Timestamp::now(),
        borg_command: Some("borg create ::shared /home".into()),
        run_id: Some(run_id),
    });
    handle_agent_message(&started, &agent.hostname, agent.id, state).await;
}

fn run_id_of(agent: &crate::db::AgentRow) -> String {
    format!("run-of-{}", agent.id)
}

/// The agents whose backup the UI is shown as running.
fn active_agents(state: &AppState) -> Vec<i64> {
    let mut ids: Vec<i64> = state
        .ui_broadcast
        .current_active_backups()
        .iter()
        .map(|backup| backup.agent_id)
        .collect();
    ids.sort_unstable();
    ids
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_pong_is_no_sign_of_life_of_a_same_named_agent(pool: PgPool) {
    let Twins { first, second, .. } = twins(&pool).await;
    let state = build_test_state(pool.clone());

    let pong = wire(&AgentToServer::Pong);
    handle_agent_message(&pong, &first.hostname, first.id, &state).await;

    let last_seen = |id| {
        let pool = pool.clone();
        async move {
            crate::db::get_agent_by_id(&pool, id)
                .await
                .expect("get agent")
                .last_seen_at
        }
    };
    assert!(last_seen(first.id).await.is_some());
    assert_eq!(last_seen(second.id).await, None);
}

/// A second agent's backup starting, then finishing or being cancelled,
/// leaves the first one's tracked operation and progress card in place.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_backup_leaves_another_agents_running_backup_alone(pool: PgPool) {
    let Twins {
        first,
        second,
        repo_id,
    } = twins(&pool).await;
    let _gate = crate::borg::acquire_test_binary_gate().await;
    let _borg_guard = crate::borg::override_binary_for_tests(write_fake_borg_binary().await);
    let state = build_test_state(pool);
    start_backup(&state, &first, repo_id).await;
    let running = state.repo_op_tracker.get(repo_id).await.expect("tracked");

    let completed = backup_report_message(
        second.id,
        repo_id,
        None,
        Some(&run_id_of(&second)),
        BackupStatus::Success,
    );
    let cancelled = wire(&AgentToServer::BackupCancelled {
        repo_id: RepoId(repo_id),
    });
    for ended in [cancelled, completed] {
        sqlx::query!("DELETE FROM backup_reports WHERE agent_id = $1", second.id)
            .execute(&state.pool)
            .await
            .expect("forget the earlier run");
        start_backup(&state, &second, repo_id).await;
        assert_eq!(active_agents(&state), [first.id, second.id]);
        assert!(state.repo_op_tracker.agent_is_busy(second.id).await);
        let mut ui = state.ui_broadcast.subscribe();

        handle_agent_message(&ended, &second.hostname, second.id, &state).await;

        assert_eq!(active_agents(&state), [first.id]);
        assert!(!state.repo_op_tracker.agent_is_busy(second.id).await);
        assert!(state.repo_op_tracker.agent_is_busy(first.id).await);
        let still = state.repo_op_tracker.get(repo_id).await.expect("tracked");
        assert_eq!(still.started_at, running.started_at);
        assert!(drain_ui(&mut ui).iter().any(|event| matches!(
            event,
            ServerToUi::RepoOpChanged { op: Some(op), .. } if op.started_at == running.started_at
        )));
    }
    state
        .background_task_tracker
        .assert_idle(Duration::from_secs(30))
        .await;
}

/// An operation of the server's own outlives a backup that an agent starts
/// and finishes meanwhile.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_backup_leaves_a_server_operation_alone(pool: PgPool) {
    let Twins { first, repo_id, .. } = twins(&pool).await;
    let _gate = crate::borg::acquire_test_binary_gate().await;
    let _borg_guard = crate::borg::override_binary_for_tests(write_fake_borg_binary().await);
    let state = build_test_state(pool);
    let tracker = &state.repo_op_tracker;
    tracker
        .set(repo_id, RepoOpKind::ServerSync, "server".to_owned(), None)
        .await;
    let kind = || async { tracker.get(repo_id).await.map(|op| op.kind) };

    start_backup(&state, &first, repo_id).await;
    assert_eq!(kind().await, Some(RepoOpKind::ServerSync));

    let completed = backup_report_message(
        first.id,
        repo_id,
        None,
        Some(&run_id_of(&first)),
        BackupStatus::Success,
    );
    handle_agent_message(&completed, &first.hostname, first.id, &state).await;
    assert_eq!(kind().await, Some(RepoOpKind::ServerSync));
    state
        .background_task_tracker
        .assert_idle(Duration::from_secs(30))
        .await;
}
