// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! An admin whose borg action fails for an unforeseen reason is told that
//! reason, not only that an internal error occurred.

use axum::extract::{Path, State};
use serde_json::json;
use sqlx::PgPool;

use super::{ExecBorgRequest, break_lock, exec_borg, init_repo, test_helpers::missing_borg};
use crate::{
    api::auth::RequireAdmin,
    error::{ApiError, ApiJson},
    test_support::{
        TEST_CLIENT_IP, build_test_state, insert_auth_user, insert_test_repo, spawn_test_ssh_server,
    },
};

fn assert_says_borg_did_not_start<T>(result: Result<T, ApiError>) {
    let error = result.err();
    assert!(
        matches!(error, Some(ApiError::AdminActionFailed(ref msg)) if msg.starts_with("failed to execute borg")),
        "{error:?}"
    );
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn an_admin_is_told_that_borg_cannot_be_started(pool: PgPool) {
    let state = build_test_state(pool.clone(), b"admin-borg-missing");
    let repo_id = insert_test_repo(&state, "admin-borg-missing").await;
    let user = insert_auth_user(&pool, "borg-admin").await;
    let admin = || RequireAdmin(user.clone());
    let server = spawn_test_ssh_server().await;
    let _gate = crate::borg::acquire_test_binary_gate().await;
    let _guard = missing_borg();

    let console = ExecBorgRequest {
        args: vec!["list".to_owned()],
    };
    let listed = exec_borg(
        State(state.clone()),
        admin(),
        TEST_CLIENT_IP,
        Path(repo_id),
        ApiJson(console),
    );
    assert_says_borg_did_not_start(listed.await);

    let broken = break_lock(State(state.clone()), admin(), TEST_CLIENT_IP, Path(repo_id));
    assert_says_borg_did_not_start(broken.await);

    let request = json!({
        "name": "new-repo",
        "repo_path": "/srv/borg/new",
        "ssh_user": "borg",
        "ssh_host": "127.0.0.1",
        "ssh_port": server.port,
        "passphrase": "hunter2",
        "encryption": "repokey-blake2",
    });
    let request = ApiJson(serde_json::from_value(request).unwrap());
    let created = init_repo(State(state), admin(), TEST_CLIENT_IP, request);
    assert_says_borg_did_not_start(created.await);

    server.shutdown().await;
}

/// Runs `borg list` in the console and breaks the lock of `repo_id`, as an
/// admin whose server keeps its keys in `key_dir`.
async fn console_and_break_lock(
    state: &crate::AppState,
    repo_id: i64,
    key_dir: std::path::PathBuf,
) -> [Result<String, ApiError>; 2] {
    let admin = || {
        RequireAdmin(crate::api::auth::AuthUser {
            user_id: 1,
            username: "admin".to_owned(),
            session_id: None,
            token: None,
        })
    };
    let console = ApiJson(ExecBorgRequest {
        args: vec!["list".to_owned()],
    });
    let both = async {
        let (state, repo) = (|| State(state.clone()), || Path(repo_id));
        [
            exec_borg(state(), admin(), TEST_CLIENT_IP, repo(), console)
                .await
                .map(|out| out.0.stdout),
            break_lock(state(), admin(), TEST_CLIENT_IP, repo())
                .await
                .map(|out| out.0.borg_output),
        ]
    };
    crate::ssh::TEST_KEY_DIR.scope(key_dir, both).await
}

/// Borg only connects to a repository with a pinned host key while it checks
/// that key: when the key cannot be handed to ssh, borg is not started.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn borg_is_not_started_without_the_pinned_host_key(pool: PgPool) {
    let state = build_test_state(pool.clone(), b"admin-pinned-key");
    let repo_id = insert_test_repo(&state, "admin-pinned-key").await;
    crate::db::update_repo_ssh_host_key(&pool, repo_id, "ssh-ed25519 AAAA")
        .await
        .unwrap();
    let _gate = crate::borg::acquire_test_binary_gate().await;
    let (borg_dir, _guard) = crate::test_support::install_fake_borg(
        "#!/bin/sh\necho \"$1\" >> \"$0.calls\"\necho \"rsh: $BORG_RSH\"\n",
    )
    .await;
    let calls = borg_dir.path().join("borg.calls");

    // No directory can be made below a file.
    let unusable = borg_dir.path().join("borg/keys");
    for refused in console_and_break_lock(&state, repo_id, unusable).await {
        assert!(
            matches!(&refused, Err(ApiError::AdminActionFailed(m)) if m.contains("known_hosts")),
            "{refused:?}"
        );
    }
    assert!(!tokio::fs::try_exists(&calls).await.unwrap());

    let keys = borg_dir.path().join("keys");
    for output in console_and_break_lock(&state, repo_id, keys).await {
        let output = output.unwrap();
        assert!(output.contains("StrictHostKeyChecking=yes"), "{output}");
        assert!(output.contains("UserKnownHostsFile="), "{output}");
    }
}
