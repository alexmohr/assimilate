// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use shared::server_backup::{RecoveryKitState, ServerBackupHealth};
use sqlx::PgPool;

use super::*;
use crate::{
    api::auth::AuthUser,
    server_backup::kit::tests::TEST_WORK,
    test_support::{
        TEST_CLIENT_IP, assert_audited, build_test_state, insert_auth_user, insert_test_repo,
        make_admin,
    },
};

const PASSPHRASE: &str = "correct horse battery";

async fn setup(pool: PgPool) -> (AppState, AuthUser, i64) {
    let state = build_test_state(pool, b"server-backup-api-tests");
    let admin = insert_auth_user(&state.pool, "alice").await;
    make_admin(&state.pool, admin.user_id).await;
    let repo_id = insert_test_repo(&state, "vault").await;
    (state, admin, repo_id)
}

fn settings(repo_ids: Vec<i64>) -> UpdateServerBackupRequest {
    UpdateServerBackupRequest {
        enabled: true,
        cron_expression: "0 3 * * *".to_owned(),
        keep_daily: 7,
        keep_weekly: 4,
        keep_monthly: 6,
        repo_ids,
    }
}

async fn update(
    state: &AppState,
    admin: &AuthUser,
    request: UpdateServerBackupRequest,
) -> Result<ServerBackupResponse, ApiError> {
    update_server_backup(
        State(state.clone()),
        RequireAdmin(admin.clone()),
        TEST_CLIENT_IP,
        ApiJson(request),
    )
    .await
    .map(|Json(response)| response)
}

fn bad_request(result: Result<ServerBackupResponse, ApiError>) -> String {
    let Err(ApiError::BadRequest(message)) = result else {
        panic!("expected a bad request, got {result:?}");
    };
    message
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn an_admin_chooses_when_and_where(pool: PgPool) {
    let (state, admin, repo_id) = setup(pool).await;
    let get = async || {
        get_server_backup(State(state.clone()), RequireAdmin(admin.clone()))
            .await
            .unwrap()
            .0
    };
    let before = get().await;
    assert!(!before.enabled);
    assert_eq!(before.health, ServerBackupHealth::NeverBackedUp);

    let after = update(&state, &admin, settings(vec![repo_id]))
        .await
        .unwrap();

    assert!(after.enabled);
    assert!(after.next_run_at.is_some());
    assert!(after.repos.iter().all(|repo| repo.selected));
    assert_audited(&state.pool, "set_server_backup", None).await;
    assert_eq!(get().await.next_run_at, after.next_run_at);

    let mut off = settings(Vec::new());
    off.enabled = false;
    let off = update(&state, &admin, off).await.unwrap();
    assert_eq!(off.next_run_at, None);
    assert!(off.repos.iter().all(|repo| !repo.selected));
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn settings_that_would_not_protect_the_server_are_refused(pool: PgPool) {
    let (state, admin, repo_id) = setup(pool).await;
    let refused = async |change: fn(&mut UpdateServerBackupRequest)| {
        let mut request = settings(vec![repo_id]);
        change(&mut request);
        bad_request(update(&state, &admin, request).await)
    };

    refused(|request| request.cron_expression = "whenever".to_owned()).await;
    assert!(
        refused(|request| request.keep_weekly = -1)
            .await
            .contains("keep count")
    );
    assert!(
        refused(|request| request.keep_daily = MAX_KEEP_COUNT + 1)
            .await
            .contains("keep count")
    );
    assert!(
        refused(|request| request.repo_ids.clear())
            .await
            .contains("at least one")
    );
    assert!(
        refused(|request| request.repo_ids = vec![987_654])
            .await
            .contains("987654")
    );

    sqlx::query!("UPDATE repos SET encryption = 'none'")
        .execute(&state.pool)
        .await
        .unwrap();
    assert!(refused(|_| {}).await.starts_with("vault: "));
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_backup_is_started_and_stopped_by_hand(pool: PgPool) {
    let (state, admin, repo_id) = setup(pool).await;
    let run = async || {
        run_server_backup(
            State(state.clone()),
            RequireAdmin(admin.clone()),
            TEST_CLIENT_IP,
        )
        .await
    };
    let cancel = async || {
        cancel_server_backup(
            State(state.clone()),
            RequireAdmin(admin.clone()),
            TEST_CLIENT_IP,
        )
        .await
    };
    assert!(
        matches!(run().await, Err(ApiError::Conflict(_))),
        "nothing chosen"
    );
    assert!(
        matches!(cancel().await, Err(ApiError::Conflict(_))),
        "nothing running"
    );

    update(&state, &admin, settings(vec![repo_id]))
        .await
        .unwrap();
    // Holding the repository keeps the backup from getting anywhere.
    let _busy = state.repo_lock.acquire(repo_id).await;
    let running = state
        .server_backup
        .try_start(&state.shutdown_token)
        .unwrap();
    assert!(
        matches!(run().await, Err(ApiError::Conflict(_))),
        "one at a time"
    );
    assert_eq!(cancel().await.unwrap(), StatusCode::ACCEPTED);
    assert_audited(&state.pool, "cancel_server_backup", None).await;
    drop(running);

    assert_eq!(run().await.unwrap(), StatusCode::ACCEPTED);
    assert_audited(&state.pool, "run_server_backup", None).await;
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn an_exported_kit_opens_with_its_passphrase_and_is_never_stored(pool: PgPool) {
    let (state, admin, repo_id) = setup(pool).await;
    let export_with = async |passphrase: &str| {
        let actor = Actor::new(&admin, TEST_CLIENT_IP);
        export(&state, actor, passphrase.to_owned(), TEST_WORK).await
    };
    let kit_state = async || status::response(&state).await.unwrap().recovery_kit.state;
    assert!(matches!(
        export_with(PASSPHRASE).await,
        Err(ApiError::Conflict(_))
    ));

    update(&state, &admin, settings(vec![repo_id]))
        .await
        .unwrap();
    assert!(matches!(
        export_with("short").await,
        Err(ApiError::BadRequest(_))
    ));
    assert_eq!(kit_state().await, RecoveryKitState::Missing);

    let exported = export_with(PASSPHRASE).await.unwrap();

    assert!(exported.file_name.starts_with("assimilate-recovery-kit-"));
    let contents = kit::open(&exported.content, PASSPHRASE).unwrap();
    assert_eq!(contents.secret_key, state.secret_key.as_str());
    assert_eq!(contents.repos.first().unwrap().passphrase, "secret");
    assert_audited(&state.pool, "export_recovery_kit", None).await;
    assert_eq!(kit_state().await, RecoveryKitState::Current);

    // Turning the backup into another repository needs another kit.
    let other = insert_test_repo(&state, "other").await;
    update(&state, &admin, settings(vec![repo_id, other]))
        .await
        .unwrap();
    assert_eq!(kit_state().await, RecoveryKitState::Outdated);
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn the_export_endpoint_refuses_a_short_passphrase(pool: PgPool) {
    let (state, admin, repo_id) = setup(pool).await;
    update(&state, &admin, settings(vec![repo_id]))
        .await
        .unwrap();
    let request = ExportRecoveryKitRequest {
        passphrase: "short".to_owned(),
    };

    let result = export_recovery_kit(
        State(state),
        RequireAdmin(admin),
        TEST_CLIENT_IP,
        ApiJson(request),
    )
    .await;

    assert!(matches!(result, Err(ApiError::BadRequest(_))));
}

#[test]
fn only_a_weak_passphrase_is_the_exporters_mistake() {
    assert!(matches!(
        export_error(&KitError::WeakPassphrase),
        ApiError::BadRequest(_)
    ));
    assert!(matches!(
        export_error(&KitError::Malformed),
        ApiError::Internal(_)
    ));
}
