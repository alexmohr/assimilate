// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Deploying over SSH for an upgrade rollout: the checks a host passes before
//! the rollout starts, and the deploy itself, which keeps the server URL the
//! host's unit has.

use std::time::Duration;

use shared::audit::{AgentDeployOutcome, AuditEvent};
use sqlx::PgPool;

use super::{DeployRequester, DeployRole, agent_runs, check_ssh_upgrade, upgrade_over_ssh};
use crate::{
    AppState,
    api::audit_trail::ClientIp,
    db,
    error::ApiError,
    ssh::{
        self,
        deploy_tests::{HostUnit, stand_in_host_with_unit},
    },
    test_support::{build_test_state, insert_auth_user},
    upgrade_rollout::{Progress, SshTarget},
};

/// The unit the stand-in host has: the agent runs as `borg` from
/// `/opt/agent`, with no server URL the deploy would change.
const HOST_UNIT: &str = concat!(
    "[Service]\n",
    "User=borg\n",
    "ExecStart=/opt/agent/assimilate-agent\n",
    "Environment=BORG_SERVER_URL=wss://backup.example\n",
);

fn state(pool: &PgPool) -> AppState {
    build_test_state(pool.clone(), b"agent-upgrade-deploy-test-key")
}

fn target(host: &str, port: u16, user: &str) -> SshTarget {
    SshTarget {
        host: host.to_owned(),
        user: user.to_owned(),
        port,
        password: Some("passw0rd-s3cret".to_owned()),
    }
}

async fn requester(pool: &PgPool, username: &str) -> DeployRequester {
    DeployRequester::new(&insert_auth_user(pool, username).await, ClientIp::default())
}

/// An agent that reports no commit count is judged by the version it
/// reports.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn an_agent_runs_the_version_it_last_reported(pool: PgPool) {
    let agent = db::insert_agent(&pool, "versioned-host", None, "hash", None, None)
        .await
        .unwrap();
    assert!(!agent_runs(&agent, "2.0.0"));

    db::update_last_seen_and_version(&pool, agent.id, "2.0.0", None, None, None)
        .await
        .unwrap();
    let agent = db::get_agent_by_id(&pool, agent.id).await.unwrap();

    assert!(agent_runs(&agent, "2.0.0"));
    assert!(!agent_runs(&agent, "2.1.0"));
}

/// A holder of **Upgrade Agent** who is not an admin may upgrade over SSH
/// only at the destination recorded for the agent, and only to a host whose
/// key is pinned.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn an_upgrader_upgrades_only_at_the_recorded_destination(pool: PgPool) {
    let agent = db::insert_agent(&pool, "pinned-upgrade-host", None, "hash", None, None)
        .await
        .unwrap();
    db::update_last_ssh_user(&pool, agent.id, "borg")
        .await
        .unwrap();
    let agent = db::get_agent_by_id(&pool, agent.id).await.unwrap();
    ssh::host_keys::remember(
        "pinned-upgrade-host",
        22,
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIPinnedForTheUpgradeTest",
    );

    check_ssh_upgrade(
        DeployRole::Upgrader,
        &agent,
        &target("pinned-upgrade-host", 22, "borg"),
    )
    .await
    .unwrap();

    let elsewhere = check_ssh_upgrade(
        DeployRole::Upgrader,
        &agent,
        &target("pinned-upgrade-host", 22, "root"),
    )
    .await;
    assert!(
        matches!(&elsewhere, Err(ApiError::Forbidden(message)) if message.contains("as borg")),
        "{elsewhere:?}"
    );
}

/// A rollout's SSH upgrade is the deploy the dialog runs: the host's own
/// unit is kept, with the server URL it has, the deployed version and user
/// are recorded, and the deploy is audited.
#[cfg(unix)]
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn an_upgrade_over_ssh_deploys_and_waits_for_the_agent(pool: PgPool) {
    let state = state(&pool);
    let _binaries = crate::test_support::TestAgentBinaryDir::setup("2.0.0", false).await;
    let agent = db::insert_agent(&pool, "ssh-upgrade-host", None, "hash", None, None)
        .await
        .unwrap();
    let (port, _recorded) = stand_in_host_with_unit(None, HostUnit::Present(HOST_UNIT)).await;
    let requester = requester(&pool, "ssh-upgrader").await;
    // The restarted agent connects back a while after the deploy starts, so
    // the upgrade reports its steps in the meantime.
    let registry = state.registry.clone();
    let agent_id = agent.id;
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(1500)).await;
        let (sender, _receiver) = tokio::sync::mpsc::channel(1);
        registry
            .register(agent_id, sender, false, None, Some("new".to_owned()))
            .await;
    });

    let result = upgrade_over_ssh(
        &state,
        &requester,
        agent.id,
        &target("127.0.0.1", port, "deployer"),
        &Progress::detached(),
    )
    .await;

    assert_eq!(result, Ok(()));
    let agent = db::get_agent_by_id(&pool, agent.id).await.unwrap();
    assert_eq!(agent.agent_version.as_deref(), Some("2.0.0"));
    assert_eq!(agent.last_ssh_user.as_deref(), Some("deployer"));
    let events = crate::test_support::audit_events(&pool).await;
    assert_eq!(
        events.first(),
        Some(&AuditEvent::FinishAgentDeploy {
            hostname: "ssh-upgrade-host".to_owned(),
            domain: None,
            outcome: AgentDeployOutcome::Succeeded,
            error: None,
        })
    );
    assert_eq!(
        events.get(1),
        Some(&AuditEvent::StartAgentDeploy {
            hostname: "ssh-upgrade-host".to_owned(),
            domain: None,
            ssh_host: "127.0.0.1".to_owned(),
            ssh_user: "deployer".to_owned(),
            ssh_port: port,
            server_url: String::new(),
            force: false,
        })
    );
}

/// An agent that already runs the version on offer is not deployed to: the
/// upgrade succeeds without connecting anywhere.
#[cfg(unix)]
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn an_upgrade_over_ssh_of_a_current_agent_does_nothing(pool: PgPool) {
    let state = state(&pool);
    let _binaries = crate::test_support::TestAgentBinaryDir::setup("2.0.0", false).await;
    let agent = db::insert_agent(&pool, "current-ssh-host", None, "hash", None, None)
        .await
        .unwrap();
    db::update_last_seen_and_version(&pool, agent.id, "2.0.0", None, None, None)
        .await
        .unwrap();
    let requester = requester(&pool, "current-upgrader").await;

    // Nothing listens on port 1: a deploy that connected would fail.
    let result = upgrade_over_ssh(
        &state,
        &requester,
        agent.id,
        &target("127.0.0.1", 1, "deployer"),
        &Progress::detached(),
    )
    .await;

    assert_eq!(result, Ok(()));
    assert!(matches!(
        crate::test_support::audit_events(&pool).await.first(),
        Some(AuditEvent::FinishAgentDeploy {
            outcome: AgentDeployOutcome::Skipped,
            ..
        })
    ));
}

/// An upgrade of an agent that is gone fails, saying so, without deploying.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn an_upgrade_over_ssh_of_an_unknown_agent_fails(pool: PgPool) {
    let state = state(&pool);
    let requester = requester(&pool, "lost-upgrader").await;

    let result = upgrade_over_ssh(
        &state,
        &requester,
        424_242,
        &target("127.0.0.1", 1, "deployer"),
        &Progress::detached(),
    )
    .await;

    assert!(
        result
            .as_ref()
            .is_err_and(|error| error.contains("not found")),
        "{result:?}"
    );
}

/// A deploy the host refuses fails the upgrade with the deploy's reason.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn an_upgrade_over_ssh_the_host_refuses_fails_with_its_reason(pool: PgPool) {
    let state = state(&pool);
    let agent = db::insert_agent(&pool, "refusing-ssh-host", None, "hash", None, None)
        .await
        .unwrap();
    let (port, _recorded) = stand_in_host_with_unit(None, HostUnit::Absent).await;
    let requester = requester(&pool, "refused-upgrader").await;

    let result = upgrade_over_ssh(
        &state,
        &requester,
        agent.id,
        &target("127.0.0.1", port, "deployer"),
        &Progress::detached(),
    )
    .await;

    assert!(
        result
            .as_ref()
            .is_err_and(|error| error.contains("an admin must deploy it")),
        "{result:?}"
    );
}
