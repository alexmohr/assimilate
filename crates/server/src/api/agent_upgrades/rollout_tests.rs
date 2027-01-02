// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! A rollout through the API, from its start to its dismissal, run by the
//! live driver against agents that are offline, gone or unreachable over SSH.

use std::{sync::Arc, time::Duration};

use axum::extract::{Path, State};
use shared::{
    audit::AuditEvent,
    responses::{
        RetryUpgradeHostRequest, StartUpgradeRolloutRequest, UpgradeHostRequest, UpgradeHostState,
        UpgradeMethod, UpgradeRolloutResponse, UpgradeRolloutState, UpgradeSshCredentials,
    },
};
use sqlx::PgPool;

use super::{
    dismiss_rollout, get_rollout, plan, retry_host, start_rollout, stop_rollout, tests::admin,
};
use crate::{
    AppState,
    api::{audit_trail::ClientIp, auth::AuthUser, deploy::DeployRequester},
    db,
    error::{ApiError, ApiJson},
    ssh,
    test_support::{TestSshKeyDir, audit_events, build_test_state, insert_auth_user},
    upgrade_rollout::{LiveDriver, PlannedHost, RolloutError},
};

const TARGET: &str = "2.0.0";

#[test]
fn a_refused_rollout_request_is_not_found_or_a_conflict() {
    for error in [RolloutError::NotFound, RolloutError::NotInRollout] {
        assert!(matches!(ApiError::from(error), ApiError::NotFound(_)));
    }
    for error in [
        RolloutError::AlreadyRunning,
        RolloutError::NotFailed,
        RolloutError::Stopping,
        RolloutError::StillRunning,
    ] {
        assert!(
            matches!(ApiError::from(error), ApiError::Conflict(message) if message == error.to_string())
        );
    }
}

fn state(pool: &PgPool) -> AppState {
    build_test_state(pool.clone(), b"agent-rollout-test-key")
}

/// A user who may upgrade agents but is not an admin.
async fn upgrader(pool: &PgPool, username: &str) -> AuthUser {
    let auth = insert_auth_user(pool, username).await;
    let role = db::insert_role(
        pool,
        &db::InsertRoleParams {
            name: username,
            can_create_agent: false,
            can_delete_agent: false,
            can_delete_own_agent: false,
            can_create_repo: false,
            can_delete_repo: false,
            can_delete_own_repo: false,
            can_create_schedule: false,
            can_delete_schedule: false,
            can_delete_own_schedule: false,
            can_manage_tags: false,
            can_view_all_repos: false,
            can_manage_tunnels: false,
            can_upgrade_agent: true,
            can_view_all_agents: false,
        },
    )
    .await
    .unwrap();
    db::set_user_roles(pool, auth.user_id, &[role.id])
        .await
        .unwrap();
    auth
}

async fn agent(pool: &PgPool, hostname: &str, version: &str) -> db::AgentRow {
    let agent = db::insert_agent(pool, hostname, None, "hash", None, None)
        .await
        .unwrap();
    db::update_last_seen_and_version(pool, agent.id, version, None, None, None)
        .await
        .unwrap();
    db::get_agent_by_id(pool, agent.id).await.unwrap()
}

/// A loopback port nothing listens on, whose host key counts as pinned, so
/// a deploy to it passes every check and fails to connect.
async fn closed_pinned_port() -> u16 {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    ssh::host_keys::remember(
        "127.0.0.1",
        port,
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIClosedPortOfTheRolloutTest",
    );
    port
}

/// An agent reached over SSH at `port` on the loopback, last deployed as
/// `root`.
async fn ssh_agent(pool: &PgPool, hostname: &str, port: u16) -> db::AgentRow {
    let agent = agent(pool, hostname, "1.0.0").await;
    db::update_agent_process(
        pool,
        agent.id,
        db::AgentProcessPatch {
            start_agent_enabled: false,
            stop_agent_after_backup: false,
            ssh_host: Some("127.0.0.1"),
            ssh_port: i32::from(port),
            agent_service_name: "assimilate-agent",
        },
    )
    .await
    .unwrap();
    db::update_last_ssh_user(pool, agent.id, "root")
        .await
        .unwrap();
    db::get_agent_by_id(pool, agent.id).await.unwrap()
}

fn host(agent_id: i64, method: UpgradeMethod) -> UpgradeHostRequest {
    UpgradeHostRequest {
        agent_id,
        method,
        ssh: None,
    }
}

async fn start(
    state: &AppState,
    auth: &AuthUser,
    hosts: Vec<UpgradeHostRequest>,
) -> Result<UpgradeRolloutResponse, ApiError> {
    start_rollout(
        State(state.clone()),
        auth.clone(),
        ClientIp::default(),
        ApiJson(StartUpgradeRolloutRequest {
            hosts,
            concurrency: 4,
        }),
    )
    .await
    .map(|(_, rollout)| rollout.0)
}

async fn retry(
    state: &AppState,
    auth: &AuthUser,
    agent_id: i64,
    ssh: Option<UpgradeSshCredentials>,
) -> Result<UpgradeRolloutResponse, ApiError> {
    retry_host(
        State(state.clone()),
        auth.clone(),
        ClientIp::default(),
        Path(agent_id),
        ApiJson(RetryUpgradeHostRequest { ssh }),
    )
    .await
    .map(|rollout| rollout.0)
}

fn state_of(state: &AppState, agent_id: i64) -> Option<UpgradeHostState> {
    state.upgrade_rollouts.status().and_then(|rollout| {
        rollout
            .hosts
            .iter()
            .find(|host| host.agent_id == agent_id)
            .map(|host| host.state)
    })
}

/// Waits until `agent_id`'s host of the rollout is in `expected`.
async fn until_host(state: &AppState, agent_id: i64, expected: UpgradeHostState) {
    for _ in 0..200 {
        if state_of(state, agent_id) == Some(expected) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!(
        "agent {agent_id} never reached {expected:?}: {:?}",
        state.upgrade_rollouts.status()
    );
}

/// Waits until the rollout has finished.
async fn until_finished(state: &AppState) {
    for _ in 0..200 {
        if state
            .upgrade_rollouts
            .status()
            .is_some_and(|rollout| rollout.state == UpgradeRolloutState::Finished)
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!(
        "the rollout never finished: {:?}",
        state.upgrade_rollouts.status()
    );
}

/// Agents cannot update themselves with a build CI did not sign: a server
/// without a signature refuses to let them try, and still upgrades over SSH.
#[cfg(unix)]
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn agents_update_themselves_only_with_a_signed_build(pool: PgPool) {
    let state = state(&pool);
    let _binaries = crate::test_support::TestAgentBinaryDir::setup(TARGET, false).await;
    let auth = admin(&pool, "unsigned-admin").await;
    let agent = agent(&pool, "unsigned-host", TARGET).await;

    let refused = start(
        &state,
        &auth,
        vec![host(agent.id, UpgradeMethod::SelfUpdate)],
    )
    .await;
    assert!(
        matches!(&refused, Err(ApiError::BadRequest(message)) if message.contains("no signature")),
        "{refused:?}"
    );

    let over_ssh = start(&state, &auth, vec![host(agent.id, UpgradeMethod::Ssh)])
        .await
        .unwrap();
    assert_eq!(over_ssh.target_version, TARGET);
    assert_eq!(
        over_ssh.hosts.first().map(|host| host.state),
        Some(UpgradeHostState::Done),
        "an agent already on the target has nothing to do"
    );
}

/// A holder of **Upgrade Agent** who is not an admin can neither put a
/// hidden agent in a rollout, nor see it in one an admin started, nor stop or
/// dismiss that rollout.
#[cfg(unix)]
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_hidden_agent_is_the_admins_alone_in_a_rollout(pool: PgPool) {
    let state = state(&pool);
    let _binaries = crate::test_support::TestAgentBinaryDir::setup(TARGET, true).await;
    let admin = admin(&pool, "rollout-admin").await;
    let upgrader = upgrader(&pool, "rollout-upgrader").await;
    let hidden = agent(&pool, "hidden-rollout-host", TARGET).await;
    db::set_agent_hidden(&pool, hidden.id, true).await.unwrap();
    let shown = agent(&pool, "shown-rollout-host", TARGET).await;

    let refused = start(
        &state,
        &upgrader,
        vec![host(hidden.id, UpgradeMethod::SelfUpdate)],
    )
    .await;
    assert!(
        matches!(&refused, Err(ApiError::NotFound(_))),
        "{refused:?}"
    );

    let started = start(
        &state,
        &admin,
        vec![
            host(hidden.id, UpgradeMethod::SelfUpdate),
            host(shown.id, UpgradeMethod::SelfUpdate),
        ],
    )
    .await
    .unwrap();
    assert_eq!(started.hosts.len(), 2);

    let seen = get_rollout(State(state.clone()), upgrader.clone())
        .await
        .unwrap()
        .0;
    let seen: Vec<i64> = seen.hosts.iter().map(|host| host.agent_id).collect();
    assert_eq!(seen, [shown.id]);

    let stopped = stop_rollout(State(state.clone()), upgrader.clone()).await;
    assert!(
        matches!(&stopped, Err(ApiError::Forbidden(_))),
        "{stopped:?}"
    );
    let dismissed = dismiss_rollout(State(state.clone()), upgrader).await;
    assert!(
        matches!(&dismissed, Err(ApiError::Forbidden(_))),
        "{dismissed:?}"
    );
    assert!(state.upgrade_rollouts.status().is_some());
}

/// An admin starts a rollout, follows it, retries the hosts that failed,
/// stops it and dismisses it; its start is audited.
#[cfg(unix)]
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn an_admin_runs_a_rollout_from_start_to_dismissal(pool: PgPool) {
    let state = state(&pool);
    let _binaries = crate::test_support::TestAgentBinaryDir::setup(TARGET, true).await;
    let _key = TestSshKeyDir::setup().await;
    let auth = admin(&pool, "rollout-runner").await;
    let current = agent(&pool, "current-host", TARGET).await;
    let offline = agent(&pool, "offline-host", "1.0.0").await;
    let closed = agent(&pool, "closed-host", "1.0.0").await;
    // Listed as connected, but its connection is gone: asking it fails.
    let (sender, receiver) = tokio::sync::mpsc::channel(1);
    drop(receiver);
    state
        .registry
        .register(closed.id, sender, false, None, Some("old".to_owned()))
        .await;
    let port = closed_pinned_port().await;
    let unreachable = ssh_agent(&pool, "unreachable-host", port).await;

    let started = start(
        &state,
        &auth,
        vec![
            host(current.id, UpgradeMethod::SelfUpdate),
            host(offline.id, UpgradeMethod::SelfUpdate),
            host(closed.id, UpgradeMethod::SelfUpdate),
            host(unreachable.id, UpgradeMethod::Ssh),
        ],
    )
    .await
    .unwrap();
    assert_eq!(started.state, UpgradeRolloutState::Running);
    assert_eq!(started.target_version, TARGET);
    assert_eq!(
        started
            .hosts
            .iter()
            .map(|host| host.state)
            .collect::<Vec<_>>(),
        [
            UpgradeHostState::Done,
            UpgradeHostState::Queued,
            UpgradeHostState::Queued,
            UpgradeHostState::Queued,
        ]
    );
    // The rollout's hosts may already be under way, and audited, by now.
    let audited = audit_events(&pool).await.into_iter().any(|event| {
        matches!(
            event,
            AuditEvent::StartAgentUpgradeRollout { target_version, concurrency: 4, hosts }
                if target_version == TARGET && hosts.len() == 4
        )
    });
    assert!(audited, "the rollout's start is audited");
    let again = start(
        &state,
        &auth,
        vec![host(offline.id, UpgradeMethod::SelfUpdate)],
    )
    .await;
    assert!(matches!(again, Err(ApiError::Conflict(_))), "{again:?}");

    until_host(&state, offline.id, UpgradeHostState::WaitingForConnection).await;
    until_host(&state, closed.id, UpgradeHostState::Failed).await;
    until_host(&state, unreachable.id, UpgradeHostState::Failed).await;
    let read = get_rollout(State(state.clone()), auth.clone())
        .await
        .unwrap()
        .0;
    assert_eq!(read.hosts.len(), 4);

    let waiting = retry(&state, &auth, offline.id, None).await;
    assert!(matches!(waiting, Err(ApiError::Conflict(_))), "{waiting:?}");
    let retried = retry(&state, &auth, closed.id, None).await.unwrap();
    assert_eq!(
        retried
            .hosts
            .iter()
            .find(|host| host.agent_id == closed.id)
            .map(|host| host.state),
        Some(UpgradeHostState::Queued)
    );
    until_host(&state, closed.id, UpgradeHostState::Failed).await;

    let as_borg = UpgradeSshCredentials {
        host: None,
        user: Some("borg".to_owned()),
        port: Some(port),
        password: None,
    };
    retry(&state, &auth, unreachable.id, Some(as_borg))
        .await
        .unwrap();
    until_host(&state, unreachable.id, UpgradeHostState::Failed).await;
    retry(&state, &auth, unreachable.id, None).await.unwrap();
    until_host(&state, unreachable.id, UpgradeHostState::Failed).await;

    let stopping = stop_rollout(State(state.clone()), auth.clone())
        .await
        .unwrap()
        .0;
    assert_ne!(stopping.state, UpgradeRolloutState::Running);
    until_finished(&state).await;
    assert_eq!(
        state_of(&state, offline.id),
        Some(UpgradeHostState::Stopped)
    );
    dismiss_rollout(State(state.clone()), auth.clone())
        .await
        .unwrap();
    let gone = get_rollout(State(state), auth).await;
    assert!(matches!(gone, Err(ApiError::NotFound(_))), "{gone:?}");
}

/// A host upgraded over SSH that failed without SSH details is retried at
/// the destination recorded for its agent.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_retry_without_ssh_details_uses_the_agents_recorded_destination(pool: PgPool) {
    let state = state(&pool);
    let _key = TestSshKeyDir::setup().await;
    let auth = admin(&pool, "recorded-retrier").await;
    let port = closed_pinned_port().await;
    let agent = ssh_agent(&pool, "recorded-host", port).await;
    let driver = Arc::new(LiveDriver::new(
        state.clone(),
        DeployRequester::new(&auth, ClientIp::default()),
    ));
    state
        .upgrade_rollouts
        .start(
            TARGET.to_owned(),
            1,
            vec![PlannedHost {
                agent_id: agent.id,
                hostname: agent.hostname.clone(),
                domain: None,
                from_version: agent.agent_version.clone(),
                method: UpgradeMethod::Ssh,
                ssh: None,
                already_current: false,
            }],
            driver,
        )
        .unwrap();
    until_host(&state, agent.id, UpgradeHostState::Failed).await;

    let retried = retry(&state, &auth, agent.id, None).await.unwrap();

    assert_eq!(
        retried.hosts.first().map(|host| host.state),
        Some(UpgradeHostState::Queued)
    );
    until_host(&state, agent.id, UpgradeHostState::Failed).await;
    let (method, ssh) = state.upgrade_rollouts.retryable(agent.id).unwrap();
    assert_eq!(method, UpgradeMethod::Ssh);
    let ssh = ssh.unwrap();
    assert_eq!(
        (ssh.host.as_str(), ssh.port, ssh.user.as_str()),
        ("127.0.0.1", port, "root")
    );
}

/// Two rollouts asked for at once are both checked before either starts,
/// which takes a while with a binary slow to say its version: the first
/// runs, and the second is refused as a conflict when it would start.
#[cfg(unix)]
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn of_two_rollouts_asked_for_at_once_one_runs(pool: PgPool) {
    let state = state(&pool);
    let _binaries =
        crate::test_support::TestAgentBinaryDir::setup_answering_after(TARGET, true, 1).await;
    let auth = admin(&pool, "eager-admin").await;
    let offline = agent(&pool, "eager-host", "1.0.0").await;
    let hosts = vec![host(offline.id, UpgradeMethod::SelfUpdate)];

    let first = tokio::spawn({
        let (state, auth, hosts) = (state.clone(), auth.clone(), hosts.clone());
        async move { start(&state, &auth, hosts).await }
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        state.upgrade_rollouts.status().is_none(),
        "the first is still being checked"
    );
    let second = start(&state, &auth, hosts).await;

    first.await.unwrap().unwrap();
    let refused = second.unwrap_err();
    assert!(
        matches!(&refused, ApiError::Conflict(message) if message.contains("already running")),
        "{refused:?}"
    );
}

/// An SSH password longer than any real one is refused.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn an_overlong_ssh_password_is_refused(pool: PgPool) {
    let agent = agent(&pool, "password-host", "1.0.0").await;
    let credentials = UpgradeSshCredentials {
        host: None,
        user: Some("root".to_owned()),
        port: None,
        password: Some("p".repeat(1025)),
    };

    let refused = plan::ssh_target(&agent, Some(&credentials));

    assert!(
        matches!(&refused, Err(ApiError::BadRequest(message)) if message.contains("ssh.password")),
        "{refused:?}"
    );
}
