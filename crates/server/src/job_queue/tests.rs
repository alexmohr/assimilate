// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use std::time::Duration;

use futures_util::FutureExt as _;
use shared::types::ReportStatus;

use super::*;
use crate::test_support::{
    allow_one_job, build_test_state, insert_agent_schedule, insert_test_repo,
};

const ONE_AT_A_TIME: JobLimits = JobLimits {
    overall: Some(1),
    per_repo_host: None,
    per_agent: None,
};

fn queue(limits: JobLimits) -> JobQueue {
    let queue = JobQueue::default();
    queue.set_limits(limits);
    queue
}

/// A backup of schedule, repository and agent `n`.
fn backup(n: i64) -> JobSpec {
    JobSpec {
        kind: RepoOpKind::AgentBackup,
        origin: JobOrigin::Schedule,
        repo: JobRepo {
            id: n,
            name: format!("repo-{n}"),
            host: Some((1, "storage.local".to_owned())),
        },
        agent: Some(JobAgent {
            id: n,
            hostname: format!("host-{n}"),
        }),
        schedule_id: Some(n),
        run_id: Some(format!("run-{n}")),
        due_at: Timestamp::from_unix_secs(1_760_000_000i64.saturating_add(n)).unwrap(),
    }
}

/// Whether the job has its turn, without waiting for it.
fn has_turn(ticket: &JobTicket) -> bool {
    ticket.turn().now_or_never() == Some(Ok(()))
}

async fn within<F: Future>(work: F) -> F::Output {
    tokio::time::timeout(Duration::from_secs(10), work)
        .await
        .expect("it must not wait")
}

#[test]
fn without_limits_every_job_has_its_turn_at_once() {
    let queue = JobQueue::default();
    let tickets: Vec<_> = (0..20).map(|_| queue.join(backup(1))).collect();

    assert!(tickets.iter().flatten().all(has_turn));
    assert_eq!(tickets.iter().flatten().count(), 20);
}

#[test]
fn a_finished_job_makes_room_for_the_next_one() {
    let queue = queue(ONE_AT_A_TIME);
    let first = queue.join(backup(3)).unwrap();
    let late = queue.join(backup(2)).unwrap();
    let early = queue.join(backup(1)).unwrap();
    assert!(has_turn(&first));
    assert!(!has_turn(&late) && !has_turn(&early));

    drop(first);
    assert!(has_turn(&early), "the one due first goes first");
    assert!(!has_turn(&late));

    drop(early);
    assert!(has_turn(&late));
}

#[test]
fn the_list_shows_what_runs_and_then_what_waits_in_order() {
    let queue = queue(ONE_AT_A_TIME);
    let _first = queue.join(backup(3)).unwrap();
    let _late = queue.join(backup(2)).unwrap();
    let _early = queue.join(backup(1)).unwrap();

    let shown: Vec<_> = queue
        .list()
        .into_iter()
        .map(|job| (job.spec.repo.id, job.state, job.waiting_for))
        .collect();

    let for_a_turn = vec![JobWaitReason::OverallLimit];
    assert_eq!(
        shown,
        [
            (3, JobState::Starting, vec![]),
            (1, JobState::Waiting, for_a_turn.clone()),
            (2, JobState::Waiting, for_a_turn),
        ]
    );
}

#[tokio::test]
async fn raising_a_limit_lets_waiting_jobs_start() {
    let queue = queue(ONE_AT_A_TIME);
    let _first = queue.join(backup(1)).unwrap();
    let second = queue.join(backup(2)).unwrap();
    assert!(!has_turn(&second));

    let waiting = tokio::spawn(async move { second.turn().await });
    queue.set_limits(JobLimits::default());

    assert_eq!(within(waiting).await.unwrap(), Ok(()));
}

#[test]
fn lowering_a_limit_stops_nothing_that_has_its_turn() {
    let queue = queue(JobLimits::default());
    let tickets = [1, 2].map(|n| queue.join(backup(n)).unwrap());

    queue.set_limits(ONE_AT_A_TIME);

    assert!(tickets.iter().all(has_turn));
    let next = queue.join(backup(3)).unwrap();
    assert!(!has_turn(&next));
}

#[test]
fn a_scheduled_job_does_not_stack_behind_itself() {
    let queue = queue(ONE_AT_A_TIME);
    let first = queue.join(backup(1)).unwrap();
    let again = queue.join(backup(1)).unwrap();
    assert!(!has_turn(&again), "behind the one that has its turn");

    let refused = queue.join(backup(1)).err();
    assert_eq!(refused, Some(NotAdmitted::AlreadyWaiting));

    let asked_for = JobSpec {
        origin: JobOrigin::Manual,
        ..backup(1)
    };
    assert!(queue.join(asked_for).is_ok(), "a person may ask for it");
    let elsewhere = JobSpec {
        repo: backup(2).repo,
        ..backup(1)
    };
    assert!(queue.join(elsewhere).is_ok(), "another target of it");
    drop(first);
}

#[tokio::test]
async fn a_withdrawn_job_hears_of_it_and_leaves_the_queue() {
    let queue = queue(ONE_AT_A_TIME);
    let first = queue.join(backup(1)).unwrap();
    let second = queue.join(backup(2)).unwrap();
    let id = second.id;

    let waiting = tokio::spawn(async move { second.turn().await });
    tokio::task::yield_now().await;
    assert_eq!(queue.withdraw(id), Withdrawal::Withdrawn);

    assert_eq!(within(waiting).await.unwrap(), Err(NotAdmitted::Withdrawn));
    assert_eq!(queue.withdraw(id), Withdrawal::Unknown);
    assert_eq!(queue.list().len(), 1);
    assert!(has_turn(&first));
}

#[test]
fn jobs_are_withdrawn_by_target_and_by_schedule() {
    let queue = queue(ONE_AT_A_TIME);
    let _tickets = [1, 2, 3].map(|n| queue.join(backup(n)).unwrap());

    assert_eq!(
        queue.withdraw_for_target(2, 3, CancelScope::Backup),
        0,
        "another repository"
    );
    assert_eq!(queue.withdraw_for_target(2, 2, CancelScope::Backup), 1);
    assert_eq!(queue.withdraw_for_schedule(3), 1);

    let left: Vec<_> = queue.list().iter().map(|job| job.spec.repo.id).collect();
    assert_eq!(left, [1]);
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_job_waits_for_its_repository_and_runs_once_it_is_free(pool: PgPool) {
    let repo_lock = RepoLock::default();
    let queue = repo_lock.jobs().clone();
    queue.set_limits(ONE_AT_A_TIME);
    let ticket = queue.join(backup(1)).unwrap();
    let held = repo_lock.acquire(1).await;

    let (locked, ()) = tokio::join!(ticket.lock_repository(&pool, &repo_lock), async {
        while repo_lock.queued(1).await == 0 {
            tokio::task::yield_now().await;
        }
        let job = queue.list().remove(0);
        assert_eq!(job.state, JobState::Waiting);
        assert_eq!(job.waiting_for, [JobWaitReason::Repository]);
        let (by_reason, oldest) = queue.waits();
        assert_eq!(by_reason.get(&JobWaitReason::Repository), Some(&1));
        assert_eq!(oldest, Some(job.queued_at));
        assert_eq!(queue.unsent_runs(1), [("run-1".to_owned(), 1)]);
        assert_eq!(
            queue.join(backup(1)).err(),
            Some(NotAdmitted::AlreadyWaiting)
        );
        drop(held);
    });

    assert!(locked.is_ok());
    let job = queue.list().remove(0);
    assert_eq!(job.state, JobState::Running);
    assert!(job.started_at.is_some() && job.waiting_for.is_empty());
    assert_eq!(queue.withdraw(ticket.id), Withdrawal::Running);
    assert_eq!(
        queue.withdraw_for_target(1, 1, CancelScope::Backup),
        0,
        "it already runs"
    );
    assert_eq!(queue.unsent_runs(1).len(), 0);
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_job_that_waits_for_its_repository_lets_others_use_its_turn(pool: PgPool) {
    let repo_lock = RepoLock::default();
    let queue = repo_lock.jobs().clone();
    queue.set_limits(ONE_AT_A_TIME);
    let held_up = queue.join(backup(1)).unwrap();
    // A mounted archive, say, which is no job of the queue.
    let mounted = repo_lock.acquire(1).await;
    let other = queue.join(backup(2)).unwrap();
    assert!(!has_turn(&other));

    let (locked, ()) = tokio::join!(held_up.lock_repository(&pool, &repo_lock), async {
        within(other.turn()).await.unwrap();
        drop(mounted);
        // The repository is free, but the other job has the only turn now.
        while queue.list().iter().any(|job| {
            job.state == JobState::Waiting && job.waiting_for != [JobWaitReason::OverallLimit]
        }) {
            tokio::task::yield_now().await;
        }
        // Nor does the job keep the repository while it waits for a turn.
        drop(within(repo_lock.acquire(1)).await);
        drop(other);
    });

    assert!(locked.is_ok());
    let jobs = queue.list();
    assert_eq!(jobs.len(), 1);
    assert!(jobs.iter().all(|job| job.state == JobState::Running));
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_reset_frees_every_turn_and_ends_every_wait(pool: PgPool) {
    let repo_lock = RepoLock::default();
    let queue = repo_lock.jobs().clone();
    queue.set_limits(ONE_AT_A_TIME);
    let stuck = queue.join(backup(1)).unwrap();
    let _guard = stuck.lock_repository(&pool, &repo_lock).await.unwrap();
    let waiting = queue.join(backup(2)).unwrap();

    repo_lock.force_reset().await;

    assert!(waiting.lock_repository(&pool, &repo_lock).await.is_err());
    let next = queue.join(backup(3)).unwrap();
    assert!(has_turn(&next), "the stuck job no longer counts");
    drop(stuck);
    assert_eq!(queue.list().len(), 1);
}

/// An agent, a repository and a schedule of theirs, and an automatic run of
/// it that is due.
async fn queued_run(pool: &PgPool, name: &str) -> (RunTarget, JobSpec) {
    let state = build_test_state(pool.clone(), b"job-queue-test-key");
    let repo_id = insert_test_repo(&state, name).await;
    let agent = db::insert_agent(pool, name, None, "hash", None, None)
        .await
        .unwrap();
    let schedule_id = insert_agent_schedule(pool, repo_id, agent.id, name).await;
    let target = RunTarget {
        run_id: format!("run-of-{name}"),
        agent_id: agent.id,
        repo_id,
    };
    let now = Timestamp::now();
    db::insert_automatic_backup_pending(pool, agent.id, repo_id, schedule_id, &target.run_id, now)
        .await
        .unwrap();
    let spec = JobSpec {
        repo: JobRepo::load(pool, repo_id).await,
        agent: Some(JobAgent {
            id: agent.id,
            hostname: name.to_owned(),
        }),
        schedule_id: Some(schedule_id),
        run_id: Some(target.run_id.clone()),
        ..backup(1)
    };
    (target, spec)
}

/// How the run's report reads: its status, its reason and whether the server
/// gave up on it.
async fn report_of(pool: &PgPool, target: &RunTarget) -> (ReportStatus, Option<String>, bool) {
    let row = sqlx::query!(
        "SELECT status AS \"status: ReportStatus\", error_message, abandoned FROM backup_reports \
         WHERE run_id = $1",
        target.run_id,
    )
    .fetch_one(pool)
    .await
    .unwrap();
    (row.status, row.error_message, row.abandoned)
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_run_records_how_long_it_was_queued(pool: PgPool) {
    let (target, spec) = queued_run(&pool, "timed").await;
    let repo_lock = RepoLock::default();
    assert_eq!(spec.repo.name, "timed");

    let ticket = repo_lock.jobs().admit(&pool, spec).await.unwrap();
    assert_eq!(db::metrics::queue_waits(&pool).await.unwrap().len(), 0);
    let _guard = ticket.lock_repository(&pool, &repo_lock).await.unwrap();
    sqlx::query!(
        "UPDATE backup_reports SET queued_at = dequeued_at - interval '90 seconds' WHERE run_id = \
         $1",
        target.run_id,
    )
    .execute(&pool)
    .await
    .unwrap();

    let waits = db::metrics::queue_waits(&pool).await.unwrap();
    let waits: Vec<_> = waits
        .iter()
        .map(|row| (row.hostname.as_str(), row.seconds))
        .collect();
    assert_eq!(waits, [("timed", 90)]);
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_report_in_use_does_not_hold_its_job_up(pool: PgPool) {
    let (target, spec) = queued_run(&pool, "in-use").await;
    let queue = JobQueue::default();
    let mut writing = pool.begin().await.unwrap();
    sqlx::query!(
        "UPDATE backup_reports SET warnings = warnings WHERE run_id = $1",
        target.run_id,
    )
    .execute(&mut *writing)
    .await
    .unwrap();

    let admitted = within(queue.admit(&pool, spec)).await;

    assert!(admitted.is_ok());
    writing.commit().await.unwrap();
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_run_cancelled_in_the_queue_is_reported_cancelled(pool: PgPool) {
    let (target, spec) = queued_run(&pool, "cancelled").await;
    allow_one_job(&pool).await;
    let queue = JobQueue::default();
    let _running = queue.admit(&pool, backup(99)).await.unwrap();
    assert_eq!(queue.limits(), ONE_AT_A_TIME, "read when a job joins");

    let (admitted, ()) = tokio::join!(queue.admit(&pool, spec.clone()), async {
        while queue.list().len() < 2 {
            tokio::task::yield_now().await;
        }
        // Given up on by the agent's reconnect meanwhile, which must not
        // make a failure out of the cancel.
        db::fail_started_backups_for_agent_reconnect(&pool, target.agent_id, "cancelled")
            .await
            .unwrap();
        let withdrawn =
            queue.withdraw_for_target(target.agent_id, target.repo_id, CancelScope::Backup);
        assert_eq!(withdrawn, 1);
    });

    assert_eq!(admitted.err(), Some(NotAdmitted::Withdrawn));
    let (status, reason, abandoned) = report_of(&pool, &target).await;
    assert_eq!((status, abandoned), (ReportStatus::Cancelled, false));
    assert_eq!(reason, Some(NotAdmitted::Withdrawn.to_string()));
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_run_that_would_stack_is_reported_skipped(pool: PgPool) {
    let (target, spec) = queued_run(&pool, "stacked").await;
    allow_one_job(&pool).await;
    let queue = JobQueue::default();
    let _running = queue.admit(&pool, backup(1)).await.unwrap();
    let _waiting = queue.join(spec.clone()).unwrap();

    let refused = queue.admit(&pool, spec).await.err();

    assert_eq!(refused, Some(NotAdmitted::AlreadyWaiting));
    let (status, reason, _) = report_of(&pool, &target).await;
    assert_eq!(status, ReportStatus::Skipped);
    assert_eq!(reason, Some(NotAdmitted::AlreadyWaiting.to_string()));
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn an_agents_reconnect_leaves_its_queued_runs_waiting(pool: PgPool) {
    let (target, spec) = queued_run(&pool, "reconnecting").await;
    let queue = JobQueue::default();
    let _ticket = queue.join(spec).unwrap();
    db::fail_started_backups_for_agent_reconnect(&pool, target.agent_id, "reconnecting")
        .await
        .unwrap();

    reports::keep_waiting(&pool, target.agent_id, &[]).await;
    assert_eq!(report_of(&pool, &target).await.0, ReportStatus::Failed);
    let unsent = queue.unsent_runs(target.agent_id);
    reports::keep_waiting(&pool, target.agent_id, &unsent).await;

    assert_eq!(
        report_of(&pool, &target).await,
        (ReportStatus::Pending, None, false)
    );
}

/// A restart takes the queue with it: a backup whose schedule is still due
/// starts again, any other is reported as missed, and one a person asked for
/// is left for its agent.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_restart_leaves_no_run_queued(pool: PgPool) {
    let (due, due_spec) = queued_run(&pool, "still-due").await;
    let (missed, _) = queued_run(&pool, "missed").await;
    let (asked_for, _) = queued_run(&pool, "asked-for").await;
    let earlier = Timestamp::now()
        .checked_sub(shared::time::hours(1))
        .unwrap();
    db::set_next_run_at(&pool, due_spec.schedule_id.unwrap(), earlier)
        .await
        .unwrap();
    sqlx::query!(
        "UPDATE backup_reports SET automatic = false WHERE run_id = $1",
        asked_for.run_id,
    )
    .execute(&pool)
    .await
    .unwrap();

    reports::settle_interrupted(&pool).await;

    let (status, reason, abandoned) = report_of(&pool, &due).await;
    assert_eq!((status, abandoned), (ReportStatus::Skipped, false));
    assert!(reason.unwrap().contains("the schedule starts it again"));
    let (status, reason, abandoned) = report_of(&pool, &missed).await;
    assert_eq!((status, abandoned), (ReportStatus::Failed, true));
    assert_eq!(
        reason.as_deref(),
        Some("not run: the server restarted before it started")
    );
    assert_eq!(report_of(&pool, &asked_for).await.0, ReportStatus::Pending);
    // Nothing is left to settle the next time.
    reports::settle_interrupted(&pool).await;
}

/// A database that cannot be reached keeps no job from running.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_failing_database_is_logged_and_jobs_go_on(pool: PgPool) {
    let queue = queue(ONE_AT_A_TIME);
    let repo_lock = RepoLock::default();
    pool.close().await;

    let ((), logs) = crate::test_support::formatted_logs_while(async {
        let repo = JobRepo::load(&pool, 7).await;
        assert_eq!((repo.name.as_str(), repo.host), ("7", None));
        let ticket = queue.admit(&pool, backup(1)).await.unwrap();
        assert!(ticket.lock_repository(&pool, &repo_lock).await.is_ok());
        reports::settle_interrupted(&pool).await;
        reports::keep_waiting(&pool, 1, &queue.unsent_runs(1)).await;
        reports::keep_waiting(&pool, 1, &[("run-1".to_owned(), 1)]).await;
    })
    .await;

    assert_eq!(queue.limits(), ONE_AT_A_TIME, "the last ones stay");
    for expected in [
        "failed to read the job limits",
        "failed to update the report of a queued run",
        "failed to settle runs queued before the restart",
        "failed to keep the agent's queued runs waiting",
    ] {
        assert!(logs.contains(expected), "{expected}: {logs}");
    }
}

/// Jobs for one agent and repository are runs of their own: a cancel takes
/// only those it is meant for.
#[test]
fn a_cancel_takes_only_the_jobs_it_covers() {
    let on_same_target = |schedule: i64, kind| JobSpec {
        kind,
        schedule_id: Some(schedule),
        run_id: Some(format!("run-{schedule}")),
        ..backup(1)
    };
    let waiting = || {
        let queue = queue(ONE_AT_A_TIME);
        let tickets = [
            queue.join(backup(9)).unwrap(),
            queue
                .join(on_same_target(1, RepoOpKind::AgentBackup))
                .unwrap(),
            queue
                .join(on_same_target(2, RepoOpKind::AgentBackup))
                .unwrap(),
            queue
                .join(on_same_target(3, RepoOpKind::AgentCheck))
                .unwrap(),
        ];
        (queue, tickets)
    };
    for (scope, taken, spared) in [
        (CancelScope::Running, 0, vec!["run-1", "run-2", "run-3"]),
        (CancelScope::Schedule(2), 1, vec!["run-1", "run-3"]),
        (CancelScope::Schedule(3), 1, vec!["run-1", "run-2"]),
        (CancelScope::Backup, 2, vec!["run-3"]),
    ] {
        let (queue, _tickets) = waiting();
        assert_eq!(queue.runs_spared(1, 1, scope), spared, "{scope:?}");
        assert_eq!(queue.withdraw_for_target(1, 1, scope), taken, "{scope:?}");
        assert_eq!(queue.unsent_runs(1).len(), spared.len(), "{scope:?}");
    }
}

/// A check has no report that would tell it, once it had its turn, that it
/// was cancelled: it is taken out of the queue until it runs.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_cancelled_check_does_not_start_once_its_repository_is_free(pool: PgPool) {
    let repo_lock = RepoLock::default();
    let queue = repo_lock.jobs().clone();
    let check = JobSpec {
        kind: RepoOpKind::AgentCheck,
        ..backup(1)
    };
    let ticket = queue.join(check.clone()).unwrap();
    assert!(has_turn(&ticket));

    assert_eq!(queue.withdraw_for_target(1, 1, CancelScope::Schedule(1)), 1);
    let locked = ticket.lock_repository(&pool, &repo_lock).await;
    assert_eq!(locked.err(), Some(NotAdmitted::Withdrawn));

    let ticket = queue.join(check).unwrap();
    let _held = ticket.lock_repository(&pool, &repo_lock).await.unwrap();
    assert_eq!(
        queue.withdraw_for_target(1, 1, CancelScope::Schedule(1)),
        0,
        "it already runs"
    );
    assert_eq!(queue.runs_of(1), [("run-1".to_owned(), 1)]);
}

/// The same run is queued once, and being refused a second place leaves its
/// report to the first.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_run_in_the_queue_is_not_queued_again(pool: PgPool) {
    let (target, spec) = queued_run(&pool, "queued-twice").await;
    let spec = JobSpec {
        origin: JobOrigin::Manual,
        ..spec
    };
    allow_one_job(&pool).await;
    let queue = JobQueue::default();
    let _running = queue.admit(&pool, backup(99)).await.unwrap();
    let _waiting = queue.join(spec.clone()).unwrap();

    let again = queue.admit(&pool, spec.clone()).await;

    assert_eq!(again.err(), Some(NotAdmitted::AlreadyQueued));
    assert_eq!(queue.list().len(), 2);
    let (status, reason, abandoned) = report_of(&pool, &target).await;
    assert_eq!((status, abandoned), (ReportStatus::Pending, false));
    assert_eq!(reason, None);
    let another_run = JobSpec {
        run_id: Some("asked-for-again".to_owned()),
        ..spec
    };
    assert!(queue.join(another_run).is_ok(), "a run of its own");
}
