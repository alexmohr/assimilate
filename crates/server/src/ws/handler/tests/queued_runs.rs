// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Runs a person asked for while the agent was away, once jobs are limited:
//! they go through the job queue instead of straight to the agent.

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
