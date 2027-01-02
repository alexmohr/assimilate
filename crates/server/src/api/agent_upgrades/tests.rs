// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Checking an upgrade rollout before it starts, and the host policies that
//! refuse what the server asks.

use axum::extract::{Path, Query, State};
use shared::{
    host_policy::{HostPolicy, HostPolicyReport, PolicySource, SelfUpdateStatus},
    responses::{StartUpgradeRolloutRequest, UpgradeHostRequest, UpgradeSshCredentials},
};
use sqlx::PgPool;

use super::{plan, *};
use crate::{
    api::{deploy::DeployAgentRequest, helpers::DomainQuery},
    test_support::{build_test_state, insert_auth_user},
    upgrade_rollout::SshTarget,
};

fn request(agents: &[i64], concurrency: u8) -> StartUpgradeRolloutRequest {
    StartUpgradeRolloutRequest {
        hosts: agents
            .iter()
            .map(|&agent_id| UpgradeHostRequest {
                agent_id,
                method: UpgradeMethod::SelfUpdate,
                ssh: None,
            })
            .collect(),
        concurrency,
    }
}

fn refusal(result: Result<(), ApiError>) -> String {
    match result {
        Err(ApiError::BadRequest(message)) => message,
        other => panic!("expected a bad request, got {other:?}"),
    }
}

#[test]
fn a_rollout_needs_hosts_each_once_and_a_sane_concurrency() {
    assert!(plan::check_shape(&request(&[1, 2], 2)).is_ok());
    assert!(plan::check_shape(&request(&[1], 16)).is_ok());

    assert!(refusal(plan::check_shape(&request(&[], 1))).contains("at least one"));
    assert!(refusal(plan::check_shape(&request(&[1], 0))).contains("between 1 and 16"));
    assert!(refusal(plan::check_shape(&request(&[1], 17))).contains("between 1 and 16"));
    assert!(refusal(plan::check_shape(&request(&[1, 2, 1], 1))).contains("twice"));
    let too_many: Vec<i64> = (0..=i64::try_from(plan::MAX_HOSTS).unwrap()).collect();
    assert!(refusal(plan::check_shape(&request(&too_many, 1))).contains("at most"));
}

fn report(self_update: SelfUpdateStatus, ssh_deploy: bool) -> HostPolicyReport {
    HostPolicyReport {
        policy: HostPolicy {
            ssh_deploy,
            ..HostPolicy::default()
        },
        source: PolicySource::File,
        hook_scripts: Vec::new(),
        runs_as_root: true,
        user: None,
        self_update,
        release_key: None,
        vm_helper: None,
    }
}

async fn agent_with_policy(
    pool: &PgPool,
    hostname: &str,
    policy: Option<HostPolicyReport>,
) -> db::AgentRow {
    let agent = db::insert_agent(pool, hostname, None, "hash", None, None)
        .await
        .expect("insert agent");
    if let Some(policy) = policy {
        db::set_agent_host_policy(pool, agent.id, &policy)
            .await
            .expect("record policy");
    }
    db::get_agent_by_id(pool, agent.id).await.expect("agent")
}

pub(super) async fn admin(pool: &PgPool, username: &str) -> AuthUser {
    let auth = insert_auth_user(pool, username).await;
    let roles = db::list_roles(pool).await.unwrap();
    let role = roles.iter().find(|role| role.name == "admin").unwrap();
    db::set_user_roles(pool, auth.user_id, &[role.id])
        .await
        .unwrap();
    auth
}

/// The host's policy, not the server, decides whether its agent updates
/// itself: a host that said it cannot is refused before the rollout starts.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_host_that_cannot_update_itself_is_refused(pool: PgPool) {
    let never = agent_with_policy(&pool, "old-agent", None).await;
    assert!(plan::check_self_update(&never).is_ok());
    let ready =
        agent_with_policy(&pool, "ready", Some(report(SelfUpdateStatus::Ready, true))).await;
    assert!(plan::check_self_update(&ready).is_ok());

    let off = agent_with_policy(
        &pool,
        "updates-off",
        Some(HostPolicyReport {
            policy: HostPolicy {
                updates: shared::host_policy::UpdatePolicy::Off,
                ..HostPolicy::default()
            },
            ..report(SelfUpdateStatus::Ready, true)
        }),
    )
    .await;
    assert!(refusal(plan::check_self_update(&off)).contains("turns updates from the server off"));

    for (hostname, status, reason) in [
        (
            "off",
            SelfUpdateStatus::DisabledByHost,
            "turns updates from the server off",
        ),
        (
            "bare",
            SelfUpdateStatus::NoUpdater,
            "upgrade it over SSH once",
        ),
        ("keyless", SelfUpdateStatus::NoReleaseKey, "no release key"),
        ("mac", SelfUpdateStatus::Unsupported, "no updater"),
    ] {
        let agent = agent_with_policy(&pool, hostname, Some(report(status, true))).await;

        let message = refusal(plan::check_self_update(&agent));

        assert!(message.starts_with(hostname), "{message}");
        assert!(message.contains(reason), "{message}");
    }
}

/// Each agent needs the build for its own system.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_self_update_needs_the_signed_build_for_its_system(pool: PgPool) {
    let linux =
        agent_with_policy(&pool, "linux", Some(report(SelfUpdateStatus::Ready, true))).await;
    let never = agent_with_policy(&pool, "old-agent", None).await;
    let windows = agent_with_policy(
        &pool,
        "windows",
        Some(HostPolicyReport {
            source: PolicySource::Unsupported,
            ..report(SelfUpdateStatus::Ready, true)
        }),
    )
    .await;
    let only_linux = plan::SignedBuilds {
        linux: true,
        windows: false,
    };
    let only_windows = plan::SignedBuilds {
        linux: false,
        windows: true,
    };

    for agent in [&linux, &never] {
        assert!(only_linux.check_for(agent).is_ok());
        assert!(refusal(only_windows.check_for(agent)).contains("no signature"));
    }
    assert!(only_windows.check_for(&windows).is_ok());
    assert!(refusal(only_linux.check_for(&windows)).contains("no signed Windows agent"));
}

/// An SSH upgrade goes where the agent was last deployed, as whom it was
/// deployed, unless told otherwise.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn an_ssh_host_defaults_to_where_the_agent_was_deployed(pool: PgPool) {
    let agent = agent_with_policy(&pool, "web-01", None).await;
    let never_deployed = plan::ssh_target(&agent, None);
    assert!(
        matches!(
            &never_deployed,
            Err(ApiError::BadRequest(message)) if message.contains("SSH user")
        ),
        "{never_deployed:?}"
    );

    db::update_last_ssh_user(&pool, agent.id, "borg")
        .await
        .unwrap();
    let agent = db::get_agent_by_id(&pool, agent.id).await.unwrap();
    let target = plan::ssh_target(&agent, None).unwrap();
    assert_eq!(
        (target.host.as_str(), target.user.as_str(), target.port),
        ("web-01", "borg", 22)
    );
    assert_eq!(target.password, None);

    let given = UpgradeSshCredentials {
        host: None,
        user: Some("root".to_owned()),
        port: Some(2222),
        password: Some(String::new()),
    };
    let target = plan::ssh_target(&agent, Some(&given)).unwrap();
    assert_eq!((target.user.as_str(), target.port), ("root", 2222));
    assert_eq!(
        target.password, None,
        "an empty password means the admin key"
    );
}

/// An SSH upgrade goes to the host given, for a machine reached under
/// another name than its hostname; the power settings' port only follows
/// their host, and a value that is not a host name is refused.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn an_ssh_host_given_overrides_the_hostname(pool: PgPool) {
    let mut agent = agent_with_policy(&pool, "web-01", None).await;
    agent.last_ssh_user = Some("borg".to_owned());
    let at = |host: &str| UpgradeSshCredentials {
        host: Some(host.to_owned()),
        user: None,
        port: None,
        password: None,
    };

    let target = plan::ssh_target(&agent, Some(&at(" web-01.example.com "))).unwrap();
    assert_eq!(
        (target.host.as_str(), target.user.as_str(), target.port),
        ("web-01.example.com", "borg", 22)
    );
    let blank = plan::ssh_target(&agent, Some(&at("  "))).unwrap();
    assert_eq!(blank.host, "web-01", "a blank host keeps the hostname");

    agent.ssh_host = Some("10.0.0.5".to_owned());
    agent.ssh_port = 2222;
    let power = plan::ssh_target(&agent, Some(&at("10.0.0.5"))).unwrap();
    assert_eq!((power.host.as_str(), power.port), ("10.0.0.5", 2222));
    let elsewhere = plan::ssh_target(&agent, Some(&at("web-01.lan"))).unwrap();
    assert_eq!(
        (elsewhere.host.as_str(), elsewhere.port),
        ("web-01.lan", 22)
    );

    for bad in ["-oProxyCommand=x", "web 01", "web\n01", &"a".repeat(254)] {
        let refused = plan::ssh_target(&agent, Some(&at(bad)));
        assert!(
            matches!(&refused, Err(ApiError::BadRequest(message)) if message.contains("ssh.host")),
            "{bad}: {refused:?}"
        );
    }
}

/// A host whose policy turns deploy over SSH off is refused by the deploy
/// dialog and by a rollout alike, before anything connects to it.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_host_that_turns_ssh_deploy_off_is_refused(pool: PgPool) {
    let state = build_test_state(pool.clone(), b"agent-upgrade-test-key");
    let auth = admin(&pool, "upgrade-admin").await;
    let agent = agent_with_policy(
        &pool,
        "locked",
        Some(report(SelfUpdateStatus::Ready, false)),
    )
    .await;

    let deploy = crate::api::deploy::deploy_agent(
        State(state.clone()),
        auth,
        ClientIp::default(),
        Path("locked".to_owned()),
        Query(DomainQuery { domain: None }),
        ApiJson(DeployAgentRequest {
            ssh_host: "192.0.2.1".to_owned(),
            ssh_user: "root".to_owned(),
            ssh_port: None,
            ssh_password: None,
            server_url: Some("https://backup.example".to_owned()),
            force: true,
        }),
    )
    .await;
    assert!(
        matches!(
            &deploy,
            Err(ApiError::Conflict(message)) if message.contains("turns deploy over SSH off")
        ),
        "{deploy:?}"
    );

    let target = SshTarget {
        host: "192.0.2.1".to_owned(),
        user: "root".to_owned(),
        port: 22,
        password: None,
    };
    let rollout = deploy::check_ssh_upgrade(deploy::DeployRole::Admin, &agent, &target).await;
    assert!(
        matches!(
            &rollout,
            Err(ApiError::Conflict(message)) if message.contains("turns deploy over SSH off")
        ),
        "{rollout:?}"
    );
}

/// Nothing is installed over SSH on a Mac, in a container or on Windows, so
/// the deploy dialog and a rollout both refuse one before connecting.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_host_without_systemd_is_refused_over_ssh(pool: PgPool) {
    let state = build_test_state(pool.clone(), b"agent-upgrade-test-key");
    let auth = admin(&pool, "upgrade-admin").await;
    let windows = HostPolicyReport {
        source: PolicySource::Unsupported,
        ..report(SelfUpdateStatus::Ready, true)
    };
    let target = SshTarget {
        host: "192.0.2.1".to_owned(),
        user: "root".to_owned(),
        port: 22,
        password: None,
    };

    for (hostname, policy) in [
        ("mac", report(SelfUpdateStatus::Unsupported, true)),
        ("windows", windows),
    ] {
        let agent = agent_with_policy(&pool, hostname, Some(policy)).await;
        let refused = format!("needs Linux with systemd, which the agent on {hostname}");

        let deploy = crate::api::deploy::deploy_agent(
            State(state.clone()),
            auth.clone(),
            ClientIp::default(),
            Path(hostname.to_owned()),
            Query(DomainQuery { domain: None }),
            ApiJson(DeployAgentRequest {
                ssh_host: "192.0.2.1".to_owned(),
                ssh_user: "root".to_owned(),
                ssh_port: None,
                ssh_password: None,
                server_url: Some("https://backup.example".to_owned()),
                force: true,
            }),
        )
        .await;
        assert!(
            matches!(&deploy, Err(ApiError::Conflict(message)) if message.contains(&refused)),
            "{deploy:?}"
        );

        let rollout = deploy::check_ssh_upgrade(deploy::DeployRole::Admin, &agent, &target).await;
        assert!(
            matches!(&rollout, Err(ApiError::Conflict(message)) if message.contains(&refused)),
            "{rollout:?}"
        );
    }
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn there_is_no_rollout_until_one_starts(pool: PgPool) {
    let state = build_test_state(pool.clone(), b"agent-upgrade-test-key");
    let auth = admin(&pool, "rollout-reader").await;

    let read = get_rollout(State(state.clone()), auth.clone()).await;
    assert!(
        matches!(read, Err(ApiError::NotFound(_))),
        "{:?}",
        read.err()
    );
    let stopped = stop_rollout(State(state.clone()), auth.clone()).await;
    assert!(
        matches!(stopped, Err(ApiError::NotFound(_))),
        "{:?}",
        stopped.err()
    );
    assert_eq!(
        dismiss_rollout(State(state), auth).await.unwrap(),
        StatusCode::NO_CONTENT
    );
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_user_without_upgrade_agent_cannot_start_a_rollout(pool: PgPool) {
    let state = build_test_state(pool.clone(), b"agent-upgrade-test-key");
    let auth = insert_auth_user(&pool, "no-upgrades").await;

    let started = start_rollout(
        State(state),
        auth,
        ClientIp::default(),
        ApiJson(request(&[1], 1)),
    )
    .await;

    assert!(
        matches!(started, Err(ApiError::Forbidden(_))),
        "{:?}",
        started.err()
    );
}
