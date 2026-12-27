// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Brings the whole desktop stack up from real binaries: an embedded
//! `PostgreSQL` from `ASSIMILATE_TEST_PG_INSTALL_DIR`, and the workspace's own
//! `server` and `agent` from `ASSIMILATE_TEST_SERVER_BIN` /
//! `ASSIMILATE_TEST_AGENT_BIN`.

use std::{path::PathBuf, sync::Arc, time::Duration};

use desktop_core::{
    instance::InstanceError,
    paths::DesktopPaths,
    ports::{announced_port, free_loopback_port},
    postgres::{EmbeddedPostgres, PostgresConfig},
    process::{ChildSpec, EnvValue, Supervised},
    provision::{LocalServer, ProvisionError},
    runtime::{DesktopRuntime, RuntimeConfig, RuntimeError},
    secrets::{InMemoryStore, Secret, SecretName, SecretStore, load_or_create},
    status::BackupHealth,
    tray::{BackupAction, Pause},
};
use serde_json::{Value, json};
use sqlx::{Connection as _, PgConnection};
use tokio::{
    io::{AsyncReadExt as _, AsyncWriteExt as _},
    net::TcpListener,
};

const HOSTNAME: &str = "desktop-test";

#[cfg(test)]
fn env_path(key: &str) -> PathBuf {
    PathBuf::from(std::env::var_os(key).unwrap_or_else(|| panic!("{key} must be set")))
}

#[cfg(test)]
fn config(root: PathBuf) -> RuntimeConfig {
    RuntimeConfig {
        paths: DesktopPaths::at(root),
        postgres_install_dir: env_path("ASSIMILATE_TEST_PG_INSTALL_DIR"),
        server_binary: env_path("ASSIMILATE_TEST_SERVER_BIN"),
        agent_binary: env_path("ASSIMILATE_TEST_AGENT_BIN"),
        static_dir: None,
        docs_dir: None,
        borg_binary: None,
        hostname: HOSTNAME.to_owned(),
        startup_timeout: Duration::from_mins(1),
    }
}

/// A program in `dir` that exits with status 3 straight away.
#[cfg(test)]
#[cfg(unix)]
async fn exiting_with_3(dir: &std::path::Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;

    let program = dir.join("crashing-server");
    tokio::fs::write(&program, "#!/bin/sh\nexit 3\n")
        .await
        .unwrap();
    tokio::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755))
        .await
        .unwrap();
    program
}

/// A program in `dir` that exits with status 3 straight away.
#[cfg(test)]
#[cfg(windows)]
async fn exiting_with_3(dir: &std::path::Path) -> PathBuf {
    let program = dir.join("crashing-server.bat");
    tokio::fs::write(&program, "@exit /b 3\r\n").await.unwrap();
    program
}

/// A program in `dir` that keeps running but never says where it listens.
#[cfg(test)]
#[cfg(unix)]
async fn never_announcing(dir: &std::path::Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;

    let program = dir.join("silent-server");
    tokio::fs::write(&program, "#!/bin/sh\nexec sleep 60\n")
        .await
        .unwrap();
    tokio::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755))
        .await
        .unwrap();
    program
}

/// A program in `dir` that keeps running but never says where it listens.
/// Started again with an argument, as the Ctrl+C helper, it fails at once, so
/// the running copy is killed.
#[cfg(test)]
#[cfg(windows)]
async fn never_announcing(dir: &std::path::Path) -> PathBuf {
    let program = dir.join("silent-server.bat");
    let script = "@echo off\r\nif not \"%~1\"==\"\" exit /b 1\r\n:loop\r\nping -n 2 127.0.0.1 \
                  >nul\r\ngoto loop\r\n";
    tokio::fs::write(&program, script).await.unwrap();
    program
}

/// Another user's program on the port an earlier server announced in `paths`.
/// It answers every request, `/api/health` included, with 200 and a session,
/// and sends each request it gets to the returned channel.
#[cfg(test)]
async fn squat_on_the_last_port(
    paths: &DesktopPaths,
) -> tokio::sync::mpsc::UnboundedReceiver<String> {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    tokio::fs::create_dir_all(paths.root()).await.unwrap();
    tokio::fs::write(paths.server_addr_file(), addr)
        .await
        .unwrap();
    let (requests, received) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut request = vec![0u8; 8192];
            let read = stream.read(&mut request).await.unwrap();
            let request = String::from_utf8_lossy(request.get(..read).unwrap()).into_owned();
            requests.send(request).unwrap();
            let reply = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nSet-Cookie: \
                         session=forged\r\nConnection: close\r\n\r\n{}";
            stream.write_all(reply.as_bytes()).await.unwrap();
        }
    });
    received
}

/// Starts the stack while a squatter holds the last port: how that failed, and
/// the first request the squatter got, if any.
#[cfg(test)]
async fn start_beside_a_squatter(config: &RuntimeConfig) -> (Option<RuntimeError>, Option<String>) {
    let mut requests = squat_on_the_last_port(&config.paths).await;
    let started = DesktopRuntime::start(config, Arc::new(InMemoryStore::default())).await;
    (started.err(), requests.try_recv().ok())
}

/// Sets up `config`'s data folder the way an app that never got to rotate the
/// default admin password left it: by running the server without handing it a
/// password.
#[cfg(test)]
async fn install_with_the_default_password(config: &RuntimeConfig, store: &dyn SecretStore) {
    let postgres = PostgresConfig {
        install_dir: config.postgres_install_dir.clone(),
        superuser_password: load_or_create(store, SecretName::PostgresPassword).unwrap(),
        port: free_loopback_port().unwrap(),
    };
    let postgres = EmbeddedPostgres::start(&config.paths, &postgres)
        .await
        .unwrap();
    let secret_key = load_or_create(store, SecretName::ServerSecretKey).unwrap();
    let plain = |path: PathBuf| EnvValue::Plain(path.to_string_lossy().into_owned());
    let server = Supervised::spawn(&ChildSpec {
        name: "server",
        program: config.server_binary.clone(),
        env: vec![
            ("DATABASE_URL", EnvValue::Secret(postgres.database_url())),
            ("ASSIMILATE_SECRET_KEY", EnvValue::Secret(secret_key)),
            (
                "ASSIMILATE_BIND_ADDR",
                EnvValue::Plain("127.0.0.1:0".to_owned()),
            ),
            (
                "ASSIMILATE_LISTEN_ADDR_FILE",
                plain(config.paths.server_addr_file()),
            ),
            ("SSH_KEY_DIR", plain(config.paths.ssh_keys())),
        ],
        log_file: config.paths.logs().join("server.log"),
    })
    .await
    .unwrap();
    let port = tokio::time::timeout(
        config.startup_timeout,
        announced_port(&config.paths.server_addr_file()),
    )
    .await
    .unwrap()
    .unwrap();
    LocalServer::new(port)
        .unwrap()
        .wait_until_healthy(config.startup_timeout)
        .await
        .unwrap();
    server.terminate(Duration::from_secs(30)).await.unwrap();
    postgres.stop().await.unwrap();
}

#[cfg(test)]
async fn server_log(config: &RuntimeConfig) -> String {
    tokio::fs::read_to_string(config.paths.logs().join("server.log"))
        .await
        .unwrap()
}

#[cfg(test)]
async fn get_with_session(runtime: &DesktopRuntime, path: &str) -> reqwest::Response {
    reqwest::Client::new()
        .get(format!("{}{path}", runtime.server_url()))
        .header(
            reqwest::header::COOKIE,
            format!("session={}", runtime.session().cookie_value().expose()),
        )
        .send()
        .await
        .unwrap()
}

#[cfg(test)]
async fn wait_for_agent_connection(runtime: &DesktopRuntime) {
    let connected = async {
        loop {
            let agents: Vec<Value> = get_with_session(runtime, "/api/agents")
                .await
                .json()
                .await
                .unwrap();
            let is_connected = agents.iter().any(|agent| {
                agent["hostname"].as_str() == Some(HOSTNAME) && agent["is_connected"] == json!(true)
            });
            if is_connected {
                return;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(30), connected)
        .await
        .expect("the local agent should connect");
}

#[tokio::test]
#[ignore = "requires ASSIMILATE_TEST_PG_INSTALL_DIR, ASSIMILATE_TEST_SERVER_BIN and \
            ASSIMILATE_TEST_AGENT_BIN"]
async fn brings_the_stack_up_signs_in_and_restarts_with_the_same_secrets() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path().to_path_buf());
    let store: Arc<dyn SecretStore + Send + Sync> = Arc::new(InMemoryStore::default());

    let runtime = DesktopRuntime::start(&config, Arc::clone(&store))
        .await
        .unwrap();

    assert_eq!(
        get_with_session(&runtime, "/api/auth/me").await.status(),
        200
    );
    let bootstrap_login = reqwest::Client::new()
        .post(format!("{}/api/auth/login", runtime.server_url()))
        .json(&json!({"username": "admin", "password": "admin"}))
        .send()
        .await
        .unwrap();
    assert_eq!(
        bootstrap_login.status(),
        401,
        "the bootstrap admin password must be rotated"
    );
    wait_for_agent_connection(&runtime).await;
    // A fresh install schedules nothing, which is what the tray says.
    assert_eq!(
        runtime.backup_status().unwrap().fetch().await.unwrap(),
        BackupHealth::NothingScheduled
    );
    let tray = runtime.backup_status().unwrap();
    tray.perform(BackupAction::BackUpNow).await.unwrap();
    tray.perform(BackupAction::Pause(Pause::Monday))
        .await
        .unwrap();
    let paused_until = tray.tray_status().await.unwrap().paused_until;
    assert!(paused_until.is_some());
    runtime.shutdown().await.unwrap();

    let runtime = DesktopRuntime::start(&config, store).await.unwrap();
    let tray = runtime.backup_status().unwrap();
    assert_eq!(
        tray.tray_status().await.unwrap().paused_until,
        paused_until,
        "a pause must survive a restart"
    );
    tray.perform(BackupAction::Resume).await.unwrap();
    assert_eq!(tray.tray_status().await.unwrap().paused_until, None);
    assert_eq!(
        get_with_session(&runtime, "/api/auth/me").await.status(),
        200
    );
    wait_for_agent_connection(&runtime).await;
    runtime.shutdown().await.unwrap();
}

#[tokio::test]
#[ignore = "requires ASSIMILATE_TEST_PG_INSTALL_DIR, ASSIMILATE_TEST_SERVER_BIN and \
            ASSIMILATE_TEST_AGENT_BIN"]
async fn a_second_copy_is_refused_and_leaves_the_first_one_alone() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path().to_path_buf());
    let store: Arc<dyn SecretStore + Send + Sync> = Arc::new(InMemoryStore::default());
    let runtime = DesktopRuntime::start(&config, Arc::clone(&store))
        .await
        .unwrap();

    let second = DesktopRuntime::start(&config, store).await;

    assert!(matches!(
        second.err(),
        Some(RuntimeError::Instance(InstanceError::AlreadyRunning))
    ));
    assert_eq!(
        get_with_session(&runtime, "/api/auth/me").await.status(),
        200
    );
    runtime.shutdown().await.unwrap();
}

#[tokio::test]
#[ignore = "requires ASSIMILATE_TEST_PG_INSTALL_DIR, ASSIMILATE_TEST_SERVER_BIN and \
            ASSIMILATE_TEST_AGENT_BIN"]
async fn a_server_that_exits_during_startup_is_reported_and_postgres_is_stopped() {
    let root = tempfile::tempdir().unwrap();
    let crashing_server = exiting_with_3(root.path()).await;
    let config = RuntimeConfig {
        server_binary: crashing_server,
        ..config(root.path().join("data"))
    };

    let result = DesktopRuntime::start(&config, Arc::new(InMemoryStore::default())).await;

    let Err(RuntimeError::ServerExited(status)) = result else {
        panic!("expected ServerExited");
    };
    assert_eq!(status.code(), Some(3));
    assert!(
        !tokio::fs::try_exists(config.paths.postgres_data().join("postmaster.pid"))
            .await
            .unwrap(),
        "postgres must be stopped again after a failed start"
    );
}

#[tokio::test]
#[ignore = "requires ASSIMILATE_TEST_PG_INSTALL_DIR, ASSIMILATE_TEST_SERVER_BIN and \
            ASSIMILATE_TEST_AGENT_BIN"]
async fn a_server_that_cannot_be_started_leaves_postgres_stopped() {
    let root = tempfile::tempdir().unwrap();
    let config = RuntimeConfig {
        server_binary: root.path().join("no-such-server"),
        ..config(root.path().join("data"))
    };

    let result = DesktopRuntime::start(&config, Arc::new(InMemoryStore::default())).await;

    assert!(matches!(result, Err(RuntimeError::Process(_))));
    assert!(
        !tokio::fs::try_exists(config.paths.postgres_data().join("postmaster.pid"))
            .await
            .unwrap(),
        "postgres must be stopped again when the server can't even be spawned"
    );
}

/// How the server says it created its admin with the well-known password.
const DEFAULT_PASSWORD_LOGGED: &str = "password: admin";

#[tokio::test]
#[ignore = "requires ASSIMILATE_TEST_PG_INSTALL_DIR, ASSIMILATE_TEST_SERVER_BIN and \
            ASSIMILATE_TEST_AGENT_BIN"]
async fn a_fresh_server_never_has_the_default_password_and_never_logs_the_generated_one() {
    let store = Arc::new(InMemoryStore::default());
    let password = load_or_create(store.as_ref(), SecretName::AdminPassword).unwrap();
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path().to_path_buf());

    let runtime = DesktopRuntime::start(&config, store).await.unwrap();
    runtime.shutdown().await.unwrap();

    let log = server_log(&config).await;
    assert!(log.contains("admin user created"), "{log}");
    assert!(!log.contains(DEFAULT_PASSWORD_LOGGED), "{log}");
    assert!(!log.contains(password.expose()));
}

#[tokio::test]
#[ignore = "requires ASSIMILATE_TEST_PG_INSTALL_DIR, ASSIMILATE_TEST_SERVER_BIN and \
            ASSIMILATE_TEST_AGENT_BIN"]
async fn an_install_that_still_has_the_default_password_starts_and_rotates_it() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path().to_path_buf());
    let store: Arc<dyn SecretStore + Send + Sync> = Arc::new(InMemoryStore::default());
    install_with_the_default_password(&config, store.as_ref()).await;
    let log = server_log(&config).await;
    assert!(log.contains(DEFAULT_PASSWORD_LOGGED), "{log}");

    let runtime = DesktopRuntime::start(&config, store).await.unwrap();

    let default_login = reqwest::Client::new()
        .post(format!("{}/api/auth/login", runtime.server_url()))
        .json(&json!({"username": "admin", "password": "admin"}))
        .send()
        .await
        .unwrap();
    assert_eq!(default_login.status(), 401);
    runtime.shutdown().await.unwrap();
}

#[tokio::test]
#[ignore = "requires ASSIMILATE_TEST_PG_INSTALL_DIR, ASSIMILATE_TEST_SERVER_BIN and \
            ASSIMILATE_TEST_AGENT_BIN"]
async fn a_squatter_is_never_contacted_while_the_server_has_not_said_where_it_listens() {
    let root = tempfile::tempdir().unwrap();
    let config = RuntimeConfig {
        server_binary: never_announcing(root.path()).await,
        startup_timeout: Duration::from_secs(3),
        ..config(root.path().join("data"))
    };

    let (error, squatter_got) = start_beside_a_squatter(&config).await;

    assert!(matches!(
        error,
        Some(RuntimeError::Provision(ProvisionError::NotHealthy(_)))
    ));
    assert_eq!(squatter_got, None);
}

#[tokio::test]
#[ignore = "requires ASSIMILATE_TEST_PG_INSTALL_DIR, ASSIMILATE_TEST_SERVER_BIN and \
            ASSIMILATE_TEST_AGENT_BIN"]
async fn a_squatter_is_never_contacted_when_the_server_exits() {
    let root = tempfile::tempdir().unwrap();
    let config = RuntimeConfig {
        server_binary: exiting_with_3(root.path()).await,
        ..config(root.path().join("data"))
    };

    let (error, squatter_got) = start_beside_a_squatter(&config).await;

    assert!(matches!(error, Some(RuntimeError::ServerExited(_))));
    assert_eq!(squatter_got, None);
}

#[tokio::test]
#[ignore = "requires ASSIMILATE_TEST_PG_INSTALL_DIR"]
async fn the_database_server_runs_with_fsync_on() {
    let root = tempfile::tempdir().unwrap();
    let config = PostgresConfig {
        install_dir: env_path("ASSIMILATE_TEST_PG_INSTALL_DIR"),
        superuser_password: Secret::generate(),
        port: free_loopback_port().unwrap(),
    };
    let postgres = EmbeddedPostgres::start(&DesktopPaths::at(root.path().to_path_buf()), &config)
        .await
        .unwrap();

    let mut connection = PgConnection::connect(postgres.database_url().expose())
        .await
        .unwrap();
    let fsync: String = sqlx::query_scalar("SHOW fsync")
        .fetch_one(&mut connection)
        .await
        .unwrap();
    connection.close().await.unwrap();
    postgres.stop().await.unwrap();

    assert_eq!(fsync, "on");
}
