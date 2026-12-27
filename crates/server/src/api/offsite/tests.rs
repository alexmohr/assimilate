// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use shared::offsite::OffsiteCopyOutcome;
use sqlx::PgPool;

use super::*;
use crate::{
    api::auth::AuthUser,
    test_support::{build_test_state, insert_test_repo},
};

pub(in crate::api) fn admin() -> RequireAdmin {
    RequireAdmin(AuthUser {
        user_id: 1,
        username: "admin".to_owned(),
        session_id: None,
        token: None,
    })
}

/// Settings that are valid, with an endpoint that takes no lookup.
fn request() -> UpdateOffsiteCopyRequest {
    UpdateOffsiteCopyRequest {
        enabled: true,
        endpoint: "https://9.9.9.9/".to_owned(),
        region: "us-east-1".to_owned(),
        bucket: "backups".to_owned(),
        prefix: "borg/web".to_owned(),
        access_key_id: "AKID".to_owned(),
        secret_access_key: Some("hunter2".to_owned()),
        cron_expression: "0 5 * * *".to_owned(),
        after_maintenance: true,
        max_lag_hours: Some(48),
    }
}

async fn save(
    state: &AppState,
    repo_id: i64,
    req: UpdateOffsiteCopyRequest,
) -> Result<OffsiteCopyResponse, ApiError> {
    let Json(saved) =
        update_offsite_copy(State(state.clone()), admin(), Path(repo_id), ApiJson(req)).await?;
    Ok(saved.unwrap())
}

async fn fetch(state: &AppState, repo_id: i64) -> Result<Option<OffsiteCopyResponse>, ApiError> {
    let Json(found) = get_offsite_copy(State(state.clone()), admin(), Path(repo_id)).await?;
    Ok(found)
}

async fn secret(state: &AppState, repo_id: i64) -> String {
    let row = db::offsite::get(&state.pool, repo_id)
        .await
        .unwrap()
        .unwrap();
    shared::crypto::decrypt_passphrase(&row.secret_access_key_encrypted, &state.encryption_key)
        .unwrap()
}

fn state(pool: PgPool) -> AppState {
    build_test_state(pool, b"offsite-api-test-key-material-32")
}

#[test]
fn settings_that_cannot_work_are_refused() {
    type Change = fn(&mut UpdateOffsiteCopyRequest);
    let cases: [(Change, &str); 14] = [
        (|r| r.region = String::new(), "region"),
        (|r| r.region = "eu west".to_owned(), "region"),
        (|r| r.bucket = "ab".to_owned(), "bucket"),
        (|r| r.bucket = "a/b/c".to_owned(), "bucket"),
        (|r| r.bucket = "..a".to_owned(), "bucket"),
        (|r| r.prefix = String::new(), "prefix"),
        (|r| r.prefix = "/web".to_owned(), "prefix"),
        (|r| r.prefix = "a/../b".to_owned(), "prefix"),
        (|r| r.prefix = "a b".to_owned(), "prefix"),
        (|r| r.access_key_id = "a b".to_owned(), "access_key_id"),
        (
            |r| r.secret_access_key = Some(String::new()),
            "secret_access_key",
        ),
        (|r| r.max_lag_hours = Some(0), "max_lag_hours"),
        (|r| r.max_lag_hours = Some(8761), "max_lag_hours"),
        (|r| r.cron_expression = "soon".to_owned(), ""),
    ];
    for (change, field) in cases {
        let mut req = request();
        change(&mut req);
        let error = validate(&req).unwrap_err();
        assert!(
            matches!(&error, ApiError::BadRequest(message) if message.starts_with(field)),
            "{req:?}: {error}"
        );
    }
    validate(&request()).unwrap();
}

#[tokio::test]
async fn an_endpoint_is_a_public_origin() {
    assert_eq!(
        validated_endpoint("https://9.9.9.9:9000/", PrivateEndpoints::Refused)
            .await
            .unwrap(),
        "https://9.9.9.9:9000"
    );
    for endpoint in [
        "https://9.9.9.9/backups",
        "https://9.9.9.9/?x=1",
        "https://user:pw@9.9.9.9",
        "ftp://9.9.9.9",
        "http://192.168.1.10:9000",
        "s3.example.com",
    ] {
        let error = validated_endpoint(endpoint, PrivateEndpoints::Refused)
            .await
            .unwrap_err();
        assert!(
            matches!(&error, ApiError::BadRequest(message) if message.starts_with("endpoint")),
            "{endpoint}: {error}"
        );
    }
}

/// With private endpoints allowed, an S3 server at home works over http too,
/// but nothing else about the endpoint gets looser.
#[tokio::test]
async fn an_endpoint_on_a_private_network_is_the_operators_choice() {
    let minio = "http://192.168.1.10:9000";
    let refused = validated_endpoint(minio, PrivateEndpoints::Refused).await;
    let message = refused.unwrap_err().to_string();
    assert!(
        message.contains("ASSIMILATE_ALLOW_PRIVATE_ENDPOINTS=true"),
        "{message}"
    );
    let allowed = validated_endpoint(minio, PrivateEndpoints::Allowed).await;
    assert_eq!(allowed.unwrap(), minio);

    for endpoint in [
        "http://127.0.0.1:9000",
        "http://[::1]:9000",
        "http://169.254.169.254",
        "http://[fd00:ec2::254]",
        "http://192.168.1.10:9000/backups",
        "http://user:pw@192.168.1.10:9000",
        "ftp://192.168.1.10",
    ] {
        let result = validated_endpoint(endpoint, PrivateEndpoints::Allowed).await;
        assert!(
            matches!(&result, Err(ApiError::BadRequest(_))),
            "{endpoint}: {result:?}"
        );
    }
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn the_secret_is_required_once_stored_encrypted_and_never_returned(pool: PgPool) {
    let state = state(pool);
    let repo_id = insert_test_repo(&state, "web").await;
    assert!(fetch(&state, repo_id).await.unwrap().is_none());
    let without_secret = || UpdateOffsiteCopyRequest {
        secret_access_key: None,
        ..request()
    };

    let error = save(&state, repo_id, without_secret()).await.unwrap_err();
    assert!(matches!(error, ApiError::BadRequest(_)), "{error}");

    let saved = save(&state, repo_id, request()).await.unwrap();
    assert_eq!(saved.endpoint, "https://9.9.9.9");
    assert!(saved.next_run_at.is_some());
    assert!(!serde_json::to_string(&saved).unwrap().contains("hunter2"));
    assert_eq!(secret(&state, repo_id).await, "hunter2");
    let elsewhere = UpdateOffsiteCopyRequest {
        endpoint: "https://149.112.112.112".to_owned(),
        ..without_secret()
    };
    let error = save(&state, repo_id, elsewhere).await.unwrap_err();
    assert!(matches!(error, ApiError::BadRequest(_)), "{error}");

    let paused = UpdateOffsiteCopyRequest {
        enabled: false,
        ..without_secret()
    };
    let saved = save(&state, repo_id, paused).await.unwrap();
    assert!(!saved.enabled);
    assert_eq!(saved.next_run_at, None);
    assert_eq!(secret(&state, repo_id).await, "hunter2");
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn two_repositories_cannot_share_a_folder(pool: PgPool) {
    let state = state(pool);
    let first = insert_test_repo(&state, "first").await;
    let second = insert_test_repo(&state, "second").await;
    save(&state, first, request()).await.unwrap();

    let error = save(&state, second, request()).await.unwrap_err();

    assert!(matches!(error, ApiError::Conflict(_)), "{error}");
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn the_status_shows_the_lag_and_starts_over_in_another_folder(pool: PgPool) {
    let state = state(pool);
    let repo_id = insert_test_repo(&state, "web").await;
    save(&state, repo_id, request()).await.unwrap();
    let now = Timestamp::now().unix_secs();
    let copy = db::offsite::SyncedCopy {
        taken_at: Timestamp::from_unix_secs(now.saturating_sub(49 * 3600)).unwrap(),
        files: 7,
        bytes: 1000,
        uploaded_bytes: 10,
    };
    db::offsite::record_success(&state.pool, repo_id, copy)
        .await
        .unwrap();

    let found = fetch(&state, repo_id).await.unwrap().unwrap();
    assert_eq!(found.last_outcome, Some(OffsiteCopyOutcome::Ok));
    assert!(found.lag_secs.unwrap() >= 49 * 3600);
    assert!(found.behind);
    assert_eq!(found.synced_bytes, Some(1000));

    let moved = UpdateOffsiteCopyRequest {
        prefix: "elsewhere".to_owned(),
        secret_access_key: None,
        ..request()
    };
    let found = save(&state, repo_id, moved).await.unwrap();
    assert_eq!(found.last_synced_at, None);
    assert!(!found.behind);
    assert_eq!(secret(&state, repo_id).await, "hunter2");
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_copy_can_be_started_once_at_a_time_and_turned_off(pool: PgPool) {
    let state = state(pool);
    let repo_id = insert_test_repo(&state, "web").await;
    let start = async |accept_changes| {
        run_offsite_copy(
            State(state.clone()),
            admin(),
            Path(repo_id),
            ApiJson(RunOffsiteCopyRequest { accept_changes }),
        )
        .await
    };
    let turn_off = async || delete_offsite_copy(State(state.clone()), admin(), Path(repo_id)).await;
    let error = start(false).await.unwrap_err();
    assert!(matches!(error, ApiError::NotFound(_)), "{error}");
    save(&state, repo_id, request()).await.unwrap();

    // Held, so the copies wait and no host is contacted.
    let _busy = state.repo_lock.acquire(repo_id).await;
    assert_eq!(start(true).await.unwrap(), StatusCode::ACCEPTED);
    while state.repo_op_tracker.get(repo_id).await.is_none() {
        tokio::task::yield_now().await;
    }
    let error = start(false).await.unwrap_err();
    assert!(matches!(error, ApiError::Conflict(_)), "{error}");

    state.repo_op_tracker.clear(repo_id).await;
    assert_eq!(start(false).await.unwrap(), StatusCode::ACCEPTED);

    assert_eq!(turn_off().await.unwrap(), StatusCode::NO_CONTENT);
    let error = turn_off().await.unwrap_err();
    assert!(matches!(error, ApiError::NotFound(_)), "{error}");
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn an_unknown_repository_is_not_found(pool: PgPool) {
    let error = fetch(&state(pool), 404).await.unwrap_err();
    assert!(matches!(error, ApiError::NotFound(_)), "{error}");
}
