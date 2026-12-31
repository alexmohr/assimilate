// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use shared::{
    job_queue::JobOrigin,
    protocol::ServerToAgent,
    time::Timestamp,
    types::{RepoId, ScheduleType},
};
use sqlx::PgPool;

use super::*;
use crate::{
    job_queue::{JobAgent, JobRepo, JobTicket},
    test_support::{
        allow_one_job, build_test_state, grant_repo_view, insert_agent_schedule, insert_auth_user,
        insert_test_repo, make_admin,
    },
};

/// A repository, an agent backing up into it, and the schedule that does.
struct Fixture {
    state: AppState,
    repo_id: i64,
    agent_id: i64,
    schedule_id: i64,
}

impl Fixture {
    async fn new(pool: PgPool) -> Self {
        allow_one_job(&pool).await;
        let state = build_test_state(pool, b"jobs-api-test-key");
        let repo_id = insert_test_repo(&state, "queued-repo").await;
        let agent = db::insert_agent(&state.pool, "queued-host", None, "hash", None, None)
            .await
            .unwrap();
        let schedule_id =
            insert_agent_schedule(&state.pool, repo_id, agent.id, "queued-schedule").await;
        Self {
            state,
            repo_id,
            agent_id: agent.id,
            schedule_id,
        }
    }

    async fn spec(&self, kind: RepoOpKind) -> JobSpec {
        let on_agent = kind != RepoOpKind::Maintenance;
        JobSpec {
            kind,
            origin: JobOrigin::Manual,
            repo: JobRepo::load(&self.state.pool, self.repo_id).await,
            agent: on_agent.then(|| JobAgent {
                id: self.agent_id,
                hostname: "queued-host".to_owned(),
            }),
            schedule_id: on_agent.then_some(self.schedule_id),
            run_id: None,
            due_at: Timestamp::now(),
        }
    }

    /// A job of `kind` that has its turn.
    async fn started(&self, kind: RepoOpKind) -> JobTicket {
        let spec = self.spec(kind).await;
        let jobs = self.state.repo_lock.jobs();
        jobs.admit(&self.state.pool, spec).await.unwrap()
    }

    /// A user who may see the repository, and change its schedules as
    /// `can_modify_schedules` says.
    async fn user(&self, name: &str, can_modify_schedules: bool) -> AuthUser {
        let user = insert_auth_user(&self.state.pool, name).await;
        db::upsert_repo_permission(
            &self.state.pool,
            &db::UpsertRepoPermissionParams {
                user_id: user.user_id,
                repo_id: self.repo_id,
                can_view: true,
                can_backup: false,
                can_modify_schedules,
                can_extract: false,
                can_delete: false,
            },
        )
        .await
        .unwrap();
        user
    }

    async fn listed(&self, user: &AuthUser) -> JobQueueResponse {
        let Json(queue) = list_jobs(State(self.state.clone()), user.clone())
            .await
            .unwrap();
        queue
    }

    async fn cancel(&self, user: &AuthUser, id: &str) -> StatusCode {
        let state = State(self.state.clone());
        match cancel_job(state, user.clone(), Path(id.to_owned())).await {
            Ok(status) => status,
            Err(e) => axum::response::IntoResponse::into_response(e).status(),
        }
    }
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_user_sees_the_jobs_of_their_repositories_and_nothing_else(pool: PgPool) {
    let fixture = Fixture::new(pool.clone()).await;
    let viewer = fixture.user("viewer", false).await;
    let operator = fixture.user("operator", true).await;
    let stranger = insert_auth_user(&pool, "stranger").await;
    let elsewhere = insert_test_repo(&fixture.state, "elsewhere").await;
    grant_repo_view(&pool, stranger.user_id, elsewhere).await;
    let _running = fixture.started(RepoOpKind::AgentBackup).await;

    let queue = fixture.listed(&operator).await;
    let job = queue.jobs.first().unwrap();
    assert_eq!(queue.limits.overall, 1);
    assert_eq!(queue.limits.per_agent, 0);
    assert_eq!(job.state, JobState::Starting);
    assert_eq!(job.repo_name, "queued-repo");
    assert_eq!(job.repo_host.as_deref(), Some("storage.local"));
    assert_eq!(job.hostname.as_deref(), Some("queued-host"));
    assert_eq!(job.schedule_name.as_deref(), Some("queued-schedule"));
    assert!(job.can_cancel);

    let seen = fixture.listed(&viewer).await;
    assert_eq!(seen.jobs.len(), 1);
    assert!(seen.jobs.iter().all(|job| !job.can_cancel));
    assert_eq!(fixture.listed(&stranger).await.jobs.len(), 0);
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn cancelling_takes_the_permission_and_an_unseen_job_is_unknown(pool: PgPool) {
    let fixture = Fixture::new(pool.clone()).await;
    let viewer = fixture.user("viewer", false).await;
    let operator = fixture.user("operator", true).await;
    let stranger = insert_auth_user(&pool, "stranger").await;
    let ticket = fixture.started(RepoOpKind::AgentBackup).await;
    let id = fixture.listed(&operator).await.jobs.remove(0).id;

    assert_eq!(fixture.cancel(&stranger, &id).await, StatusCode::NOT_FOUND);
    assert_eq!(
        fixture.cancel(&operator, "not-an-id").await,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        fixture.cancel(&operator, &Uuid::new_v4().to_string()).await,
        StatusCode::NOT_FOUND
    );
    assert_eq!(fixture.cancel(&viewer, &id).await, StatusCode::FORBIDDEN);
    assert_eq!(fixture.listed(&operator).await.jobs.len(), 1);

    assert_eq!(fixture.cancel(&operator, &id).await, StatusCode::ACCEPTED);
    assert_eq!(fixture.listed(&operator).await.jobs.len(), 0);
    let locked = ticket
        .lock_repository(&pool, &fixture.state.repo_lock)
        .await;
    assert!(locked.is_err(), "it never gets to run");
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_running_backup_is_cancelled_on_its_agent(pool: PgPool) {
    let fixture = Fixture::new(pool.clone()).await;
    let operator = fixture.user("operator", true).await;
    let ticket = fixture.started(RepoOpKind::AgentBackup).await;
    let _guard = ticket
        .lock_repository(&pool, &fixture.state.repo_lock)
        .await
        .unwrap();
    let job = fixture.listed(&operator).await.jobs.remove(0);
    assert_eq!(job.state, JobState::Running);
    assert!(job.can_cancel && job.started_at.is_some());

    // Not connected: the server settles it by itself.
    let mut outcomes = fixture.state.completion_bus.subscribe();
    assert_eq!(
        fixture.cancel(&operator, &job.id).await,
        StatusCode::ACCEPTED
    );
    assert!(!outcomes.try_recv().unwrap().success);

    let (tx, mut rx) = tokio::sync::mpsc::channel(4);
    let registry = &fixture.state.registry;
    registry
        .register(fixture.agent_id, tx, false, None, None)
        .await;
    assert_eq!(
        fixture.cancel(&operator, &job.id).await,
        StatusCode::ACCEPTED
    );
    assert!(matches!(
        rx.try_recv(),
        Ok(ServerToAgent::CancelBackup { repo_id }) if repo_id.0 == fixture.repo_id
    ));
}

/// An agent only stops backups, and nobody cancels the server's maintenance.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_running_check_and_maintenance_cannot_be_cancelled(pool: PgPool) {
    let fixture = Fixture::new(pool.clone()).await;
    let admin = insert_auth_user(&pool, "admin").await;
    make_admin(&pool, admin.user_id).await;
    let check = fixture.started(RepoOpKind::AgentCheck).await;
    let waits_for_nothing = fixture.listed(&admin).await.jobs.remove(0);
    assert!(waits_for_nothing.can_cancel, "it has not started yet");
    let guard = check
        .lock_repository(&pool, &fixture.state.repo_lock)
        .await
        .unwrap();

    let job = fixture.listed(&admin).await.jobs.remove(0);
    assert!(!job.can_cancel);
    assert_eq!(fixture.cancel(&admin, &job.id).await, StatusCode::CONFLICT);

    drop(guard);
    drop(check);
    let _maintenance = fixture.started(RepoOpKind::Maintenance).await;
    let job = fixture.listed(&admin).await.jobs.remove(0);
    assert!(!job.can_cancel);
    assert_eq!((job.agent_id, job.schedule_name), (None, None));
    assert_eq!(fixture.cancel(&admin, &job.id).await, StatusCode::CONFLICT);
}

#[test]
fn a_job_that_moved_on_meanwhile_is_answered_as_it_stands() {
    let backup = RepoOpKind::AgentBackup;
    let answers = [
        stop(Withdrawal::Withdrawn, &backup),
        stop(Withdrawal::Running, &backup),
        stop(Withdrawal::Running, &RepoOpKind::AgentCheck),
        stop(Withdrawal::Unknown, &backup),
    ]
    .map(|answer| answer.map_err(|e| e.to_string()));

    assert_eq!(
        answers,
        [
            Ok(false),
            Ok(true),
            Err(fixed().to_string()),
            Err(unknown().to_string()),
        ]
    );
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_failing_permission_check_is_an_error_and_not_a_no(pool: PgPool) {
    let fixture = Fixture::new(pool.clone()).await;
    let operator = fixture.user("operator", true).await;
    pool.close().await;

    let allowed = may_cancel(&fixture.state, &operator, fixture.repo_id).await;

    assert!(allowed.is_err());
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn deleting_a_schedule_takes_its_jobs_out_of_the_queue(pool: PgPool) {
    let fixture = Fixture::new(pool.clone()).await;
    let operator = fixture.user("operator", true).await;
    let _starting = fixture.started(RepoOpKind::AgentBackup).await;
    assert_eq!(fixture.listed(&operator).await.jobs.len(), 1);

    let deleted = crate::api::schedules::delete_schedule(
        State(fixture.state.clone()),
        operator.clone(),
        Path(fixture.schedule_id),
    )
    .await;

    assert!(deleted.is_ok());
    assert_eq!(fixture.listed(&operator).await.jobs.len(), 0);
}

/// A backup that runs, and a backup and a check of other schedules that wait
/// for the same agent and repository.
struct SameTarget {
    fixture: Fixture,
    pool: PgPool,
    waiting_schedule: i64,
    waiting: [JobTicket; 2],
    _running: (JobTicket, tokio::sync::OwnedMutexGuard<()>),
    agent: tokio::sync::mpsc::Receiver<ServerToAgent>,
}

impl SameTarget {
    async fn new(pool: PgPool) -> Self {
        let fixture = Fixture::new(pool.clone()).await;
        fixture.state.repo_lock.jobs().refresh_limits(&pool).await;
        let running = fixture
            .run("running", fixture.schedule_id, RepoOpKind::AgentBackup)
            .await;
        let guard = running
            .lock_repository(&pool, &fixture.state.repo_lock)
            .await
            .unwrap();
        let mut schedules = [0; 2];
        for (id, name) in schedules.iter_mut().zip(["other-backup", "other-check"]) {
            *id = insert_agent_schedule(&pool, fixture.repo_id, fixture.agent_id, name).await;
        }
        let [backup, check] = schedules;
        let waiting = [
            fixture
                .run("waiting-backup", backup, RepoOpKind::AgentBackup)
                .await,
            fixture
                .run("waiting-check", check, RepoOpKind::AgentCheck)
                .await,
        ];
        let (tx, agent) = tokio::sync::mpsc::channel(8);
        let registry = &fixture.state.registry;
        registry
            .register(fixture.agent_id, tx, false, None, None)
            .await;
        Self {
            fixture,
            pool,
            waiting_schedule: backup,
            waiting,
            _running: (running, guard),
            agent,
        }
    }

    /// The runs whose report still waits for them to start.
    async fn pending(&self) -> Vec<String> {
        sqlx::query_scalar!(
            "SELECT run_id AS \"run_id!\" FROM backup_reports WHERE status = 'pending' ORDER BY \
             run_id"
        )
        .fetch_all(&self.pool)
        .await
        .unwrap()
    }

    fn queued(&self) -> Vec<String> {
        let jobs = self.fixture.state.repo_lock.jobs();
        let mut runs: Vec<_> = jobs
            .unsent_runs(self.fixture.agent_id)
            .into_iter()
            .map(|(run_id, _)| run_id)
            .collect();
        runs.sort();
        runs
    }
}

impl Fixture {
    /// A queued job of `schedule_id`, with the pending report of its run.
    async fn run(&self, run_id: &str, schedule_id: i64, kind: RepoOpKind) -> JobTicket {
        db::insert_automatic_backup_pending(
            &self.state.pool,
            self.agent_id,
            self.repo_id,
            schedule_id,
            run_id,
            Timestamp::now(),
        )
        .await
        .unwrap();
        let spec = JobSpec {
            schedule_id: Some(schedule_id),
            run_id: Some(run_id.to_owned()),
            ..self.spec(kind).await
        };
        self.state.repo_lock.jobs().join(spec).unwrap()
    }
}

/// The others are runs of their own, which nobody asked to stop - not when
/// the cancel is sent, and not when the agent answers it either.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn cancelling_a_running_backup_leaves_other_jobs_waiting(pool: PgPool) {
    let mut same = SameTarget::new(pool).await;
    let operator = same.fixture.user("operator", true).await;
    let id = same
        .fixture
        .listed(&operator)
        .await
        .jobs
        .into_iter()
        .find(|job| job.state == JobState::Running)
        .unwrap()
        .id;
    let others = ["waiting-backup", "waiting-check"];

    assert_eq!(
        same.fixture.cancel(&operator, &id).await,
        StatusCode::ACCEPTED
    );
    assert!(matches!(
        same.agent.try_recv(),
        Ok(ServerToAgent::CancelBackup { .. })
    ));
    assert_eq!(same.queued(), others);
    assert_eq!(same.pending().await, others);

    let (state, agent_id) = (&same.fixture.state, same.fixture.agent_id);
    let answered = stopped_backup::Announce::Always;
    stopped_backup::cancel(state, agent_id, same.fixture.repo_id, answered)
        .await
        .unwrap();
    assert_eq!(same.queued(), others);
    assert_eq!(same.pending().await, others);
}

/// Cancelling a schedule whose backup only waits must not stop the backup of
/// another schedule, nor announce its end.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn cancelling_a_waiting_schedule_leaves_the_running_one_alone(pool: PgPool) {
    let mut same = SameTarget::new(pool).await;
    let operator = same.fixture.user("operator", true).await;
    make_admin(&same.pool, operator.user_id).await;
    let mut outcomes = same.fixture.state.completion_bus.subscribe();

    crate::api::schedules::cancel_running_backup(
        State(same.fixture.state.clone()),
        operator,
        Path(same.waiting_schedule),
    )
    .await
    .unwrap();

    assert_eq!(same.queued(), ["waiting-check"]);
    assert_eq!(same.pending().await, ["running", "waiting-check"]);
    assert!(same.agent.try_recv().is_err(), "nothing for it to stop");
    assert!(outcomes.try_recv().is_err(), "the other backup goes on");
    let [backup, _check] = &same.waiting;
    let turn = backup.turn().await;
    assert_eq!(turn, Err(crate::job_queue::NotAdmitted::Withdrawn));
}

impl Fixture {
    /// Has the agent running the backup `run_id`, as its reports say.
    async fn backup_on_agent(&self, run_id: &str) {
        let (pool, now) = (&self.state.pool, Timestamp::now());
        let schedule = Some(self.schedule_id);
        db::insert_backup_pending(pool, self.agent_id, self.repo_id, schedule, run_id, now)
            .await
            .unwrap();
        db::insert_backup_started(
            pool,
            self.agent_id,
            self.repo_id,
            schedule,
            now,
            None,
            Some(run_id),
        )
        .await
        .unwrap();
    }

    /// Has the agent running a check, whose run is on record if `run_id` is
    /// given.
    async fn check_on_agent(&self, run_id: Option<&str>) {
        let pool = &self.state.pool;
        sqlx::query!(
            "UPDATE schedules SET schedule_type = $2 WHERE id = $1",
            self.schedule_id,
            ScheduleType::Check.to_string(),
        )
        .execute(pool)
        .await
        .unwrap();
        if let Some(run_id) = run_id {
            let run = db::PendingRun {
                agent_id: self.agent_id,
                repo_id: self.repo_id,
                schedule_id: Some(self.schedule_id),
                run_id,
                triggered_at: Timestamp::now(),
            };
            db::open_checks::insert(pool, run, db::PendingTrigger::Manual)
                .await
                .unwrap();
            db::open_checks::set_sent(pool, run_id, self.agent_id, self.repo_id, true)
                .await
                .unwrap();
        }
        let job = db::repo_jobs::NewRepoJob {
            agent_id: self.agent_id,
            repo_id: self.repo_id,
            kind: crate::repo_jobs::RepoJobKind::Check,
            request_id: None,
            agent_instance: None,
        };
        db::repo_jobs::insert(pool, job).await.unwrap();
    }
}

/// The server restarted, so its queue is empty, but the agent carries on.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_backup_the_queue_lost_is_listed_and_can_be_cancelled(pool: PgPool) {
    let fixture = Fixture::new(pool.clone()).await;
    let operator = fixture.user("operator", true).await;
    let viewer = fixture.user("viewer", false).await;
    let stranger = insert_auth_user(&pool, "stranger").await;
    fixture.backup_on_agent("carried-on").await;

    let job = fixture.listed(&operator).await.jobs.remove(0);
    assert_eq!(job.kind, RepoOpKind::AgentBackup);
    assert_eq!(job.state, JobState::Running);
    assert_eq!(job.origin, JobOrigin::Manual);
    assert_eq!(job.repo_name, "queued-repo");
    assert_eq!(job.repo_host.as_deref(), Some("storage.local"));
    assert_eq!(job.hostname.as_deref(), Some("queued-host"));
    assert_eq!(job.schedule_name.as_deref(), Some("queued-schedule"));
    assert!(job.can_cancel && job.started_at.is_some());
    assert_eq!(fixture.listed(&operator).await.jobs.remove(0).id, job.id);
    assert_eq!(fixture.listed(&stranger).await.jobs, []);
    assert_eq!(
        fixture.cancel(&stranger, &job.id).await,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        fixture.cancel(&viewer, &job.id).await,
        StatusCode::FORBIDDEN
    );

    let (tx, mut agent) = tokio::sync::mpsc::channel(4);
    let registry = &fixture.state.registry;
    registry
        .register(fixture.agent_id, tx, false, None, None)
        .await;
    assert_eq!(
        fixture.cancel(&operator, &job.id).await,
        StatusCode::ACCEPTED
    );
    assert!(matches!(
        agent.try_recv(),
        Ok(ServerToAgent::CancelBackup { repo_id }) if repo_id == RepoId(fixture.repo_id)
    ));

    let answered = stopped_backup::Announce::Always;
    stopped_backup::cancel(&fixture.state, fixture.agent_id, fixture.repo_id, answered)
        .await
        .unwrap();
    assert_eq!(fixture.listed(&operator).await.jobs, []);
    assert_eq!(
        fixture.cancel(&operator, &job.id).await,
        StatusCode::NOT_FOUND
    );
}

/// The queue still holds the first backup, so only the other one is added.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_running_job_the_queue_holds_is_listed_once(pool: PgPool) {
    let fixture = Fixture::new(pool.clone()).await;
    let operator = fixture.user("operator", true).await;
    let held = fixture
        .run("held", fixture.schedule_id, RepoOpKind::AgentBackup)
        .await;
    let _guard = held
        .lock_repository(&pool, &fixture.state.repo_lock)
        .await
        .unwrap();
    db::insert_backup_started(
        &pool,
        fixture.agent_id,
        fixture.repo_id,
        Some(fixture.schedule_id),
        Timestamp::now(),
        None,
        Some("held"),
    )
    .await
    .unwrap();
    assert_eq!(fixture.listed(&operator).await.jobs.len(), 1);

    fixture.backup_on_agent("carried-on").await;
    assert_eq!(fixture.listed(&operator).await.jobs.len(), 2);
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_check_the_queue_lost_is_listed_but_cannot_be_cancelled(pool: PgPool) {
    let fixture = Fixture::new(pool.clone()).await;
    let operator = fixture.user("operator", true).await;
    fixture.check_on_agent(Some("carried-on")).await;

    let job = fixture.listed(&operator).await.jobs.remove(0);
    assert_eq!(job.kind, RepoOpKind::AgentCheck);
    assert_eq!(job.state, JobState::Running);
    assert_eq!(job.origin, JobOrigin::Manual);
    assert_eq!(job.schedule_id, Some(fixture.schedule_id));
    assert!(!job.can_cancel);
    assert_eq!(
        fixture.cancel(&operator, &job.id).await,
        StatusCode::CONFLICT
    );
}

/// Without a run on record it is the check the queue has running there, or
/// else one of its own that no schedule is known for.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_check_without_a_run_is_matched_by_what_runs(pool: PgPool) {
    let fixture = Fixture::new(pool.clone()).await;
    let operator = fixture.user("operator", true).await;
    fixture.check_on_agent(None).await;

    let job = fixture.listed(&operator).await.jobs.remove(0);
    assert_eq!(job.origin, JobOrigin::Schedule);
    assert_eq!(job.schedule_id, None);

    let held = fixture.started(RepoOpKind::AgentCheck).await;
    assert_eq!(fixture.listed(&operator).await.jobs.len(), 2);
    let _guard = held
        .lock_repository(&pool, &fixture.state.repo_lock)
        .await
        .unwrap();
    assert_eq!(fixture.listed(&operator).await.jobs.len(), 1);
}
