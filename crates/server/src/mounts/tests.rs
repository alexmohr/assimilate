// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use serde_json::{Value, json};
use sqlx::PgPool;
use tokio::sync::mpsc;

use super::*;
use crate::{
    repo_jobs::RepoJobKind,
    test_support::{
        audit_events, build_test_state, insert_agent_schedule, insert_test_repo, jobs_on_record,
    },
};

/// An agent that backs up into a repository, and what the server sent it.
pub(crate) struct Fixture {
    pub(crate) state: AppState,
    pub(crate) repo_id: i64,
    pub(crate) agent_id: i64,
    sent: mpsc::Receiver<ServerToAgent>,
}

impl Fixture {
    pub(crate) async fn new(pool: PgPool) -> Self {
        let state = build_test_state(pool, b"mounts-test-secret-key");
        let repo_id = insert_test_repo(&state, "nas").await;
        let agent_id = db::insert_agent(&state.pool, "web-01", None, "hash", None, None)
            .await
            .unwrap()
            .id;
        insert_agent_schedule(&state.pool, repo_id, agent_id, "nightly").await;
        let (tx, sent) = mpsc::channel(8);
        state
            .registry
            .register(agent_id, tx, false, None, None)
            .await;
        Self {
            state,
            repo_id,
            agent_id,
            sent,
        }
    }

    pub(crate) async fn start(&self) -> Result<ArchiveMount, ApiError> {
        start(
            &self.state,
            NewMount {
                repo_id: self.repo_id,
                repo_name: "nas".to_owned(),
                agent_id: self.agent_id,
                hostname: "web-01".to_owned(),
                archive_name: Some("monday".to_owned()),
                mount_point: None,
                idle_timeout: IdleTimeout::default(),
                requested_by: "alice".to_owned(),
            },
        )
        .await
    }

    /// Starts a mount and has the agent report it mounted.
    pub(crate) async fn mount(&self) -> ArchiveMount {
        let mount = self.start().await.unwrap();
        let place = "/run/mnt".to_owned();
        mounted(&self.state, self.agent_id, mount.id.clone(), place).await;
        self.state.registry.mounts().get(&mount.id).unwrap()
    }

    /// What the server sent the agent since the last look.
    pub(crate) fn sent(&mut self) -> Vec<Value> {
        std::iter::from_fn(|| self.sent.try_recv().ok())
            .map(|message| serde_json::to_value(message).unwrap())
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

    fn statuses(&self) -> Vec<MountStatus> {
        let mounts = self.state.registry.mounts().list();
        mounts.into_iter().map(|mount| mount.status).collect()
    }

    /// `mount` as the agent lists it on connecting.
    fn listed(&self, id: &str, mount_point: Option<&str>) -> AgentMount {
        AgentMount {
            request_id: id.to_owned(),
            repo_id: RepoId(self.repo_id),
            archive_name: Some("monday".to_owned()),
            mount_point: mount_point.map(str::to_owned),
            idle_timeout_minutes: 45,
        }
    }

    async fn reconnect(&self, listed: Vec<AgentMount>) {
        self.state.registry.mounts().lose_sight_of(self.agent_id);
        reconcile(&self.state, self.agent_id, "web-01", listed).await;
    }
}

fn later(by: Duration) -> Instant {
    Instant::now().checked_add(by).unwrap()
}

fn unmount_message(id: &str) -> Value {
    json!({ "type": "UnmountArchive", "payload": { "request_id": id } })
}

fn ended_by(reason: UnmountReason) -> AuditEvent {
    AuditEvent::UnmountArchive {
        archive: Some("monday".to_owned()),
        hostname: "web-01".to_owned(),
        reason,
    }
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_mount_keeps_the_repository_until_it_ends(pool: PgPool) {
    let mut fixture = Fixture::new(pool).await;
    let mount = fixture.start().await.unwrap();
    assert_eq!(mount.status, MountStatus::Mounting);
    assert_eq!(
        fixture.sent(),
        [json!({
            "type": "MountArchive",
            "payload": {
                "request_id": mount.id,
                "repo_id": fixture.repo_id,
                "archive_name": "monday",
                "mount_point": null,
                "idle_timeout_minutes": 30,
            },
        })]
    );

    let place = "/run/mnt".to_owned();
    mounted(&fixture.state, fixture.agent_id, mount.id.clone(), place).await;
    let shown = fixture.state.registry.mounts().get(&mount.id).unwrap();
    assert_eq!(shown.status, MountStatus::Mounted);
    assert_eq!(shown.mount_point.as_deref(), Some("/run/mnt"));
    let op = fixture.state.repo_op_tracker.get(fixture.repo_id).await;
    assert_eq!(op.map(|op| op.kind), Some(RepoOpKind::Mount));
    assert!(!fixture.repo_is_free().await);
    assert_eq!(
        jobs_on_record(&fixture.state.pool, fixture.agent_id).await,
        [RepoJobKind::Mount]
    );

    let idle = UnmountReason::Idle;
    unmounted(&fixture.state, fixture.agent_id, &mount.id, idle).await;
    assert_eq!(fixture.statuses(), Vec::new());
    assert_eq!(
        jobs_on_record(&fixture.state.pool, fixture.agent_id).await,
        []
    );
    assert!(fixture.repo_is_free().await);
    assert_eq!(audit_events(&fixture.state.pool).await, [ended_by(idle)]);
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn what_waits_for_the_repository_runs_once_the_mount_is_gone(pool: PgPool) {
    let fixture = Fixture::new(pool).await;
    let mount = fixture.mount().await;
    let lock = fixture.state.repo_lock.clone();
    let repo_id = fixture.repo_id;
    let backup = tokio::spawn(async move { drop(lock.acquire(repo_id).await) });
    while fixture.state.repo_lock.queued(repo_id).await == 0 {
        tokio::task::yield_now().await;
    }
    assert!(!backup.is_finished());

    let expired = UnmountReason::Expired;
    unmounted(&fixture.state, fixture.agent_id, &mount.id, expired).await;
    backup.await.unwrap();
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_mount_never_gets_in_front_of_what_uses_the_repository(pool: PgPool) {
    let fixture = Fixture::new(pool).await;
    let in_use = |result: Result<ArchiveMount, ApiError>| result.unwrap_err().to_string();

    let running = fixture.state.repo_lock.acquire(fixture.repo_id).await;
    let refusal = in_use(fixture.start().await);
    assert!(refusal.contains("nas is in use"), "{refusal}");

    // Something that waits is as good as running.
    let lock = fixture.state.repo_lock.clone();
    let repo_id = fixture.repo_id;
    let waiting = tokio::spawn(async move { lock.acquire(repo_id).await });
    while fixture.state.repo_lock.queued(repo_id).await == 0 {
        tokio::task::yield_now().await;
    }
    let refusal = in_use(fixture.start().await);
    assert!(refusal.contains("nas is in use"), "{refusal}");
    drop(running);
    drop(waiting.await.unwrap());

    // An agent whose backup outlived a server restart holds no lock here.
    let tracker = &fixture.state.repo_op_tracker;
    tracker
        .start_agent_backup(repo_id, 99, "db-01".to_owned())
        .await;
    let refusal = in_use(fixture.start().await);
    assert!(refusal.contains("nas is in use"), "{refusal}");
    tracker.clear(repo_id).await;

    fixture.mount().await;
    let shown = format!("{:?}", fixture.state.registry);
    assert!(shown.contains("/run/mnt"), "{shown}");
    let refusal = in_use(fixture.start().await);
    assert!(refusal.contains("already mounted on web-01"), "{refusal}");
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_mount_for_an_agent_that_is_gone_leaves_nothing_behind(pool: PgPool) {
    let fixture = Fixture::new(pool).await;
    fixture.state.registry.unregister(fixture.agent_id).await;
    let refusal = fixture.start().await.unwrap_err().to_string();
    assert!(refusal.contains("web-01 is not connected"), "{refusal}");
    assert_eq!(fixture.statuses(), Vec::new());
    assert!(fixture.repo_is_free().await);
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_failed_mount_frees_the_repository_and_can_be_dismissed(pool: PgPool) {
    let mut fixture = Fixture::new(pool).await;
    let mount = fixture.start().await.unwrap();
    let (state, agent_id) = (&fixture.state, fixture.agent_id);
    assert!(!failed(state, -1, &mount.id, "not mine").await);
    assert!(failed(state, agent_id, &mount.id, "no /dev/fuse").await);
    let shown = state.registry.mounts().get(&mount.id).unwrap();
    assert_eq!(shown.status, MountStatus::Failed);
    assert_eq!(shown.error_message.as_deref(), Some("no /dev/fuse"));
    assert!(fixture.repo_is_free().await);

    fixture.sent();
    stop(&fixture.state, &shown).await.unwrap();
    assert_eq!(fixture.statuses(), Vec::new());
    assert_eq!(fixture.sent(), Vec::<Value>::new());
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn an_unmount_waits_for_the_agent_to_report_it(pool: PgPool) {
    let mut fixture = Fixture::new(pool).await;
    let mount = fixture.mount().await;
    fixture.sent();
    stop_all(&fixture.state).await;
    assert_eq!(fixture.statuses(), [MountStatus::Unmounting]);
    assert_eq!(fixture.sent(), [unmount_message(&mount.id)]);
    assert!(!fixture.repo_is_free().await);

    // The user's request is on record already, so its answer is not.
    let asked = UnmountReason::Requested;
    unmounted(&fixture.state, fixture.agent_id, &mount.id, asked).await;
    assert_eq!(fixture.statuses(), Vec::new());
    assert_eq!(audit_events(&fixture.state.pool).await, []);
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn an_unmount_an_agent_cannot_hear_of_is_refused(pool: PgPool) {
    let fixture = Fixture::new(pool).await;
    let mount = fixture.mount().await;
    fixture.state.registry.unregister(fixture.agent_id).await;
    let refusal = stop(&fixture.state, &mount).await.unwrap_err().to_string();
    assert!(refusal.contains("by itself 10 minutes after"), "{refusal}");
    assert_eq!(fixture.statuses(), [MountStatus::Mounted]);
    // A reset goes on past it.
    stop_all(&fixture.state).await;
    assert_eq!(fixture.statuses(), [MountStatus::Mounted]);
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_mount_nobody_waits_for_is_undone(pool: PgPool) {
    let mut fixture = Fixture::new(pool).await;
    let place = "/mnt".to_owned();
    mounted(&fixture.state, fixture.agent_id, "gone".to_owned(), place).await;
    assert_eq!(fixture.sent(), [unmount_message("gone")]);
    // Nor is the end of one a surprise.
    let idle = UnmountReason::Idle;
    unmounted(&fixture.state, fixture.agent_id, "gone", idle).await;
    assert_eq!(audit_events(&fixture.state.pool).await, []);
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_mount_survives_a_lost_connection_only_if_the_agent_still_has_it(pool: PgPool) {
    let mut fixture = Fixture::new(pool).await;
    let mount = fixture.mount().await;
    let still = fixture.listed(&mount.id, Some("/run/mnt"));
    fixture.reconnect(vec![still.clone()]).await;
    assert_eq!(fixture.statuses(), [MountStatus::Mounted]);

    // An unmount the lost connection swallowed is asked for again.
    stop(&fixture.state, &mount).await.unwrap();
    fixture.sent();
    fixture.reconnect(vec![still]).await;
    assert_eq!(fixture.statuses(), [MountStatus::Unmounting]);
    assert_eq!(fixture.sent(), [unmount_message(&mount.id)]);

    fixture.reconnect(Vec::new()).await;
    assert_eq!(fixture.statuses(), Vec::new());
    assert!(fixture.repo_is_free().await);
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_restarted_server_takes_on_the_mounts_an_agent_lists(pool: PgPool) {
    let fixture = Fixture::new(pool).await;
    let id = uuid::Uuid::new_v4().to_string();
    let busy = fixture.state.repo_lock.acquire(fixture.repo_id).await;
    fixture
        .reconnect(vec![fixture.listed(&id, Some("/run/mnt"))])
        .await;
    let mount = fixture.state.registry.mounts().get(&id).unwrap();
    assert_eq!(mount.status, MountStatus::Mounted);
    assert_eq!(mount.repo_name, "nas");
    assert_eq!(mount.idle_timeout_minutes, 45);
    assert_eq!(mount.requested_by, None);

    // It has the repository as soon as what was there first is done.
    drop(busy);
    sweep(&fixture.state, Instant::now()).await;
    let op = fixture.state.repo_op_tracker.get(fixture.repo_id).await;
    assert_eq!(op.map(|op| op.kind), Some(RepoOpKind::Mount));
    // One that ended meanwhile takes nothing.
    take_hold(&fixture.state, "gone").await;
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_mount_an_agent_makes_up_is_not_taken_on(pool: PgPool) {
    let fixture = Fixture::new(pool).await;
    let id = uuid::Uuid::new_v4().to_string();
    let foreign = AgentMount {
        repo_id: RepoId(-1),
        ..fixture.listed(&id, None)
    };
    let made_up = fixture.listed("../etc", None);
    fixture.reconnect(vec![foreign, made_up]).await;
    assert_eq!(fixture.statuses(), Vec::new());
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_mount_nobody_reports_on_does_not_keep_the_repository(pool: PgPool) {
    let mut fixture = Fixture::new(pool).await;
    let mount = fixture.mount().await;
    fixture.sent();
    let now = Instant::now();
    let gone = Duration::from_mins(16);
    // Connected, it may live its eight hours.
    sweep(&fixture.state, later(gone)).await;
    assert_eq!(fixture.statuses(), [MountStatus::Mounted]);

    fixture
        .state
        .registry
        .mounts()
        .lose_sight_of(fixture.agent_id);
    sweep(&fixture.state, now).await;
    assert_eq!(fixture.statuses(), [MountStatus::Mounted]);
    sweep(&fixture.state, later(gone)).await;
    assert_eq!(fixture.statuses(), Vec::new());
    assert!(fixture.repo_is_free().await);
    assert_eq!(fixture.sent(), [unmount_message(&mount.id)]);
    assert_eq!(
        audit_events(&fixture.state.pool).await,
        [ended_by(UnmountReason::ConnectionLost)]
    );

    fixture.mount().await;
    sweep(&fixture.state, later(Duration::from_hours(9))).await;
    assert_eq!(fixture.statuses(), Vec::new());

    // An agent that is gone is noticed, however it went.
    fixture.mount().await;
    fixture.state.registry.unregister(fixture.agent_id).await;
    sweep(&fixture.state, now).await;
    assert_eq!(fixture.statuses(), [MountStatus::Mounted]);
    sweep(&fixture.state, later(gone)).await;
    assert_eq!(fixture.statuses(), Vec::new());
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_failed_mount_is_listed_for_an_hour(pool: PgPool) {
    let fixture = Fixture::new(pool).await;
    let mount = fixture.start().await.unwrap();
    failed(&fixture.state, fixture.agent_id, &mount.id, "no borg").await;
    let shutdown = tokio_util::sync::CancellationToken::new();
    let sweeps = tokio::spawn(run_sweeps(fixture.state.clone(), shutdown.clone()));
    tokio::time::sleep(Duration::from_millis(50)).await;
    shutdown.cancel();
    sweeps.await.unwrap();
    assert_eq!(fixture.statuses(), [MountStatus::Failed]);
    sweep(&fixture.state, later(Duration::from_hours(2))).await;
    assert_eq!(fixture.statuses(), Vec::new());
}
