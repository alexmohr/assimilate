// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Checks and verifies the server waits on, and results it refuses while a
//! job waits for them.

use shared::protocol::RepoOpKind;

use super::*;
use crate::{
    db::{PendingRun, PendingTrigger},
    job_queue::{JobAgent, JobRepo, JobSpec, JobTicket},
};

const RUN: &str = "run-open";

/// A job of `kind` that holds the repository and waits for its agent.
async fn running_job(
    state: &AppState,
    agent: &crate::db::AgentRow,
    repo_id: i64,
    kind: RepoOpKind,
) -> (JobTicket, tokio::sync::OwnedMutexGuard<()>) {
    let spec = JobSpec {
        kind,
        origin: shared::job_queue::JobOrigin::Schedule,
        repo: JobRepo::load(&state.pool, repo_id).await,
        agent: Some(JobAgent {
            id: agent.id,
            hostname: agent.hostname.clone(),
        }),
        schedule_id: None,
        run_id: Some(RUN.to_owned()),
        due_at: Timestamp::now(),
    };
    let ticket = state
        .repo_lock
        .jobs()
        .admit(&state.pool, spec)
        .await
        .expect("nothing else waits");
    let Ok(guard) = ticket.lock_repository(&state.pool, &state.repo_lock).await else {
        panic!("the repository is free");
    };
    (ticket, guard)
}

fn verify_completed(repo_id: i64, success: bool) -> String {
    wire(&AgentToServer::VerifyCompleted {
        repo_id: RepoId(repo_id),
        success,
        duration_secs: 9,
        error_message: (!success).then(|| "archive data mismatch".to_owned()),
        files_verified: 12,
    })
}

async fn insert_run(
    pool: &PgPool,
    agent_id: i64,
    schedule: &crate::db::ScheduleRow,
    trigger: PendingTrigger,
) {
    let run = PendingRun {
        agent_id,
        repo_id: schedule.repo_id.expect("the schedule has a repository"),
        schedule_id: Some(schedule.id),
        run_id: RUN,
        triggered_at: Timestamp::now(),
    };
    crate::db::insert_pending_run(pool, ScheduleType::Check, run, trigger)
        .await
        .expect("record the run");
}

/// How many checks and verifies are open.
async fn open_runs(pool: &PgPool) -> i64 {
    sqlx::query_scalar!("SELECT COUNT(*) AS \"count!\" FROM open_check_runs")
        .fetch_one(pool)
        .await
        .unwrap()
}

/// The report of a run can be missing, because the database refused it when
/// the run was queued. Its result is not stored then, but the repository is
/// not kept from everyone else either.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_refused_backup_result_ends_the_job_that_waits_for_it(pool: PgPool) {
    let (agent, repo, schedule) = create_agent_repo_schedule(&pool).await;
    let state = build_test_state(pool.clone());
    let _running = running_job(&state, &agent, repo.id, RepoOpKind::AgentBackup).await;
    let mut outcomes = state.completion_bus.subscribe();
    let report = |run_id, status| {
        backup_report_message(agent.id, repo.id, Some(schedule.id), run_id, status)
    };

    // Neither names the job that runs, so neither ends it.
    for run_id in [None, Some("run-other")] {
        let msg = report(run_id, BackupStatus::Success);
        handle_agent_message(&msg, &agent.hostname, agent.id, &state).await;
        assert!(outcomes.try_recv().is_err(), "{run_id:?}");
    }
    for (status, success) in [(BackupStatus::Success, true), (BackupStatus::Failed, false)] {
        let msg = report(Some(RUN), status);
        let handled = handle_agent_message(&msg, &agent.hostname, agent.id, &state);
        let ((), logs) = crate::test_support::formatted_logs_while(handled).await;
        let line = logs
            .lines()
            .find(|line| line.contains("the refused result is of the job running now"))
            .expect("the end of the job is logged");
        assert!(line.contains(RUN), "{line}");
        let outcome = outcomes.try_recv().expect("the wait ends");
        assert_eq!(outcome.run_id.as_deref(), Some(RUN));
        assert_eq!((outcome.repo_id, outcome.success), (repo.id, success));
    }
    assert_eq!(reports_of(&pool, agent.id).await.len(), 0);
}

/// An agent taken off the repository while it checks it has its result
/// refused, and the job still ends.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_refused_check_or_verify_result_ends_the_job_that_waits_for_it(pool: PgPool) {
    let (_, repo, _) = create_agent_repo_schedule(&pool).await;
    let agent = crate::db::insert_agent(&pool, "taken-off", None, "hash", None, None)
        .await
        .expect("insert agent");
    let state = build_test_state(pool);
    let mut outcomes = state.completion_bus.subscribe();

    for (kind, schedule_type, msg) in [
        (
            RepoOpKind::AgentCheck,
            ScheduleType::Check,
            check_completed(repo.id, true),
        ),
        (
            RepoOpKind::AgentVerify,
            ScheduleType::Verify,
            verify_completed(repo.id, true),
        ),
    ] {
        let _running = running_job(&state, &agent, repo.id, kind).await;
        handle_agent_message(&msg, &agent.hostname, agent.id, &state).await;
        assert_eq!(
            outcomes.try_recv().map(|outcome| outcome.kind),
            Ok(schedule_type)
        );
    }
}

/// A check started with "Run now" for an agent that is away runs as the check
/// it is once the agent is back, and only once.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_check_asked_for_while_the_agent_was_away_runs_as_a_check(pool: PgPool) {
    let (agent, repo, _) = create_agent_repo_schedule(&pool).await;
    crate::db::update_repo_ssh_host_key(&pool, repo.id, "ssh-ed25519 AAAATEST")
        .await
        .expect("pin host key");
    let check = add_schedule(&pool, repo.id, agent.id, ScheduleType::Check, "check").await;
    insert_run(&pool, agent.id, &check, PendingTrigger::Manual).await;
    assert_eq!(reports_of(&pool, agent.id).await.len(), 0, "no backup");
    let state = build_test_state(pool.clone());
    let jobs = state.repo_lock.jobs();
    let busy = crate::test_support::take_the_only_turn(&pool, jobs).await;
    let (tx, mut rx) = mpsc::channel(32);
    state
        .registry
        .register(agent.id, tx, false, None, None)
        .await;

    let (mut sink, sent) = recording_sink();
    send_reconnect_catchup(&state, &mut sink, &agent.hostname, agent.id, None).await;
    while jobs.runs_of(agent.id).is_empty() {
        tokio::task::yield_now().await;
    }
    // Connecting again finds it in the queue already.
    send_reconnect_catchup(&state, &mut sink, &agent.hostname, agent.id, None).await;
    assert_eq!(jobs.runs_of(agent.id), [(RUN.to_owned(), repo.id)]);
    drop(busy);
    let mut started = Vec::new();
    timeout(Duration::from_secs(10), async {
        while started.is_empty() {
            match rx.recv().await.expect("the agent stays connected") {
                ServerToAgent::ConfigUpdate(_) => {}
                message => started.push(message),
            }
        }
    })
    .await
    .expect("the check is sent");
    let result = check_completed(repo.id, true);
    handle_agent_message(&result, &agent.hostname, agent.id, &state).await;
    state
        .background_task_tracker
        .assert_idle(Duration::from_secs(10))
        .await;
    send_reconnect_catchup(&state, &mut sink, &agent.hostname, agent.id, None).await;
    started.extend(std::iter::from_fn(|| rx.try_recv().ok()));

    started.retain(|message| !matches!(message, ServerToAgent::ConfigUpdate(_)));
    assert!(
        matches!(started.as_slice(), [ServerToAgent::RunCheckNow { .. }]),
        "{started:?}"
    );
    let backup = |m: &ServerToAgent| matches!(m, ServerToAgent::RunBackupNow { .. });
    assert!(!sent_messages(&sent).iter().any(backup));
    assert_eq!(open_runs(&pool).await, 0, "its result is in");
}

/// What the scheduler queued itself is not sent on reconnect: whether it runs
/// then is up to the catch-up.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_scheduled_check_the_agent_missed_is_not_sent_on_reconnect(pool: PgPool) {
    let (agent, repo, _) = create_agent_repo_schedule(&pool).await;
    let check = add_schedule(&pool, repo.id, agent.id, ScheduleType::Check, "check").await;
    insert_run(&pool, agent.id, &check, PendingTrigger::Automatic).await;

    let queued = crate::open_checks::queued_for_agent(&pool, agent.id).await;
    assert_eq!(queued, []);
}

/// Channels that follow failed checks hear of a failed verify too, and are
/// told which it was. The same goes for those that passed.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_verify_result_is_notified_under_the_rules_for_checks(pool: PgPool) {
    let (agent, repo, _) = create_agent_repo_schedule(&pool).await;
    add_schedule(
        &pool,
        repo.id,
        agent.id,
        ScheduleType::Verify,
        "weekly verify",
    )
    .await;

    for (success, event_type, label, error) in [
        (
            false,
            "check_failed",
            "Verify failed",
            Some(
                "verify of the newest archive of 'test-handler-host' in 'handler-test-repo' \
                 failed: archive data mismatch",
            ),
        ),
        (true, "check_success", "Verify succeeded", None),
    ] {
        let state = build_test_state(pool.clone());
        state
            .registry
            .expect_result(agent.id, repo.id, AwaitedResult::Verify)
            .await;
        let (channel_id, deliveries) = deliver_agent_message_with_state(
            &state,
            &agent,
            &verify_completed(repo.id, success),
            &["check_success", "check_failed"],
        )
        .await;

        assert_eq!(deliveries, vec![event_type.to_owned()]);
        let payload = sqlx::query_scalar!(
            r#"SELECT payload AS "payload!" FROM notification_deliveries WHERE channel_id = $1"#,
            channel_id,
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let field = |name| payload.get(name).and_then(serde_json::Value::as_str);
        assert_eq!(field("schedule_name"), Some("weekly verify"));
        assert_eq!(field("error_message"), error);
        assert_eq!(crate::notifications::payload_label(&payload), label);
        assert_eq!(
            crate::notifications::email::build_email_subject(&payload),
            format!("{label}: test-handler-host / handler-test-repo")
        );
        assert!(crate::notifications::build_push_title(&payload).contains(label));
    }
}
