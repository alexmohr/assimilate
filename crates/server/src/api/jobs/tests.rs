// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use shared::{job_queue::JobOrigin, protocol::ServerToAgent, time::Timestamp};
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
