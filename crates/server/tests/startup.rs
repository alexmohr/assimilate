// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Starts the real server binary the way the desktop app does: on a port the
//! system picks, with the first admin's password in its environment.
//!
//! Run with: `DATABASE_URL=postgres://... cargo test -p server --test startup -- --ignored`

#![cfg(unix)]

use std::{path::Path, process::Stdio, time::Duration};

use reqwest::StatusCode;
use serde_json::json;
use sqlx::{ConnectOptions as _, PgPool};
use tokio::process::{Child, Command};

const PASSWORD: &str = "handed-over-at-the-first-start";

/// The server on `bind_addr` with `pool`'s database and its files in `dir`.
#[cfg(test)]
async fn server(pool: &PgPool, dir: &Path, bind_addr: &str, password: &str) -> Command {
    let log = tokio::fs::File::create(dir.join("server.log"))
        .await
        .unwrap()
        .into_std()
        .await;
    let mut command = Command::new(env!("CARGO_BIN_EXE_server"));
    command
        .env(
            "DATABASE_URL",
            pool.connect_options().to_url_lossy().as_str(),
        )
        .env("ASSIMILATE_SECRET_KEY", "ab".repeat(32))
        .env("ASSIMILATE_INITIAL_ADMIN_PASSWORD", password)
        .env("ASSIMILATE_BIND_ADDR", bind_addr)
        .env("ASSIMILATE_LISTEN_ADDR_FILE", dir.join("server.addr"))
        .env("SSH_KEY_DIR", dir.join("ssh"))
        .env("NO_COLOR", "1")
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(log.try_clone().unwrap())
        .stderr(log)
        .kill_on_drop(true);
    command
}

#[cfg(test)]
async fn log_of(dir: &Path) -> String {
    tokio::fs::read_to_string(dir.join("server.log"))
        .await
        .unwrap()
}

/// The address the server announces, once it has.
#[cfg(test)]
async fn announced(dir: &Path) -> String {
    let file = dir.join("server.addr");
    let announced = async {
        while !tokio::fs::try_exists(&file).await.unwrap() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    tokio::time::timeout(Duration::from_mins(1), announced)
        .await
        .expect("the server announces its address");
    tokio::fs::read_to_string(&file).await.unwrap()
}

#[cfg(test)]
async fn login(addr: &str, password: &str) -> StatusCode {
    reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .post(format!("http://{addr}/api/auth/login"))
        .json(&json!({"username": "admin", "password": password}))
        .send()
        .await
        .unwrap()
        .status()
}

/// Waits for `server` to exit by itself.
#[cfg(test)]
async fn exit_of(mut server: Child) -> std::process::ExitStatus {
    tokio::time::timeout(Duration::from_mins(1), server.wait())
        .await
        .expect("the server exits")
        .unwrap()
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires DATABASE_URL"]
async fn the_first_admin_gets_the_password_handed_over_on_a_port_the_system_picked(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    let server = server(&pool, dir.path(), "127.0.0.1:0", PASSWORD)
        .await
        .spawn()
        .unwrap();

    let addr = announced(dir.path()).await;

    assert_eq!(login(&addr, PASSWORD).await, StatusCode::OK);
    assert_eq!(login(&addr, "admin").await, StatusCode::UNAUTHORIZED);
    let pid = server.id().unwrap().to_string();
    let signalled = Command::new("kill").args(["-TERM", &pid]).status().await;
    assert!(signalled.unwrap().success());
    let status = exit_of(server).await;
    let log = log_of(dir.path()).await;
    assert!(status.success(), "{status:?}\n{log}");
    assert!(!log.contains(PASSWORD), "{log}");
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires DATABASE_URL"]
async fn an_unusable_password_stops_a_server_without_users(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    let server = server(&pool, dir.path(), "127.0.0.1:0", "hunter2")
        .await
        .spawn()
        .unwrap();

    let status = exit_of(server).await;

    assert!(!status.success());
    let log = log_of(dir.path()).await;
    assert!(
        log.contains("ASSIMILATE_INITIAL_ADMIN_PASSWORD can't be used"),
        "{log}"
    );
    assert!(!log.contains("hunter2"), "{log}");
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires DATABASE_URL"]
async fn a_server_whose_port_is_taken_exits_without_announcing_it(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    let squatter = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let taken = squatter.local_addr().unwrap().to_string();
    let server = server(&pool, dir.path(), &taken, PASSWORD)
        .await
        .spawn()
        .unwrap();

    let status = exit_of(server).await;

    assert!(!status.success());
    let announced = tokio::fs::try_exists(dir.path().join("server.addr")).await;
    assert!(!announced.unwrap());
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires DATABASE_URL"]
async fn an_unknown_choice_about_private_endpoints_stops_the_server(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    let server = server(&pool, dir.path(), "127.0.0.1:0", PASSWORD)
        .await
        .env("ASSIMILATE_ALLOW_PRIVATE_ENDPOINTS", "yes")
        .spawn()
        .unwrap();

    let status = exit_of(server).await;

    assert!(!status.success());
    let log = log_of(dir.path()).await;
    assert!(
        log.contains("ASSIMILATE_ALLOW_PRIVATE_ENDPOINTS must be `true` or `false`, not \"yes\""),
        "{log}"
    );
}

/// Turns single sign-on on with a provider at a private address, on a server
/// started with `private_endpoints`, and returns why that failed.
#[cfg(test)]
async fn private_provider_failure(pool: &PgPool, private_endpoints: &str) -> String {
    let dir = tempfile::tempdir().unwrap();
    let _server = server(pool, dir.path(), "127.0.0.1:0", PASSWORD)
        .await
        .env("ASSIMILATE_ALLOW_PRIVATE_ENDPOINTS", private_endpoints)
        .spawn()
        .unwrap();
    let addr = announced(dir.path()).await;
    server::db::set_setting(pool, "public_url", "https://backup.example.com")
        .await
        .unwrap();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let login = client
        .post(format!("http://{addr}/api/auth/login"))
        .json(&json!({"username": "admin", "password": PASSWORD}))
        .send()
        .await
        .unwrap();
    let cookie = login.headers().get("set-cookie").unwrap();
    let cookie = cookie.to_str().unwrap().split(';').next().unwrap();
    let saved = client
        .put(format!("http://{addr}/api/system/sso"))
        .header("cookie", cookie)
        .json(&json!({
            "enabled": true,
            // The discard port, so that nothing answers.
            "issuer": "https://10.255.255.254:9",
            "client_id": "assimilate",
            "client_secret": "not-used",
            "scopes": "openid",
            "button_label": "Sign in",
            "username_claim": "preferred_username",
            "groups_claim": null,
            "auto_provision": false,
            "break_glass_user_id": null,
            "mappings": [],
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(saved.status(), StatusCode::BAD_GATEWAY);
    saved.text().await.unwrap()
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires DATABASE_URL"]
async fn the_environment_decides_whether_a_provider_may_be_on_a_private_network(pool: PgPool) {
    let refused = private_provider_failure(&pool, "false").await;
    assert!(
        refused.contains("ASSIMILATE_ALLOW_PRIVATE_ENDPOINTS=true"),
        "{refused}"
    );

    let tried = private_provider_failure(&pool, "true").await;
    assert!(tried.contains("could not be reached"), "{tried}");
}
