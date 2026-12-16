// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Saving power settings that have the server log in over SSH in the
//! background asks for the host key first (docs/ssh-host-keys.md).

use std::time::Duration;

use axum::extract::{Path, Query, State};
use shared::{machines::UpdateMachinePowerRequest, ssh_host_keys::HostKeyStanding};
use sqlx::PgPool;
use tokio::net::TcpListener;

use super::update_machine_power;
use crate::{
    AppState,
    api::{
        agents::{UpdateAgentProcessRequest, update_agent_process},
        auth::{AuthUser, RequireAdmin},
        helpers::DomainQuery,
    },
    db::{self, AgentRow},
    error::{ApiError, ApiJson},
    ssh::host_keys,
    test_support::{
        AgentPowerPatch, TestSshServer, build_test_state, insert_auth_user, spawn_test_ssh_server,
        update_agent_power,
    },
};

/// A user with the built-in admin role, the only one that deletes
/// repositories, so that the saved machine reads back in full.
async fn admin(pool: &PgPool, username: &str) -> AuthUser {
    let auth = insert_auth_user(pool, username).await;
    let roles: Vec<i64> = db::list_roles(pool)
        .await
        .unwrap()
        .into_iter()
        .filter(|role| role.can_delete_repo)
        .map(|role| role.id)
        .collect();
    db::set_user_roles(pool, auth.user_id, &roles)
        .await
        .unwrap();
    auth
}

/// An agent called `hostname` that the server's key was deployed to, with
/// its agent process not started and its SSH destination `ssh_host`:`ssh_port`.
async fn deployed_agent(pool: &PgPool, hostname: &str, ssh_host: &str, ssh_port: u16) -> AgentRow {
    let agent = db::insert_agent(pool, hostname, None, "hash", None, None)
        .await
        .unwrap();
    db::update_last_ssh_user(pool, agent.id, "root")
        .await
        .unwrap();
    update_agent_power(
        pool,
        agent.id,
        AgentPowerPatch {
            wake: db::machines::MachinePowerPatch {
                wake_enabled: true,
                wake_mac_address: Some("3C:97:0E:2B:9A:44"),
                wake_broadcast_address: None,
                wake_timeout_seconds: 180,
                shutdown_after_backup: false,
            },
            process: db::AgentProcessPatch {
                start_agent_enabled: false,
                stop_agent_after_backup: false,
                ssh_host: Some(ssh_host),
                ssh_port: i32::from(ssh_port),
                agent_service_name: "assimilate-agent",
            },
        },
    )
    .await
    .unwrap()
}

/// Asks to start `hostname`'s agent over SSH at `ssh_host`:`ssh_port`, if
/// `start`, or only to keep that destination on file.
async fn save_process(
    state: &AppState,
    hostname: &str,
    ssh_host: &str,
    ssh_port: u16,
    start: bool,
) -> Result<AgentRow, ApiError> {
    let admin = admin(&state.pool, &format!("admin-{hostname}-{start}")).await;
    update_agent_process(
        State(state.clone()),
        RequireAdmin(admin),
        Path(hostname.to_owned()),
        Query(DomainQuery { domain: None }),
        ApiJson(UpdateAgentProcessRequest {
            start_agent_enabled: start,
            stop_agent_after_backup: start,
            ssh_host: Some(ssh_host.to_owned()),
            ssh_port: Some(i32::from(ssh_port)),
            agent_service_name: "assimilate-agent".to_owned(),
        }),
    )
    .await
    .map(drop)?;
    db::get_agent_by_hostname(&state.pool, hostname, None).await
}

/// Asks to shut machine `machine_id` down after a backup that woke it, if
/// `shutdown`, or only to wake it.
async fn save_power(
    state: &AppState,
    machine_id: i64,
    shutdown: bool,
) -> Result<db::machines::MachineRow, ApiError> {
    let admin = admin(&state.pool, &format!("admin-{machine_id}-{shutdown}")).await;
    update_machine_power(
        State(state.clone()),
        RequireAdmin(admin),
        Path(machine_id),
        ApiJson(UpdateMachinePowerRequest {
            wake_enabled: true,
            wake_mac_address: Some("3C:97:0E:2B:9A:44".to_owned()),
            wake_broadcast_address: None,
            wake_timeout_seconds: 240,
            shutdown_after_backup: shutdown,
        }),
    )
    .await
    .map(drop)?;
    db::machines::get_machine(&state.pool, machine_id).await
}

/// The scan a save was refused with.
fn refused_scan(result: Result<impl std::fmt::Debug, ApiError>) -> HostKeyStanding {
    match result {
        Err(ApiError::HostKeyRefused(scan)) => scan.standing(),
        other => panic!("expected a host key refusal, got {other:?}"),
    }
}

/// A test SSH server whose key nobody pinned.
async fn unpinned_server() -> TestSshServer {
    let server = spawn_test_ssh_server().await;
    host_keys::forget("127.0.0.1", server.port);
    server
}

/// Whether anything connected to `listener`.
async fn connected_to(listener: &TcpListener) -> bool {
    tokio::time::timeout(Duration::from_millis(200), listener.accept())
        .await
        .is_ok()
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn starting_an_agent_on_an_unpinned_host_is_refused_and_nothing_written(pool: PgPool) {
    let state = build_test_state(pool.clone(), b"power-host-key-test");
    let server = unpinned_server().await;
    deployed_agent(&pool, "unpinned-agent", "old.lan", 22).await;

    let standing =
        refused_scan(save_process(&state, "unpinned-agent", "127.0.0.1", server.port, true).await);
    server.shutdown().await;

    assert_eq!(standing, HostKeyStanding::Unpinned);
    let agent = db::get_agent_by_hostname(&pool, "unpinned-agent", None)
        .await
        .unwrap();
    assert!(!agent.start_agent_enabled);
    assert_eq!(agent.ssh_host.as_deref(), Some("old.lan"));
    assert_eq!(agent.ssh_port, 22);
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn starting_an_agent_on_a_host_whose_key_changed_is_refused(pool: PgPool) {
    let state = build_test_state(pool.clone(), b"power-host-key-test");
    let server = spawn_test_ssh_server().await;
    host_keys::remember("127.0.0.1", server.port, &host_keys::tests::key_line());
    deployed_agent(&pool, "changed-agent", "127.0.0.1", server.port).await;

    let standing =
        refused_scan(save_process(&state, "changed-agent", "127.0.0.1", server.port, true).await);
    server.shutdown().await;

    assert_eq!(standing, HostKeyStanding::Changed);
    let agent = db::get_agent_by_hostname(&pool, "changed-agent", None)
        .await
        .unwrap();
    assert!(!agent.start_agent_enabled);
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn starting_an_agent_on_a_pinned_host_is_saved(pool: PgPool) {
    let state = build_test_state(pool.clone(), b"power-host-key-test");
    let server = spawn_test_ssh_server().await;
    deployed_agent(&pool, "pinned-agent", "old.lan", 22).await;

    let port = server.port;
    let agent = save_process(&state, "pinned-agent", "127.0.0.1", port, true)
        .await
        .unwrap();
    server.shutdown().await;

    assert!(agent.start_agent_enabled);
    assert!(agent.stop_agent_after_backup);
    assert_eq!(agent.ssh_host.as_deref(), Some("127.0.0.1"));
    assert_eq!(agent.ssh_port, i32::from(port));
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn an_agent_process_that_logs_in_nowhere_is_saved_without_connecting(pool: PgPool) {
    let state = build_test_state(pool.clone(), b"power-host-key-test");
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    deployed_agent(&pool, "idle-agent", "old.lan", 22).await;

    let agent = save_process(&state, "idle-agent", "127.0.0.1", port, false)
        .await
        .unwrap();

    assert!(!connected_to(&listener).await);
    assert!(!agent.start_agent_enabled);
    assert_eq!(agent.ssh_host.as_deref(), Some("127.0.0.1"));
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn shutting_down_an_agent_machine_through_an_unpinned_host_is_refused(pool: PgPool) {
    let state = build_test_state(pool.clone(), b"power-host-key-test");
    let server = unpinned_server().await;
    let agent = deployed_agent(&pool, "unpinned-shutdown", "127.0.0.1", server.port).await;

    let standing = refused_scan(save_power(&state, agent.machine_id, true).await);
    server.shutdown().await;

    assert_eq!(standing, HostKeyStanding::Unpinned);
    let machine = db::machines::get_machine(&pool, agent.machine_id)
        .await
        .unwrap();
    assert!(!machine.shutdown_after_backup);
    assert_eq!(machine.wake_timeout_seconds, 180);
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn shutting_down_an_agent_machine_through_a_pinned_host_is_saved(pool: PgPool) {
    let state = build_test_state(pool.clone(), b"power-host-key-test");
    let server = spawn_test_ssh_server().await;
    let agent = deployed_agent(&pool, "pinned-shutdown", "127.0.0.1", server.port).await;

    let machine = save_power(&state, agent.machine_id, true).await.unwrap();
    server.shutdown().await;

    assert!(machine.shutdown_after_backup);
    assert_eq!(machine.wake_timeout_seconds, 240);
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn shutting_down_a_repository_host_whose_key_changed_is_refused(pool: PgPool) {
    let state = build_test_state(pool.clone(), b"power-host-key-test");
    let server = spawn_test_ssh_server().await;
    host_keys::remember("127.0.0.1", server.port, &host_keys::tests::key_line());
    let repo = db::insert_repo(
        &pool,
        &db::InsertRepoParams {
            name: "changed-host-repo",
            repo_path: "/backup/changed",
            ssh_user: "borg",
            ssh_host: "127.0.0.1",
            ssh_port: i32::from(server.port),
            passphrase_encrypted: b"irrelevant",
            compression: "lz4",
            encryption: "none",
            owner_id: None,
            sync_schedule: None,
        },
    )
    .await
    .unwrap();
    let machine_id = db::machines::repo_host_machine_id(&pool, repo.repo_host_id)
        .await
        .unwrap();

    let standing = refused_scan(save_power(&state, machine_id, true).await);
    server.shutdown().await;

    assert_eq!(standing, HostKeyStanding::Changed);
    let machine = db::machines::get_machine(&pool, machine_id).await.unwrap();
    assert!(!machine.shutdown_after_backup);
    assert!(!machine.wake_enabled);
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn waking_a_machine_without_shutting_it_down_is_saved_without_connecting(pool: PgPool) {
    let state = build_test_state(pool.clone(), b"power-host-key-test");
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let agent = deployed_agent(&pool, "wake-only", "127.0.0.1", port).await;

    let machine = save_power(&state, agent.machine_id, false).await.unwrap();

    assert!(!connected_to(&listener).await);
    assert!(!machine.shutdown_after_backup);
    assert_eq!(machine.wake_timeout_seconds, 240);
}

#[test]
fn a_machine_is_shut_down_through_its_agent_and_its_repository_host() {
    use crate::db::machines::{MachineAgentRole, MachineRepoHostRole, MachineRoles};

    let agent = |ssh_host: Option<&str>| MachineAgentRole {
        id: 1,
        hostname: "web-01".to_owned(),
        domain: None,
        ssh_host: ssh_host.map(str::to_owned),
        ssh_port: 2222,
        last_ssh_user: Some("root".to_owned()),
    };
    let roles = MachineRoles {
        agent: Some(agent(Some("web-01.lan"))),
        repo_host: Some(MachineRepoHostRole {
            id: 7,
            ssh_host: "store.lan".to_owned(),
            ssh_port: 23,
        }),
        dependencies: Vec::new(),
    };
    assert_eq!(
        super::shutdown_addresses(&roles),
        vec![("web-01.lan", 2222), ("store.lan", 23)]
    );

    let roles = MachineRoles {
        agent: Some(agent(Some(""))),
        ..MachineRoles::default()
    };
    assert_eq!(super::shutdown_addresses(&roles), Vec::<(&str, u16)>::new());
    let roles = MachineRoles {
        agent: Some(agent(None)),
        ..MachineRoles::default()
    };
    assert_eq!(super::shutdown_addresses(&roles), Vec::<(&str, u16)>::new());
}
