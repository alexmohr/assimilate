// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Runs a person asked for while the agent was away: they go through the job
//! queue instead of straight to the agent.

use futures_util::FutureExt as _;

use super::*;
use crate::test_support::take_the_only_turn;

/// The runs the queue holds, by run id.
fn queued(state: &AppState) -> Vec<Option<String>> {
    state
        .repo_lock
        .jobs()
        .list()
        .into_iter()
        .map(|job| job.spec.run_id)
        .collect()
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_pending_run_waits_its_turn_on_reconnect_and_is_queued_once(pool: PgPool) {
    let (agent, repo, schedule) = create_agent_repo_schedule(&pool).await;
    crate::db::update_repo_ssh_host_key(&pool, repo.id, "ssh-ed25519 AAAATEST")
        .await
        .expect("pin host key");
    let state = build_test_state(pool.clone());
    let running = take_the_only_turn(&pool, state.repo_lock.jobs()).await;
    crate::db::insert_backup_pending(
        &pool,
        agent.id,
        repo.id,
        Some(schedule.id),
        "run-manual",
        Timestamp::now(),
    )
    .await
    .expect("queue run");
    let (tx, mut rx) = mpsc::channel(32);
    state
        .registry
        .register(agent.id, tx, false, None, None)
        .await;

    let (mut sink, sent) = recording_sink();
    send_reconnect_catchup(&state, &mut sink, &agent.hostname, agent.id, None).await;
    while queued(&state).len() < 2 {
        tokio::task::yield_now().await;
    }
    // Connecting again finds it in the queue already.
    send_reconnect_catchup(&state, &mut sink, &agent.hostname, agent.id, None).await;

    assert_eq!(queued(&state), [None, Some("run-manual".to_owned())]);
    let starts = |m: &ServerToAgent| matches!(m, ServerToAgent::RunBackupNow { .. });
    assert!(!sent_messages(&sent).iter().any(starts));

    drop(running);
    let started = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let message = rx.recv().await.expect("the agent stays connected");
            if starts(&message) {
                break message;
            }
        }
    })
    .await
    .expect("it runs once it has its turn");
    assert!(matches!(
        started,
        ServerToAgent::RunBackupNow { run_id: Some(id), .. } if id == "run-manual"
    ));
}

/// The schedule can go between looking for pending runs and queueing one.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_pending_run_whose_schedule_is_gone_is_not_queued(pool: PgPool) {
    let state = build_test_state(pool);
    let target = crate::db::ScheduleRunTarget {
        agent_id: 1,
        hostname: "gone".to_owned(),
    };

    let ((), logs) = crate::test_support::formatted_logs_while(
        super::super::connection::queue_pending_run(&state, target, 1, 404, "run-gone".to_owned()),
    )
    .await;

    assert!(
        logs.contains("failed to load the schedule of a pending run"),
        "{logs}"
    );
    assert_eq!(queued(&state).len(), 0);
}

/// Two connections in quick succession can both find a run pending. The one
/// that comes second must not run it again.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_pending_run_two_connections_found_runs_once(pool: PgPool) {
    let (agent, repo, schedule) = create_agent_repo_schedule(&pool).await;
    crate::db::update_repo_ssh_host_key(&pool, repo.id, "ssh-ed25519 AAAATEST")
        .await
        .expect("pin host key");
    let state = build_test_state(pool.clone());
    let running = take_the_only_turn(&pool, state.repo_lock.jobs()).await;
    let now = Timestamp::now();
    crate::db::insert_backup_pending(
        &pool,
        agent.id,
        repo.id,
        Some(schedule.id),
        "run-twice",
        now,
    )
    .await
    .expect("queue run");
    let (tx, mut rx) = mpsc::channel(32);
    state
        .registry
        .register(agent.id, tx, false, None, None)
        .await;
    let hand_over = || {
        let target = crate::db::ScheduleRunTarget {
            agent_id: agent.id,
            hostname: agent.hostname.clone(),
        };
        let run_id = "run-twice".to_owned();
        super::super::connection::queue_pending_run(&state, target, repo.id, schedule.id, run_id)
    };

    hand_over().await;
    hand_over().await;
    while queued(&state).len() < 2 {
        tokio::task::yield_now().await;
    }
    drop(running);
    let mut next_start = async || loop {
        let message = rx.recv().await.expect("the agent stays connected");
        if let ServerToAgent::RunBackupNow { run_id, .. } = message {
            break run_id;
        }
    };
    let started = tokio::time::timeout(Duration::from_secs(10), next_start())
        .await
        .expect("it runs once it has its turn");
    assert_eq!(started.as_deref(), Some("run-twice"));
    let run_id = Some("run-twice");
    crate::db::insert_backup_started(&pool, agent.id, repo.id, None, now, None, run_id)
        .await
        .expect("start run");
    // Another arrives while it runs, still going by what it read before.
    hand_over().await;
    state
        .completion_bus
        .publish(crate::ws::completion_bus::OperationOutcome {
            agent_id: agent.id,
            repo_id: repo.id,
            kind: shared::types::ScheduleType::Backup,
            run_id: run_id.map(str::to_owned),
            success: true,
        });

    state
        .background_task_tracker
        .assert_idle(Duration::from_secs(10))
        .await;
    assert_eq!(queued(&state).len(), 0);
    let again = next_start().now_or_never();
    assert_eq!(again, None, "it has run already");
}

/// Registers `agent_id` as connected and returns what it is sent.
pub(super) async fn connect(state: &AppState, agent_id: i64) -> mpsc::Receiver<ServerToAgent> {
    let (tx, rx) = mpsc::channel(32);
    state
        .registry
        .register(agent_id, tx, false, None, None)
        .await;
    rx
}

/// The run id of the next backup the agent behind `rx` is told to start.
pub(super) async fn next_backup(rx: &mut mpsc::Receiver<ServerToAgent>) -> Option<String> {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let message = rx.recv().await.expect("the agent stays connected");
            if let ServerToAgent::RunBackupNow { run_id, .. } = message {
                break run_id;
            }
        }
    })
    .await
    .expect("the backup is sent")
}

pub(super) fn is_backup(message: &ServerToAgent) -> bool {
    matches!(message, ServerToAgent::RunBackupNow { .. })
}

/// Whether the agent behind `rx` was told to start a backup since.
pub(super) fn has_backup(rx: &mut mpsc::Receiver<ServerToAgent>) -> bool {
    std::iter::from_fn(|| rx.try_recv().ok()).any(|message| is_backup(&message))
}

/// What the agent's reports do to a backup: it starts, and it ends.
pub(super) async fn run_to_its_end(
    pool: &PgPool,
    state: &AppState,
    agent_id: i64,
    repo_id: i64,
    run: &str,
) {
    let now = Timestamp::now();
    crate::db::insert_backup_started(pool, agent_id, repo_id, None, now, None, Some(run))
        .await
        .expect("start run");
    state
        .completion_bus
        .publish(crate::ws::completion_bus::OperationOutcome {
            agent_id,
            repo_id,
            kind: ScheduleType::Backup,
            run_id: Some(run.to_owned()),
            success: true,
        });
}

/// "Run now" on two hosts that share a repository goes to one after the other.
/// The second one connecting again while the first still backs up must not
/// start its backup beside that one, nor a second time afterwards (#1072).
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_host_that_reconnects_waits_for_the_one_before_it(pool: PgPool) {
    let (first, repo, schedule) = create_agent_repo_schedule(&pool).await;
    crate::db::update_repo_ssh_host_key(&pool, repo.id, "ssh-ed25519 AAAATEST")
        .await
        .expect("pin host key");
    let second = crate::db::insert_agent(&pool, "second-host", None, "hash-2", None, None)
        .await
        .expect("insert agent");
    crate::db::insert_schedule_targets(&pool, schedule.id, &[(second.id, 1)])
        .await
        .expect("add target");

    for (run, limit) in [("run-unlimited", 0), ("run-limited", 5)] {
        crate::settings::MaxJobs::try_from(limit)
            .expect("within the limit's range")
            .store(&pool)
            .await
            .expect("store the job limit");
        let state = build_test_state(pool.clone());
        let mut to_first = connect(&state, first.id).await;
        let mut to_second = connect(&state, second.id).await;
        for agent in [&first, &second] {
            let now = Timestamp::now();
            crate::db::insert_backup_pending(&pool, agent.id, repo.id, Some(schedule.id), run, now)
                .await
                .expect("queue run");
        }
        let targets = [&first, &second].map(|agent| crate::db::ScheduleRunTarget {
            agent_id: agent.id,
            hostname: agent.hostname.clone(),
        });
        let request = crate::run_dispatch::RunRequest {
            repo_ids: vec![RepoId(repo.id)],
            schedule_type: ScheduleType::Backup,
            schedule_id: schedule.id,
            cron_expression: schedule.cron_expression.clone(),
            now: Timestamp::now(),
            run_id: run.to_owned(),
            origin: crate::run_dispatch::RunOrigin::Manual,
        };
        let dispatch =
            crate::run_dispatch::run_targets_sequential(state.clone(), targets.into(), request);
        state.background_task_tracker.spawn_tracked(dispatch);
        assert_eq!(next_backup(&mut to_first).await.as_deref(), Some(run));

        let (mut sink, sent) = recording_sink();
        send_reconnect_catchup(&state, &mut sink, &second.hostname, second.id, None).await;

        assert!(!sent_messages(&sent).iter().any(is_backup), "{run}");
        assert_eq!(
            queued(&state),
            [Some(run.to_owned())],
            "only the first host's backup is in the queue"
        );
        assert!(!has_backup(&mut to_second), "{run}");

        run_to_its_end(&pool, &state, first.id, repo.id, run).await;
        assert_eq!(next_backup(&mut to_second).await.as_deref(), Some(run));
        run_to_its_end(&pool, &state, second.id, repo.id, run).await;
        state
            .background_task_tracker
            .assert_idle(Duration::from_secs(10))
            .await;
        assert!(!has_backup(&mut to_first) && !has_backup(&mut to_second));
        assert_eq!(state.repo_lock.jobs().unsent_runs(second.id), []);
    }
}

/// After a restart the server's queue is empty, and nothing but the reports
/// knows of the runs that waited. They start on reconnect, one after the
/// other, also one from before runs had an id.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn runs_left_by_a_restart_start_on_reconnect(pool: PgPool) {
    let (agent, repo, schedule) = create_agent_repo_schedule(&pool).await;
    crate::db::update_repo_ssh_host_key(&pool, repo.id, "ssh-ed25519 AAAATEST")
        .await
        .expect("pin host key");
    sqlx::query!(
        "INSERT INTO backup_reports (agent_id, repo_id, schedule_id, started_at, finished_at, \
         status) VALUES ($1, $2, $3, now(), now(), 'pending')",
        agent.id,
        repo.id,
        schedule.id
    )
    .execute(&pool)
    .await
    .expect("insert pending run");
    let state = build_test_state(pool.clone());
    let mut to_agent = connect(&state, agent.id).await;

    let (mut sink, sent) = recording_sink();
    send_reconnect_catchup(&state, &mut sink, &agent.hostname, agent.id, None).await;

    let run = next_backup(&mut to_agent).await.expect("it has an id now");
    assert!(
        !sent_messages(&sent)
            .iter()
            .any(|m| matches!(m, ServerToAgent::RunBackupNow { .. }))
    );
    assert_eq!(queued(&state), [Some(run.clone())]);
    assert!(
        state.repo_lock.try_acquire(repo.id).await.is_none(),
        "it holds the repository"
    );
    run_to_its_end(&pool, &state, agent.id, repo.id, &run).await;
    state
        .background_task_tracker
        .assert_idle(Duration::from_secs(10))
        .await;
}
