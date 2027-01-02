// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use serde_json::Value;
use shared::mounts::MountStatus;
use sqlx::PgPool;

use super::*;
use crate::{
    mounts::tests::Fixture,
    test_support::{
        TEST_CLIENT_IP, assert_audited, insert_auth_user, insert_test_repo, make_admin,
    },
};

fn request(agent_id: i64) -> MountArchiveRequest {
    MountArchiveRequest {
        agent_id,
        archive_name: None,
        mount_point: None,
        idle_timeout_minutes: None,
    }
}

async fn admin(fixture: &Fixture) -> AuthUser {
    let admin = insert_auth_user(&fixture.state.pool, "admin").await;
    make_admin(&fixture.state.pool, admin.user_id).await;
    admin
}

/// A user who sees the fixture's agent and may do with its repository what
/// `can_extract` says.
async fn viewer(fixture: &Fixture, name: &str, can_extract: bool) -> AuthUser {
    user_with(fixture, name, true, can_extract).await
}

async fn user_with(fixture: &Fixture, name: &str, can_view: bool, can_extract: bool) -> AuthUser {
    let user = insert_auth_user(&fixture.state.pool, name).await;
    db::upsert_repo_permission(
        &fixture.state.pool,
        &db::UpsertRepoPermissionParams {
            user_id: user.user_id,
            repo_id: fixture.repo_id,
            can_view,
            can_backup: false,
            can_modify_schedules: false,
            can_extract,
            can_delete: false,
        },
    )
    .await
    .unwrap();
    user
}

async fn mount(
    fixture: &Fixture,
    user: &AuthUser,
    request: MountArchiveRequest,
) -> Result<ArchiveMount, ApiError> {
    mount_archive(
        State(fixture.state.clone()),
        user.clone(),
        TEST_CLIENT_IP,
        Path(fixture.repo_id),
        ApiJson(request),
    )
    .await
    .map(|(status, Json(mount))| {
        assert_eq!(status, StatusCode::ACCEPTED);
        mount
    })
}

async fn unmount(fixture: &Fixture, user: &AuthUser, id: &str) -> Result<StatusCode, ApiError> {
    let state = State(fixture.state.clone());
    unmount_archive(state, user.clone(), TEST_CLIENT_IP, Path(id.to_owned())).await
}

async fn listed(fixture: &Fixture, user: &AuthUser) -> Vec<ArchiveMount> {
    let Json(mounts) = list_mounts(State(fixture.state.clone()), user.clone())
        .await
        .unwrap();
    mounts
}

fn refusal<T: std::fmt::Debug>(result: Result<T, ApiError>) -> (StatusCode, String) {
    let error = result.unwrap_err();
    let message = error.to_string();
    let response = axum::response::IntoResponse::into_response(error);
    (response.status(), message)
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn mounting_and_unmounting_are_audited(pool: PgPool) {
    let fixture = Fixture::new(pool).await;
    let user = viewer(&fixture, "alice", true).await;
    let target = Some(AuditTarget::Repo(fixture.repo_id));

    let started = mount(&fixture, &user, request(fixture.agent_id)).await;
    let started = started.unwrap();
    assert_eq!(started.requested_by.as_deref(), Some("alice"));
    assert_eq!(started.idle_timeout_minutes, 30);
    let entry = assert_audited(&fixture.state.pool, "mount_archive", target).await;
    assert_eq!(
        entry.event,
        AuditEvent::MountArchive {
            archive: None,
            mount_point: None,
            hostname: "web-01".to_owned(),
        }
    );
    assert_eq!(
        listed(&fixture, &user).await,
        std::slice::from_ref(&started)
    );

    let asked = unmount(&fixture, &user, &started.id).await.unwrap();
    assert_eq!(asked, StatusCode::ACCEPTED);
    let entry = assert_audited(&fixture.state.pool, "unmount_archive", target).await;
    assert_eq!(
        entry.event,
        AuditEvent::UnmountArchive {
            archive: None,
            hostname: "web-01".to_owned(),
            reason: UnmountReason::Requested,
        }
    );
    let shown = listed(&fixture, &user).await.pop().unwrap();
    assert_eq!(shown.status, MountStatus::Unmounting);
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn only_who_may_extract_can_mount_or_unmount(pool: PgPool) {
    let fixture = Fixture::new(pool).await;
    let viewer = viewer(&fixture, "bob", false).await;
    let refused = mount(&fixture, &viewer, request(fixture.agent_id)).await;
    assert_eq!(refusal(refused).0, StatusCode::FORBIDDEN);

    let mounted = fixture.mount().await;
    let refused = unmount(&fixture, &viewer, &mounted.id).await;
    assert_eq!(refusal(refused).0, StatusCode::FORBIDDEN);
    // A viewer of the repository does see it; a stranger does not.
    assert_eq!(listed(&fixture, &viewer).await.len(), 1);
    let stranger = insert_auth_user(&fixture.state.pool, "eve").await;
    assert_eq!(listed(&fixture, &stranger).await, []);

    let admin = admin(&fixture).await;
    let missing = unmount(&fixture, &admin, "no-such-mount").await;
    assert_eq!(refusal(missing).0, StatusCode::NOT_FOUND);
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_mount_on_a_hidden_agent_looks_like_no_mount(pool: PgPool) {
    let fixture = Fixture::new(pool).await;
    let mounted = fixture.mount().await;
    // May extract from the repository, but not see it, nor who backs up to it.
    let user = user_with(&fixture, "mallory", false, true).await;
    assert_eq!(listed(&fixture, &user).await, []);

    let hidden = refusal(unmount(&fixture, &user, &mounted.id).await);
    assert_eq!(hidden.0, StatusCode::NOT_FOUND);
    let unknown = refusal(unmount(&fixture, &user, "no-such-mount").await);
    assert_eq!(hidden, unknown);

    let admin = admin(&fixture).await;
    let shown = listed(&fixture, &admin).await.pop().unwrap();
    assert_eq!(shown.status, mounted.status);
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn an_unmount_of_a_failed_mount_is_no_audited_event(pool: PgPool) {
    let fixture = Fixture::new(pool).await;
    let admin = admin(&fixture).await;
    let started = mount(&fixture, &admin, request(fixture.agent_id)).await;
    let id = started.unwrap().id;
    mounts::failed(&fixture.state, fixture.agent_id, &id, "no /dev/fuse").await;
    unmount(&fixture, &admin, &id).await.unwrap();
    assert_eq!(listed(&fixture, &admin).await, []);
    let target = Some(AuditTarget::Repo(fixture.repo_id));
    assert_audited(&fixture.state.pool, "mount_archive", target).await;
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_place_of_ones_own_takes_an_admin_and_a_plain_path(pool: PgPool) {
    let mut fixture = Fixture::new(pool).await;
    let at = |place: &str| MountArchiveRequest {
        mount_point: Some(place.to_owned()),
        ..request(fixture.agent_id)
    };
    let asked = at("/srv/mnt/");
    let bad = ["/", "srv/mnt", "/srv/../etc"].map(at);

    let user = viewer(&fixture, "alice", true).await;
    let refused = mount(&fixture, &user, asked.clone()).await;
    assert_eq!(refusal(refused).0, StatusCode::FORBIDDEN);

    let admin = admin(&fixture).await;
    for request in bad {
        let (status, message) = refusal(mount(&fixture, &admin, request).await);
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(message.contains("invalid mount point"), "{message}");
    }
    assert_eq!(fixture.sent(), Vec::<Value>::new());
    mount(&fixture, &admin, asked).await.unwrap();
    let place = fixture.sent().pop().and_then(|sent| asked_place(&sent));
    assert!(place.unwrap().starts_with("/srv/mnt"));
}

/// Where a message to the agent asks for the mount.
fn asked_place(message: &Value) -> Option<String> {
    message
        .pointer("/payload/mount_point")?
        .as_str()
        .map(str::to_owned)
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_request_that_cannot_work_never_reaches_the_agent(pool: PgPool) {
    let mut fixture = Fixture::new(pool).await;
    let admin = admin(&fixture).await;
    let agent_id = fixture.agent_id;

    let too_short = MountArchiveRequest {
        idle_timeout_minutes: Some(1),
        ..request(agent_id)
    };
    let (status, message) = refusal(mount(&fixture, &admin, too_short).await);
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(message.contains("from 5 to 240 minutes"), "{message}");

    let unknown = MountArchiveRequest {
        archive_name: Some("monday".to_owned()),
        ..request(agent_id)
    };
    let (status, _) = refusal(mount(&fixture, &admin, unknown.clone()).await);
    assert_eq!(status, StatusCode::NOT_FOUND);

    let stranger = db::insert_agent(&fixture.state.pool, "db-01", None, "h", None, None).await;
    let other = request(stranger.unwrap().id);
    let (status, message) = refusal(mount(&fixture, &admin, other).await);
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        message.contains("db-01 has no schedule for nas"),
        "{message}"
    );
    assert_eq!(fixture.sent(), Vec::<Value>::new());

    // With the archive on record it is mounted.
    record_archive(&fixture, "monday").await;
    let started = mount(&fixture, &admin, unknown).await.unwrap();
    assert_eq!(started.archive_name.as_deref(), Some("monday"));
}

async fn record_archive(fixture: &Fixture, name: &str) {
    let now = shared::time::Timestamp::now();
    db::insert_backup_report(
        &fixture.state.pool,
        &db::InsertReportParams {
            agent_id: fixture.agent_id,
            repo_id: fixture.repo_id,
            schedule_id: None,
            started_at: now,
            finished_at: now,
            status: shared::types::BackupStatus::Success,
            original_size: 0,
            compressed_size: 0,
            deduplicated_size: 0,
            repo_unique_csize: 0,
            files_processed: 0,
            duration_secs: 0,
            error_message: None,
            warnings: Vec::new(),
            borg_version: None,
            matched: true,
            archive_name: Some(name.to_owned()),
            borg_command: None,
            run_id: None,
            failed_command_source: None,
        },
    )
    .await
    .unwrap();
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn mounts_of_other_repositories_stay_out_of_the_way(pool: PgPool) {
    let fixture = Fixture::new(pool).await;
    let other = insert_test_repo(&fixture.state, "other").await;
    fixture.mount().await;
    assert!(fixture.state.repo_lock.try_acquire(other).await.is_some());
}

async fn choose_for_server_backup(fixture: &Fixture, repo_ids: &[i64]) {
    db::server_backup::update_settings(
        &fixture.state.pool,
        db::server_backup::SettingsUpdate {
            enabled: false,
            cron_expression: "0 3 * * *",
            keep_daily: 7,
            keep_weekly: 4,
            keep_monthly: 6,
            next_run_at: None,
            repo_ids,
        },
    )
    .await
    .unwrap();
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn mounting_all_archives_takes_an_admin_where_server_backups_may_be(pool: PgPool) {
    let mut fixture = Fixture::new(pool).await;
    let user = viewer(&fixture, "alice", true).await;
    let whole = request(fixture.agent_id);

    choose_for_server_backup(&fixture, &[fixture.repo_id]).await;
    let (status, message) = refusal(mount(&fixture, &user, whole.clone()).await);
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(message.contains("name a single archive"), "{message}");

    // No longer chosen, but what was written there still is.
    db::server_backup::start_run(&fixture.state.pool, fixture.repo_id)
        .await
        .unwrap();
    choose_for_server_backup(&fixture, &[]).await;
    let (status, _) = refusal(mount(&fixture, &user, whole.clone()).await);
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(fixture.sent(), Vec::<Value>::new());

    record_archive(&fixture, "monday").await;
    let single = MountArchiveRequest {
        archive_name: Some("monday".to_owned()),
        ..whole
    };
    mount(&fixture, &user, single).await.unwrap();
}

/// A repository copy once took the server's backups along, so the target
/// holds them without having been chosen for them.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn mounting_all_archives_takes_an_admin_where_a_copy_put_a_server_backup(pool: PgPool) {
    let fixture = Fixture::new(pool).await;
    let pool = &fixture.state.pool;
    let user = viewer(&fixture, "alice", true).await;
    let source = insert_test_repo(&fixture.state, "copied-from").await;
    let target = fixture.repo_id;
    sqlx::query!(
        "INSERT INTO repo_copies (repo_id, target_repo_id, enabled, after_backup, \
         cron_expression) VALUES ($1, $2, false, false, '0 5 * * *')",
        source,
        target,
    )
    .execute(pool)
    .await
    .unwrap();
    let copied = async |name: &str| {
        sqlx::query!(
            "INSERT INTO repo_copy_archives (repo_id, archive_id, archive_name) VALUES ($1, $2, \
             $2)",
            source,
            name,
        )
        .execute(pool)
        .await
        .unwrap();
        db::server_backup::may_hold_server_backups(pool, target)
            .await
            .unwrap()
    };

    assert!(!copied("web-1-s3-2026").await);
    assert!(copied("assimilate-server:2026").await);
    let (status, _) = refusal(mount(&fixture, &user, request(fixture.agent_id)).await);
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn an_admin_may_mount_all_archives_beside_server_backups(pool: PgPool) {
    let fixture = Fixture::new(pool).await;
    let admin = admin(&fixture).await;
    choose_for_server_backup(&fixture, &[fixture.repo_id]).await;
    let mounted = mount(&fixture, &admin, request(fixture.agent_id)).await;
    assert_eq!(mounted.unwrap().archive_name, None);
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_server_backup_named_in_the_body_is_not_mounted(pool: PgPool) {
    let mut fixture = Fixture::new(pool).await;
    let admin = admin(&fixture).await;
    for name in ["assimilate-server:2026", "{user:.0}assimilate-server:2026"] {
        // Even if an agent claims to have written it.
        record_archive(&fixture, name).await;
        let asked = MountArchiveRequest {
            archive_name: Some(name.to_owned()),
            ..request(fixture.agent_id)
        };
        let (status, _) = refusal(mount(&fixture, &admin, asked).await);
        assert_eq!(status, StatusCode::FORBIDDEN, "{name}");
    }
    assert_eq!(fixture.sent(), Vec::<Value>::new());
}
