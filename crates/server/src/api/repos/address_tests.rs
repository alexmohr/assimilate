// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Creating, initializing and editing a repository refuse an SSH user, host
//! or path that could change how borg's `ssh` is run, before anything is
//! stored or connected to.

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
    response::IntoResponse,
};
use serde_json::{Value, json};

use super::{create_repo, init_repo, test_helpers::closed_pool, update_repo};
use crate::{
    AppState,
    api::{
        audit_trail::ClientIp,
        auth::{AuthUser, RequireAdmin},
    },
    error::{ApiError, ApiJson},
};

fn admin() -> RequireAdmin {
    RequireAdmin(AuthUser {
        user_id: 1,
        username: "admin".to_owned(),
        session_id: None,
        token: None,
    })
}

async fn state() -> AppState {
    crate::test_support::build_test_state(closed_pool().await, b"repo-address-key")
}

/// A request body for every repository endpoint, with `field` set to `value`.
fn body<T: serde::de::DeserializeOwned>(field: &str, value: &str) -> ApiJson<T> {
    let mut body = json!({
        "name": "offsite",
        "repo_path": "/srv/borg/offsite",
        "ssh_user": "borg",
        "ssh_host": "backup.example.com",
        "passphrase": "hunter2",
        "encryption": "repokey-blake2",
    });
    body.as_object_mut()
        .unwrap()
        .insert(field.to_owned(), Value::String(value.to_owned()));
    ApiJson(serde_json::from_value(body).unwrap())
}

/// Injected values, each with the field it goes in.
const INJECTED: &[(&str, &str)] = &[
    ("ssh_user", "-oProxyCommand=touch /tmp/pwned;#"),
    ("ssh_user", "borg@evil.example.com"),
    ("ssh_host", "-oProxyCommand=touch /tmp/pwned"),
    ("ssh_host", "host name"),
    ("repo_path", "/srv/borg\n@cert-authority * ssh-ed25519 AAAA"),
];

/// The response is a 400 that names `field`.
fn assert_rejected<T>(result: Result<T, ApiError>, field: &str) {
    let Err(error) = result else {
        panic!("{field} was accepted");
    };
    assert!(
        matches!(&error, ApiError::BadRequest(m) if m.starts_with(&format!("{field} "))),
        "{error:?}"
    );
    assert_eq!(error.into_response().status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn creating_a_repository_refuses_an_injected_address() {
    let state = state().await;
    for &(field, value) in INJECTED {
        let result = create_repo(
            State(state.clone()),
            admin(),
            ClientIp(None),
            body(field, value),
        )
        .await;
        assert_rejected(result.map(|(_, Json(repo))| repo), field);
    }
}

#[tokio::test]
async fn initializing_a_repository_refuses_an_injected_address() {
    let state = state().await;
    for &(field, value) in INJECTED {
        let result = init_repo(
            State(state.clone()),
            admin(),
            ClientIp(None),
            body(field, value),
        )
        .await;
        assert_rejected(result.map(|(_, Json(repo))| repo), field);
    }
}

#[tokio::test]
async fn editing_a_repository_refuses_an_injected_address() {
    let state = state().await;
    for &(field, value) in INJECTED {
        let result = update_repo(
            State(state.clone()),
            admin(),
            ClientIp(None),
            Path(1),
            body(field, value),
        )
        .await;
        assert_rejected(result, field);
    }
}

#[tokio::test]
async fn an_empty_ssh_user_is_refused() {
    let result = update_repo(
        State(state().await),
        admin(),
        ClientIp(None),
        Path(1),
        body("ssh_user", ""),
    )
    .await;
    assert_rejected(result, "ssh_user");
}

#[tokio::test]
async fn creating_a_repository_refuses_an_empty_ssh_user() {
    let result = create_repo(
        State(state().await),
        admin(),
        ClientIp(None),
        body("ssh_user", ""),
    )
    .await;
    assert_rejected(result.map(|(_, Json(repo))| repo), "ssh_user");
}

#[tokio::test]
async fn initializing_a_repository_refuses_an_empty_ssh_user() {
    let result = init_repo(
        State(state().await),
        admin(),
        ClientIp(None),
        body("ssh_user", ""),
    )
    .await;
    assert_rejected(result.map(|(_, Json(repo))| repo), "ssh_user");
}
