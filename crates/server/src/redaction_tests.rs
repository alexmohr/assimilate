// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! No type that carries a plaintext secret shows it in its `Debug` output.

use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::{
    api::{
        auth::{AuthUser, ChangePasswordRequest, LoginRequest},
        deploy::DeployAgentRequest,
        keys::ImportKeyRequest,
        notifications::{PushSubscription, SetVapidKeysRequest, SubscribePushRequest},
        repos::{CreateRepoRequest, InitRepoRequest},
        totp::{
            TotpDisableRequest, TotpLoginVerifyRequest, TotpRecoveryRequest, TotpVerifyRequest,
        },
        users::{CreateUserRequest, UpdatePasswordRequest},
    },
    ssh::DeployKeyRequest,
};

const SECRET: &str = "hunter2";

fn assert_hidden<T: std::fmt::Debug>(value: &T) {
    let printed = format!("{value:?}");
    assert!(!printed.contains(SECRET), "{printed}");
    assert!(printed.contains("[REDACTED]"), "{printed}");
}

fn assert_request_hides_secrets<T: DeserializeOwned + std::fmt::Debug>(body: Value) {
    assert_hidden(&serde_json::from_value::<T>(body).unwrap());
}

#[test]
fn account_requests_hide_passwords_codes_and_tokens() {
    assert_request_hides_secrets::<LoginRequest>(json!({ "username": "a", "password": SECRET }));
    assert_request_hides_secrets::<ChangePasswordRequest>(
        json!({ "current_password": SECRET, "new_password": SECRET }),
    );
    assert_request_hides_secrets::<CreateUserRequest>(
        json!({ "username": "a", "password": SECRET }),
    );
    assert_request_hides_secrets::<UpdatePasswordRequest>(json!({ "password": SECRET }));
    assert_request_hides_secrets::<TotpVerifyRequest>(json!({ "code": SECRET }));
    assert_request_hides_secrets::<TotpDisableRequest>(json!({ "password": SECRET }));
    assert_request_hides_secrets::<TotpRecoveryRequest>(
        json!({ "code": SECRET, "temp_token": SECRET }),
    );
    assert_request_hides_secrets::<TotpLoginVerifyRequest>(
        json!({ "code": SECRET, "temp_token": SECRET }),
    );
}

#[test]
fn repository_requests_hide_passphrases_and_keys() {
    let repo = json!({
        "name": "nas",
        "repo_path": "/backup",
        "ssh_host": "nas.example",
        "passphrase": SECRET,
        "encryption": "repokey",
    });
    assert_request_hides_secrets::<CreateRepoRequest>(repo.clone());
    assert_request_hides_secrets::<InitRepoRequest>(repo);
    assert_request_hides_secrets::<ImportKeyRequest>(json!({ "key_data": SECRET }));
}

#[test]
fn ssh_requests_hide_the_login_password() {
    assert_request_hides_secrets::<DeployAgentRequest>(
        json!({ "ssh_host": "web-01", "ssh_password": SECRET }),
    );
    assert_request_hides_secrets::<DeployKeyRequest>(
        json!({ "ssh_host": "nas.example", "password": SECRET }),
    );
}

#[test]
fn push_types_hide_the_private_key_and_the_client_secret() {
    assert_request_hides_secrets::<SetVapidKeysRequest>(
        json!({ "public_key": "pub", "private_key": SECRET }),
    );
    assert_request_hides_secrets::<SubscribePushRequest>(
        json!({ "endpoint": "https://push.example", "keys": { "p256dh": "pub", "auth": SECRET } }),
    );
    assert_hidden(&PushSubscription {
        id: 1,
        user_id: 1,
        endpoint: "https://push.example".to_owned(),
        p256dh: "pub".to_owned(),
        auth: SECRET.to_owned(),
        user_agent: None,
        created_at: shared::time::Timestamp::now(),
    });
}

/// The session id is the cookie itself until the session is first refreshed.
#[test]
fn the_signed_in_user_hides_the_session_id() {
    assert_hidden(&AuthUser {
        user_id: 1,
        username: "admin".to_owned(),
        session_id: Some(SECRET.to_owned()),
        token: None,
    });
}
