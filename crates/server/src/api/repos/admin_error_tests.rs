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
