// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Running copies: when they start, and what is recorded and reported.

use sqlx::PgPool;

use super::*;
use crate::{
    db::offsite::OffsiteCopySettings,
    private_endpoints::PrivateEndpoints,
    test_support::{build_test_state, insert_test_repo},
};

/// An address of a public resolver: allowed as an endpoint, and never asked
/// here because the repository host fails first.
const PUBLIC: &str = "https://9.9.9.9";

async fn insert_repo(state: &AppState, port: u16) -> i64 {
    db::insert_repo(
        &state.pool,
        &db::InsertRepoParams {
            name: "web",
            repo_path: REPO,
            ssh_user: "borg",
            ssh_host: "127.0.0.1",
            ssh_port: i32::from(port),
            passphrase_encrypted: b"encrypted",
            compression: "lz4",
            encryption: "repokey",
            owner_id: None,
            sync_schedule: None,
        },
    )
    .await
    .unwrap()
    .id
}

fn settings<'a>(endpoint: &'a str, secret: &'a [u8]) -> OffsiteCopySettings<'a> {
    OffsiteCopySettings {
        enabled: true,
        endpoint,
        region: "us-east-1",
        bucket: "backups",
        prefix: "borg/web",
        access_key_id: "AKID",
        secret_access_key_encrypted: secret,
        cron_expression: "0 5 * * *",
        after_maintenance: true,
        max_lag_hours: Some(24),
        next_run_at: Some(Timestamp::UNIX_EPOCH),
    }
}

async fn configure(state: &AppState, repo_id: i64, endpoint: &str) {
    let secret = shared::crypto::encrypt_passphrase("secret", &state.encryption_key).unwrap();
    db::offsite::save(&state.pool, repo_id, &settings(endpoint, &secret))
        .await
        .unwrap();
}

async fn stored(state: &AppState, repo_id: i64) -> OffsiteCopyRow {
    db::offsite::get(&state.pool, repo_id)
        .await
        .unwrap()
        .unwrap()
}

/// Routes `event_type` to a channel whose deliveries fail but are recorded.
pub(in crate::offsite) async fn subscribe(pool: &PgPool, event_type: EventType) {
    sqlx::query!(
        "WITH channel AS (
             INSERT INTO notification_channels (name, channel_type, config, \
         enabled)
             VALUES ('hook', 'webhook', '{\"url\": \"http://127.0.0.1:1/\"}', true) RETURNING id
         )
         INSERT INTO notification_rules (channel_id, event_type, enabled)
         SELECT id, $1, true FROM channel",
        event_type.to_string(),
    )
    .execute(pool)
    .await
    .unwrap();
}

/// The payloads sent to the channel, once those under way are through.
pub(in crate::offsite) async fn reported(state: &AppState) -> Vec<serde_json::Value> {
    state.task_registry.shutdown(Duration::from_secs(5)).await;
    sqlx::query_scalar!("SELECT payload FROM notification_deliveries ORDER BY id")
        .fetch_all(&state.pool)
        .await
        .unwrap()
}

pub(in crate::offsite) fn text<'a>(payload: &'a serde_json::Value, field: &str) -> &'a str {
    payload.get(field).unwrap().as_str().unwrap()
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_copy_uses_the_stored_settings_and_records_its_size(pool: PgPool) {
    let repo = Repo::start().await;
    let s3 = FakeS3::start().await;
    let state = build_test_state(pool, b"offsite-run-test-key-material-32");
    let repo_id = insert_repo(&state, repo.host.port).await;
    configure(&state, repo_id, PUBLIC).await;
    db::offsite::record_failure(&state.pool, repo_id, OffsiteCopyOutcome::Failed, "before")
        .await
        .unwrap();

    let row = stored(&state, repo_id).await;
    let url = s3.url();
    let copied = repo
        .host
        .scoped(copy_to(
            (&url, &[s3.addr]),
            &state,
            repo_id,
            &row,
            LostData::Refuse,
        ))
        .await;
    finish(&state, repo_id, "admin", copied).await;

    repo.assert_copied(&s3);
    let last_op = sqlx::query_scalar!("SELECT kind FROM repo_last_op WHERE repo_id = $1", repo_id)
        .fetch_one(&state.pool)
        .await
        .unwrap();
    assert_eq!(last_op.as_deref(), Some("offsite_copy"));
    let signed = s3.with(|held| held.authorization.clone()).unwrap();
    assert!(signed.contains("Credential=AKID/"), "{signed}");
    let row = stored(&state, repo_id).await;
    assert_eq!(row.last_outcome, Some(OffsiteCopyOutcome::Ok));
    assert_eq!(row.last_error, None);
    assert_eq!(row.synced_bytes, row.uploaded_bytes);
    assert_eq!(row.synced_files, i64::try_from(repo.files.len()).ok());
    assert_eq!(
        row.last_synced_at.map(Timestamp::unix_secs),
        Some(record(&s3).taken_at.unix_secs())
    );
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_failed_copy_is_recorded_and_reported(pool: PgPool) {
    subscribe(&pool, EventType::OffsiteCopyFailed).await;
    let state = build_test_state(pool, b"offsite-run-test-key-material-32");
    let repo = Fixture::start(HostOptions::default()).await;
    let repo_id = insert_repo(&state, 1).await;
    configure(&state, repo_id, PUBLIC).await;

    repo.scoped(run(&state, repo_id, "admin", LostData::Refuse))
        .await;

    let row = stored(&state, repo_id).await;
    assert_eq!(row.last_outcome, Some(OffsiteCopyOutcome::Failed));
    let error = row.last_error.unwrap();
    assert_eq!(row.last_synced_at, None);
    assert!(state.repo_op_tracker.get(repo_id).await.is_none());
    let reported = reported(&state).await;
    let [payload] = reported.as_slice() else {
        panic!("{reported:?}");
    };
    assert_eq!(text(payload, "event_type"), "offsite_copy_failed");
    assert_eq!(text(payload, "repo_name"), "web");
    assert_eq!(text(payload, "error_message"), error);
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn an_endpoint_that_became_private_is_not_contacted(pool: PgPool) {
    let state = build_test_state(pool, b"offsite-run-test-key-material-32");
    let repo_id = insert_test_repo(&state, "private").await;
    configure(&state, repo_id, "http://127.0.0.1:9000").await;

    run(&state, repo_id, "admin", LostData::Refuse).await;

    let error = stored(&state, repo_id).await.last_error.unwrap();
    assert!(error.contains("private/reserved"), "{error}");
}

/// The stored folder is not valid either, so that once the endpoint is allowed
/// the copy stops there, before anything is sent.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_stored_endpoint_on_a_private_network_needs_the_operators_choice(pool: PgPool) {
    let mut state = build_test_state(pool, b"offsite-run-test-key-material-32");
    let repo_id = insert_test_repo(&state, "private-network").await;
    configure(&state, repo_id, "http://192.168.1.10:9000").await;
    sqlx::query!("UPDATE offsite_copies SET prefix = 'a//b'")
        .execute(&state.pool)
        .await
        .unwrap();

    let error = execute(&state, repo_id, LostData::Refuse)
        .await
        .unwrap_err();
    assert!(matches!(error, CopyError::Settings(_)), "{error}");
    assert!(
        error
            .to_string()
            .contains("ASSIMILATE_ALLOW_PRIVATE_ENDPOINTS"),
        "{error}"
    );

    state.private_endpoints = PrivateEndpoints::Allowed;
    let error = execute(&state, repo_id, LostData::Refuse)
        .await
        .unwrap_err();
    assert!(matches!(error, CopyError::Store(_)), "{error}");
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_stored_folder_that_is_not_valid_is_reported(pool: PgPool) {
    let state = build_test_state(pool, b"offsite-run-test-key-material-32");
    let repo_id = insert_test_repo(&state, "folder").await;
    configure(&state, repo_id, PUBLIC).await;
    sqlx::query!("UPDATE offsite_copies SET prefix = 'a//b'")
        .execute(&state.pool)
        .await
        .unwrap();

    let error = execute(&state, repo_id, LostData::Refuse)
        .await
        .unwrap_err();

    assert!(matches!(error, CopyError::Store(_)), "{error}");
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_copy_of_an_unknown_repository_cannot_be_set_up(pool: PgPool) {
    let error = db::offsite::save(&pool, 404, &settings(PUBLIC, b"x"))
        .await
        .unwrap_err();
    assert!(matches!(error, ApiError::Database(_)), "{error}");
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_copy_turned_off_while_it_waited_does_not_run(pool: PgPool) {
    let state = build_test_state(pool, b"offsite-run-test-key-material-32");
    let repo_id = insert_test_repo(&state, "off").await;

    let error = execute(&state, repo_id, LostData::Refuse)
        .await
        .unwrap_err();

    assert!(error.to_string().contains("turned off"), "{error}");
}

/// Waits for copies started in the background.
async fn wait_for_outcome(state: &AppState, repo_id: i64) -> OffsiteCopyRow {
    for _ in 0..200 {
        let row = stored(state, repo_id).await;
        if row.last_outcome.is_some() {
            return row;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("the copy did not run");
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_due_copy_starts_once_and_gets_its_next_run(pool: PgPool) {
    let state = build_test_state(pool, b"offsite-run-test-key-material-32");
    let repo_id = insert_test_repo(&state, "due").await;
    configure(&state, repo_id, "http://127.0.0.1:9000").await;

    run_due(&state).await;

    let row = wait_for_outcome(&state, repo_id).await;
    assert!(row.next_run_at.unwrap() > Timestamp::now());
    let due = db::offsite::list_due(&state.pool, Timestamp::now()).await;
    assert!(due.unwrap().is_empty());
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_copy_that_falls_behind_is_reported_once_until_one_succeeds(pool: PgPool) {
    subscribe(&pool, EventType::OffsiteCopyBehind).await;
    let state = build_test_state(pool, b"offsite-run-test-key-material-32");
    let repo_id = insert_test_repo(&state, "behind").await;
    configure(&state, repo_id, PUBLIC).await;
    let age = async |hours: i32| {
        sqlx::query!(
            "UPDATE offsite_copies SET created_at = NOW() - make_interval(hours => $1), \
             last_synced_at = last_synced_at - make_interval(hours => $1)",
            hours,
        )
        .execute(&state.pool)
        .await
        .unwrap();
    };

    report_behind(&state).await.unwrap();
    age(25).await;
    report_behind(&state).await.unwrap();
    report_behind(&state).await.unwrap();
    let synced = SyncedCopy {
        taken_at: Timestamp::now(),
        files: 1,
        bytes: 1,
        uploaded_bytes: 1,
    };
    db::offsite::record_success(&state.pool, repo_id, synced)
        .await
        .unwrap();
    report_behind(&state).await.unwrap();
    age(25).await;
    report_behind(&state).await.unwrap();

    let mut messages: Vec<String> = reported(&state)
        .await
        .iter()
        .map(|payload| text(payload, "error_message").to_owned())
        .collect();
    messages.sort();
    let [never, since] = messages.as_slice() else {
        panic!("{messages:?}");
    };
    assert!(never.contains("it was never copied") || since.contains("it was never copied"));
    assert!(never.contains("the last copy is from") || since.contains("the last copy is from"));
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn maintenance_is_followed_by_a_copy_only_if_asked_for(pool: PgPool) {
    let state = build_test_state(pool, b"offsite-run-test-key-material-32");
    let followed = insert_test_repo(&state, "followed").await;
    let without = insert_test_repo(&state, "without").await;
    configure(&state, followed, "http://127.0.0.1:9000").await;

    after_maintenance(&state, without).await;
    after_maintenance(&state, followed).await;

    wait_for_outcome(&state, followed).await;
    let copied = sqlx::query_scalar!("SELECT repo_id FROM repo_last_op")
        .fetch_all(&state.pool)
        .await
        .unwrap();
    assert!(!copied.contains(&without), "{copied:?}");
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_database_that_is_gone_stops_nothing_else(pool: PgPool) {
    let state = build_test_state(pool, b"offsite-run-test-key-material-32");
    state.pool.close().await;

    run_due(&state).await;
    after_maintenance(&state, 1).await;
    run(&state, 1, "admin", LostData::Refuse).await;

    assert!(state.repo_op_tracker.get(1).await.is_none());
}
