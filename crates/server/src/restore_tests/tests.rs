// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use serde_json::json;
use shared::restore_test::RestoreTestFile;
use sqlx::PgPool;
use tokio::sync::mpsc;

use super::*;
use crate::{
    archive_index::tree::tests::mark_indexed,
    pending::Claim,
    repo_jobs::RepoJobKind,
    test_support::{build_test_state, insert_agent_schedule, insert_test_repo, jobs_on_record},
};

const FILES: &str = "\
{\"path\": \"etc\", \"type\": \"d\", \"size\": 0, \"mtime\": \"2026-01-10T02:00:00.000000\"}
{\"path\": \"etc/hosts\", \"type\": \"-\", \"size\": 9, \"mtime\": \"2026-01-10T02:00:00.000000\"}";

/// A connected host with one backup in a repository, on a schedule that
/// tests it weekly.
pub(crate) struct Fixture {
    pub(crate) state: AppState,
    pub(crate) schedule_id: i64,
    pub(crate) agent_id: i64,
    pub(crate) repo_id: i64,
    sent: mpsc::Receiver<ServerToAgent>,
}

impl Fixture {
    pub(crate) async fn new(pool: PgPool) -> Self {
        let state = build_test_state(pool, b"restore-tests-secret-key");
        let repo_id = insert_test_repo(&state, "nas").await;
        let agent_id = db::insert_agent(&state.pool, "web-01", None, "hash", None, None)
            .await
            .unwrap()
            .id;
        let schedule_id = insert_agent_schedule(&state.pool, repo_id, agent_id, "nightly").await;
        set_interval(&state.pool, schedule_id, 7).await;
        backed_up(&state.pool, (schedule_id, agent_id, repo_id), "monday", 1).await;
        let (tx, sent) = mpsc::channel(8);
        state
            .registry
            .register(agent_id, tx, false, None, Some("first".to_owned()))
            .await;
        Self {
            state,
            schedule_id,
            agent_id,
            repo_id,
            sent,
        }
    }

    /// As [`new`](Self::new), with the archive holding `etc/hosts` indexed.
    pub(crate) async fn indexed(pool: PgPool) -> Self {
        let fixture = Self::new(pool).await;
        fixture.index("etc/hosts", "-").await;
        fixture
    }

    /// Records an index of the archive that lists one entry.
    async fn index(&self, path: &str, entry_type: &str) {
        let archive_id =
            archive_index::get_or_create_archive_id(&self.state.pool, self.repo_id, "monday")
                .await
                .unwrap();
        archive_index::tree::tests::store_index(
            &self.state.pool,
            self.repo_id,
            archive_id,
            vec![archive_index::tree::tests::indexed(path, entry_type, 9)],
        )
        .await;
        mark_indexed(&self.state.pool, self.repo_id).await;
    }

    /// Why a restore test of the archive cannot be run.
    pub(crate) async fn failure_of_a_test(&self) -> String {
        test(&self.state, Uuid::new_v4(), &self.target().await)
            .await
            .unwrap_err()
    }

    async fn target(&self) -> TestableTarget {
        db::restore_tests::testable_targets(&self.state.pool, Wanted::Schedule(self.schedule_id))
            .await
            .unwrap()
            .remove(0)
    }

    /// Has the schedule write a copy of each archive into `repo_id` as well.
    pub(crate) async fn back_up_to(&self, repo_id: i64) {
        let pool = &self.state.pool;
        db::replace_schedule_repos(
            pool,
            self.schedule_id,
            &[(self.repo_id, true), (repo_id, true)],
        )
        .await
        .unwrap();
        let ids = (self.schedule_id, self.agent_id, repo_id);
        backed_up(pool, ids, "monday", 1).await;
    }

    /// The restore test the agent was asked for.
    async fn asked(&mut self) -> RestoreTestRequest {
        let message = tokio::time::timeout(Duration::from_mins(1), self.sent.recv())
            .await
            .unwrap()
            .unwrap();
        let ServerToAgent::RestoreTest(request) = message else {
            panic!("not a restore test: {message:?}");
        };
        request
    }

    /// Answers `request` as its agent.
    async fn answer(
        &self,
        request: &RestoreTestRequest,
        answer: Result<RestoreTestReport, String>,
    ) {
        let pending = &self.state.pending_restore_tests;
        let Claim::Claimed(tx) = pending.claim(&request.request_id, self.agent_id).await else {
            panic!("the request is waited on");
        };
        tx.send(answer).unwrap();
    }

    /// Runs a test that fails with `failure`.
    pub(crate) async fn fail(&mut self, failure: &str) {
        assert!(start(&self.state, self.target().await).await.unwrap());
        let request = self.asked().await;
        self.answer(&request, Ok(report(Some(failure)))).await;
        self.settled().await;
    }

    /// Waits for the running tests to be over, and returns where they left
    /// the target.
    async fn settled(&self) -> TargetTests {
        self.state
            .background_task_tracker
            .assert_idle(Duration::from_mins(1))
            .await;
        self.tests().await
    }

    pub(crate) async fn tests(&self) -> TargetTests {
        db::restore_tests::list_targets(&self.state.pool)
            .await
            .unwrap()
            .remove(0)
    }

    async fn events(&self) -> Vec<(String, String)> {
        sqlx::query!(
            "SELECT event_type, message FROM system_events WHERE event_type LIKE 'restore_test%' \
             ORDER BY id"
        )
        .fetch_all(&self.state.pool)
        .await
        .unwrap()
        .into_iter()
        .map(|event| (event.event_type, event.message))
        .collect()
    }

    async fn repo_is_free(&self) -> bool {
        self.state
            .repo_lock
            .try_acquire(self.repo_id)
            .await
            .is_some()
            && self.state.repo_op_tracker.get(self.repo_id).await.is_none()
    }
}

pub(crate) async fn set_interval(pool: &PgPool, schedule_id: i64, days: i32) {
    sqlx::query!(
        "UPDATE schedules SET restore_test_interval_days = $2 WHERE id = $1",
        schedule_id,
        days,
    )
    .execute(pool)
    .await
    .unwrap();
}

/// Records a successful backup `days_ago` that wrote `archive`.
async fn backed_up(pool: &PgPool, ids: (i64, i64, i64), archive: &str, days_ago: i32) {
    let (schedule_id, agent_id, repo_id) = ids;
    archive_index::get_or_create_archive_id(pool, repo_id, archive)
        .await
        .unwrap();
    sqlx::query!(
        "INSERT INTO backup_reports (schedule_id, agent_id, repo_id, started_at, finished_at, \
         status, archive_name) VALUES ($1, $2, $3, NOW() - make_interval(days => $4), NOW() - \
         make_interval(days => $4), 'success', $5)",
        schedule_id,
        agent_id,
        repo_id,
        days_ago,
        archive,
    )
    .execute(pool)
    .await
    .unwrap();
}

fn report(failure: Option<&str>) -> RestoreTestReport {
    RestoreTestReport {
        files_verified: 1,
        bytes_verified: 9,
        failure: failure.map(str::to_owned),
    }
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_due_test_runs_once_the_repository_is_free(pool: PgPool) {
    let mut fixture = Fixture::indexed(pool).await;
    let running = fixture.state.repo_lock.acquire(fixture.repo_id).await;
    start_due(&fixture.state, Timestamp::now()).await;
    while fixture.state.repo_lock.queued(fixture.repo_id).await == 0 {
        tokio::task::yield_now().await;
    }
    assert!(fixture.sent.try_recv().is_err());
    assert!(fixture.tests().await.running);
    // It is under way, so it is not due a second time.
    start_due(&fixture.state, Timestamp::now()).await;
    drop(running);

    let request = fixture.asked().await;
    assert_eq!(request.archive_name, "monday");
    assert_eq!(request.repo_id, RepoId(fixture.repo_id));
    assert_eq!(
        request.files,
        [RestoreTestFile {
            path: "etc/hosts".to_owned(),
            size: 9
        }]
    );
    let op = fixture.state.repo_op_tracker.get(fixture.repo_id).await;
    assert_eq!(op.map(|op| op.kind), Some(RepoOpKind::RestoreTest));
    assert_eq!(
        jobs_on_record(&fixture.state.pool, fixture.agent_id).await,
        [RepoJobKind::RestoreTest],
        "the relay signs its logins"
    );
    fixture.answer(&request, Ok(report(None))).await;

    let tests = fixture.settled().await;
    assert_eq!(
        state_of(&tests, Timestamp::now()),
        RestoreTestState::Verified
    );
    assert_eq!(tests.last_status, Some(RestoreTestStatus::Passed));
    assert_eq!((tests.last_files, tests.last_bytes), (Some(1), Some(9)));
    assert!(tests.verified_at.is_some());
    assert!(fixture.repo_is_free().await);
    assert_eq!(
        fixture.events().await,
        [(
            "restore_test_passed".to_owned(),
            "Restore test of archive monday on web-01 (nas) passed: 1 files verified".to_owned()
        )]
    );
    start_due(&fixture.state, Timestamp::now()).await;
    assert!(fixture.sent.try_recv().is_err(), "not due for a week");
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_failed_test_is_logged_and_notified(pool: PgPool) {
    let mut fixture = Fixture::indexed(pool).await;
    let pool = fixture.state.pool.clone();
    sqlx::query!(
        "WITH channel AS (INSERT INTO notification_channels (name, channel_type, config, enabled) \
         VALUES ('hook', 'webhook', $1, true) RETURNING id) INSERT INTO notification_rules \
         (channel_id, event_type, enabled) SELECT id, 'restore_test_failed', true FROM channel",
        serde_json::json!({"url": "http://127.0.0.1:1/"}),
    )
    .execute(&pool)
    .await
    .unwrap();
    assert!(start(&fixture.state, fixture.target().await).await.unwrap());
    let request = fixture.asked().await;
    fixture
        .answer(&request, Ok(report(Some("etc/hosts: checksum differs"))))
        .await;

    let tests = fixture.settled().await;
    assert_eq!(state_of(&tests, Timestamp::now()), RestoreTestState::Failed);
    assert_eq!(
        tests.last_error.as_deref(),
        Some("etc/hosts: checksum differs")
    );
    let (event, message) = fixture.events().await.remove(0);
    assert_eq!(event, "restore_test_failed");
    assert!(
        message.ends_with("failed: etc/hosts: checksum differs"),
        "{message}"
    );
    fixture
        .state
        .task_registry
        .shutdown(Duration::from_mins(1))
        .await;
    let payloads = sqlx::query_scalar!("SELECT payload FROM notification_deliveries")
        .fetch_all(&pool)
        .await
        .unwrap();
    let sent: Vec<_> = payloads
        .iter()
        .map(|p| (p.pointer("/event_type"), p.pointer("/archive_name")))
        .collect();
    let expected = (json!("restore_test_failed"), json!("monday"));
    assert_eq!(sent, [(Some(&expected.0), Some(&expected.1))]);
}

/// An agent that cannot run the test, because it is too old or its host
/// refuses, leaves the archive neither verified nor failed.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_test_the_agent_cannot_run_is_no_failure(pool: PgPool) {
    let mut fixture = Fixture::indexed(pool).await;
    let target = fixture.target().await;
    assert!(start(&fixture.state, target.clone()).await.unwrap());
    assert!(!start(&fixture.state, target).await.unwrap());
    let request = fixture.asked().await;
    fixture
        .answer(&request, Err("unsupported message".to_owned()))
        .await;

    let tests = fixture.settled().await;
    assert_eq!(
        state_of(&tests, Timestamp::now()),
        RestoreTestState::Pending
    );
    assert_eq!(tests.last_status, Some(RestoreTestStatus::NotRun));
    assert_eq!(tests.last_error.as_deref(), Some("unsupported message"));
    let (event, message) = fixture.events().await.remove(0);
    assert_eq!(event, "restore_test_not_run");
    assert!(
        message.ends_with("could not run: unsupported message"),
        "{message}"
    );
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_test_without_its_agent_is_not_run(pool: PgPool) {
    let fixture = Fixture::indexed(pool).await;
    let target = fixture.target().await;
    // The agent is still listed, but its connection just closed.
    let Fixture { state, sent, .. } = fixture;
    drop(sent);
    let id = Uuid::new_v4();
    let error = take_turn(&state, id, &target).await.unwrap_err();
    assert_eq!(error, "the agent on web-01 is not connected");
    assert_eq!(jobs_on_record(&state.pool, target.agent_id).await, []);

    state.registry.unregister(target.agent_id).await;
    let error = take_turn(&state, id, &target).await.unwrap_err();
    assert_eq!(error, "the agent on web-01 is not connected");
    start_due(&state, Timestamp::now()).await;
    let tests = db::restore_tests::list_targets(&state.pool).await.unwrap();
    assert!(
        !tests.iter().any(|t| t.running),
        "a host that is away is not tested"
    );
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn an_archive_without_files_cannot_be_tested(pool: PgPool) {
    let fixture = Fixture::new(pool).await;
    fixture.index("etc", "d").await;
    let target = fixture.target().await;
    let error = take_turn(&fixture.state, Uuid::new_v4(), &target)
        .await
        .unwrap_err();
    assert_eq!(
        error,
        "the archive holds no regular file a restore test could extract"
    );
}

/// An archive the server has no file list of is indexed first.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn an_archive_is_indexed_before_it_is_tested(pool: PgPool) {
    let _gate = crate::borg::acquire_test_binary_gate().await;
    let mut fixture = Fixture::new(pool).await;
    let target = fixture.target().await;
    {
        let _broken = crate::test_support::install_fake_borg("#!/bin/sh\nexit 2\n").await;
        let error = take_turn(&fixture.state, Uuid::new_v4(), &target)
            .await
            .unwrap_err();
        assert_eq!(
            error,
            "the archive's file list could not be read from the repository"
        );
    }
    let script = format!("#!/bin/sh\ncat <<'EOF'\n{FILES}\nEOF\n");
    let _borg = crate::test_support::install_fake_borg(&script).await;
    assert!(start(&fixture.state, target).await.unwrap());
    let request = fixture.asked().await;
    assert_eq!(request.files.len(), 1);
    fixture.answer(&request, Ok(report(None))).await;
    assert!(fixture.settled().await.verified_at.is_some());
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_database_that_fails_is_reported(pool: PgPool) {
    let fixture = Fixture::indexed(pool).await;
    let target = fixture.target().await;
    fixture.state.pool.close().await;
    let error = take_turn(&fixture.state, Uuid::new_v4(), &target)
        .await
        .unwrap_err();
    assert!(
        error.starts_with("could not read the archive's file list"),
        "{error}"
    );
    let logs = crate::test_support::warnings_while(Box::pin(async {
        start_due(&fixture.state, Timestamp::now()).await;
        settle(&fixture.state, Uuid::new_v4(), &target, Ok(report(None))).await;
        release_interrupted(&fixture.state.pool).await;
    }))
    .await;
    for message in [
        "failed to look for due restore tests",
        "failed to record a restore test's outcome",
        "failed to log a restore test's outcome",
    ] {
        assert!(crate::test_support::logged(&logs, message), "{message}");
    }
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_due_test_waits_until_the_schedules_are_no_longer_paused(pool: PgPool) {
    let mut fixture = Fixture::indexed(pool).await;
    let now = Timestamp::now();
    let until = now.saturating_add(shared::time::hours(4));
    crate::schedule_pause::pause(&fixture.state.pool, until, now)
        .await
        .unwrap();
    start_due(&fixture.state, now).await;
    assert!(!fixture.tests().await.running);

    crate::schedule_pause::resume(&fixture.state.pool, now)
        .await
        .unwrap();
    start_due(&fixture.state, now).await;
    fixture.asked().await;
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_due_test_that_cannot_be_recorded_is_logged(pool: PgPool) {
    let fixture = Fixture::indexed(pool).await;
    sqlx::query!("ALTER TABLE restore_tests ADD CONSTRAINT test_rejects_writes CHECK (false)")
        .execute(&fixture.state.pool)
        .await
        .unwrap();
    let logs = crate::test_support::warnings_while(Box::pin(async {
        start_due(&fixture.state, Timestamp::now()).await;
    }))
    .await;
    let message = "failed to start a restore test";
    assert!(crate::test_support::logged(&logs, message), "{logs:?}");
}

/// A server that stops leaves the test for its next start to settle.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_restart_ends_the_tests_under_way(pool: PgPool) {
    let mut fixture = Fixture::indexed(pool).await;
    release_interrupted(&fixture.state.pool).await;
    assert!(start(&fixture.state, fixture.target().await).await.unwrap());
    fixture.asked().await;
    fixture.state.shutdown_token.cancel();
    assert!(fixture.settled().await.running);

    release_interrupted(&fixture.state.pool).await;
    let tests = fixture.tests().await;
    assert!(!tests.running);
    assert_eq!(tests.last_status, Some(RestoreTestStatus::NotRun));
    assert_eq!(
        tests.last_error.as_deref(),
        Some("the server restarted during the test")
    );
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn the_loop_starts_due_tests_until_the_server_stops(pool: PgPool) {
    let mut fixture = Fixture::indexed(pool).await;
    let stop = tokio_util::sync::CancellationToken::new();
    let ticks = tokio::spawn(run_ticks(fixture.state.clone(), stop.clone()));
    let request = fixture.asked().await;
    fixture.answer(&request, Ok(report(None))).await;
    stop.cancel();
    ticks.await.unwrap();
}

fn some_target() -> TestableTarget {
    TestableTarget {
        schedule_id: 1,
        schedule_name: "nightly".to_owned(),
        agent_id: 7,
        hostname: "web-01".to_owned(),
        repo_id: 2,
        repo_name: "nas".to_owned(),
        archive_name: "monday".to_owned(),
    }
}

/// Registers the agent process `instance` as connected.
async fn connect(registry: &AgentRegistry, instance: &str) -> mpsc::Receiver<ServerToAgent> {
    let (tx, rx) = mpsc::channel(1);
    registry
        .register(7, tx, false, None, Some(instance.to_owned()))
        .await;
    rx
}

#[tokio::test(start_paused = true)]
async fn an_agent_that_stays_away_or_restarts_ends_the_wait() {
    let registry = AgentRegistry::new();
    let target = some_target();
    let (_tx, rx) = oneshot::channel();
    let gone = answer_from(&registry, &target, Some("first"), rx).await;
    assert_eq!(
        gone.unwrap_err(),
        "the agent on web-01 went away during the test"
    );

    let _sent = connect(&registry, "second").await;
    let (_tx, rx) = oneshot::channel();
    let restarted = answer_from(&registry, &target, Some("first"), rx).await;
    assert!(restarted.unwrap_err().contains("went away"));

    let (tx, rx) = oneshot::channel();
    drop(tx);
    let dropped = answer_from(&registry, &target, Some("second"), rx).await;
    assert!(dropped.unwrap_err().contains("went away"));

    // One that stays connected without ever answering does not hold the
    // repository for good.
    let (_tx, rx) = oneshot::channel();
    let silent = answer_from(&registry, &target, Some("second"), rx).await;
    assert_eq!(
        silent.unwrap_err(),
        "the agent on web-01 did not answer in time"
    );
}

#[test]
fn a_target_goes_stale_after_two_intervals() {
    let now = Timestamp::now();
    let ago = |days| now.checked_sub(shared::time::days(days)).unwrap();
    let tests = |verified_at, tried_since, failed| TargetTests {
        schedule_id: 1,
        schedule_name: "nightly".to_owned(),
        schedule_enabled: true,
        interval_days: 7,
        agent_id: 7,
        hostname: "web-01".to_owned(),
        repo_id: 2,
        repo_name: "nas".to_owned(),
        running: false,
        verified_at,
        tried_since,
        failed,
        last_status: None,
        last_finished_at: None,
        last_archive_name: None,
        last_files: None,
        last_bytes: None,
        last_error: None,
    };
    for (tests, expected) in [
        (tests(None, None, false), RestoreTestState::Pending),
        (tests(None, Some(ago(13)), false), RestoreTestState::Pending),
        (tests(None, Some(ago(15)), false), RestoreTestState::Stale),
        (
            tests(Some(ago(13)), None, false),
            RestoreTestState::Verified,
        ),
        (tests(Some(ago(15)), None, false), RestoreTestState::Stale),
        (tests(Some(ago(1)), None, true), RestoreTestState::Failed),
    ] {
        assert_eq!(state_of(&tests, now), expected, "{tests:?}");
        assert_eq!(describe(tests, now).state, expected);
    }
}
