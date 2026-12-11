// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use shared::types::{AcknowledgedFilter, ScheduleWakeOverride, SystemEventType};

use super::{PowerStep, report_refusal, warn_of_unpinned_hosts};
use crate::{
    db::{
        self, AgentRow, RepoRow, SystemEventRow, SystemEventScope, machines::MachinePowerPatch,
        ssh_host_keys::PowerHostOwner,
    },
    power::{
        PowerHostKey, ensure_agent_online, teardown_agent_power, teardown_repo_power, tests::Power,
    },
    ssh::SshError,
    test_support::{AgentPowerPatch, TestSshServer, spawn_test_ssh_server},
};

/// Every system event, newest first.
async fn events(pool: &sqlx::PgPool) -> Vec<SystemEventRow> {
    db::get_system_events(
        pool,
        50,
        AcknowledgedFilter::All,
        SystemEventScope::default(),
    )
    .await
    .unwrap()
}

/// A test SSH server whose key nobody pinned, as an agent host has after an
/// upgrade.
async fn unpinned_ssh_server() -> TestSshServer {
    let server = spawn_test_ssh_server().await;
    crate::ssh::host_keys::forget("127.0.0.1", server.port);
    server
}

/// The wake settings of a machine woken at a MAC address and shut down after
/// a backup that woke it, if `shutdown`.
const fn woken(shutdown: bool) -> MachinePowerPatch<'static> {
    MachinePowerPatch {
        wake_enabled: true,
        wake_mac_address: Some("3C:97:0E:2B:9A:44"),
        wake_broadcast_address: None,
        wake_timeout_seconds: 1,
        shutdown_after_backup: shutdown,
    }
}

/// An agent called `hostname`, with `wake` and its agent started (and
/// stopped, if `stop`) over SSH at `ssh_host` and `ssh_port`.
async fn agent(
    pool: &sqlx::PgPool,
    hostname: &str,
    wake: MachinePowerPatch<'_>,
    start: bool,
    stop: bool,
    ssh: Option<(&str, u16)>,
) -> AgentRow {
    let id = db::insert_agent(pool, hostname, None, "hash", None, None)
        .await
        .unwrap()
        .id;
    crate::test_support::update_agent_power(
        pool,
        id,
        AgentPowerPatch {
            wake,
            process: db::AgentProcessPatch {
                start_agent_enabled: start,
                stop_agent_after_backup: stop,
                ssh_host: ssh.map(|(host, _)| host),
                ssh_port: ssh.map_or(22, |(_, port)| i32::from(port)),
                agent_service_name: "assimilate-agent",
            },
        },
    )
    .await
    .unwrap()
}

/// A repository called `name` on `ssh_host`:`ssh_port`, its host shut down
/// after a backup that woke it.
async fn repo(pool: &sqlx::PgPool, name: &str, ssh_host: &str, ssh_port: u16) -> RepoRow {
    let repo = db::insert_repo(
        pool,
        &db::InsertRepoParams {
            name,
            repo_path: "/backup/unpinned",
            ssh_user: "borg",
            ssh_host,
            ssh_port: i32::from(ssh_port),
            passphrase_encrypted: b"irrelevant",
            compression: "lz4",
            encryption: "none",
            owner_id: None,
            sync_schedule: None,
        },
    )
    .await
    .unwrap();
    crate::test_support::update_repo_host_power(pool, repo.repo_host_id, woken(true))
        .await
        .unwrap();
    db::get_repo_by_id(pool, repo.id).await.unwrap()
}

/// The one refusal recorded, checked to name `step`, the host and where keys
/// are pinned.
fn assert_one_refusal(events: &[SystemEventRow], hostname: Option<&str>, expected: &str) {
    assert_eq!(events.len(), 1, "{events:?}");
    let event = events.first().unwrap();
    assert_eq!(event.event_type, SystemEventType::SshHostKeyRefused);
    assert_eq!(event.hostname.as_deref(), hostname);
    assert!(event.message.starts_with(expected), "{}", event.message);
    assert!(
        event.message.contains("is not pinned yet"),
        "{}",
        event.message
    );
    assert!(
        event
            .message
            .contains("System > SSH public key > Host keys"),
        "{}",
        event.message
    );
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn starting_an_agent_on_an_unpinned_host_is_recorded(pool: sqlx::PgPool) {
    let server = unpinned_ssh_server().await;
    let wake = MachinePowerPatch {
        wake_enabled: false,
        wake_mac_address: None,
        ..woken(false)
    };
    let agent = agent(
        &pool,
        "unpinned-start",
        wake,
        true,
        false,
        Some(("127.0.0.1", server.port)),
    )
    .await;
    let power = Power::new();

    let outcome = ensure_agent_online(
        power.ctx(&pool),
        &agent,
        1,
        "run-1",
        ScheduleWakeOverride::HostDefault,
    )
    .await;
    server.shutdown().await;

    assert!(!outcome.started_agent);
    assert_one_refusal(
        &events(&pool).await,
        Some("unpinned-start"),
        "Could not start the agent on 127.0.0.1: the SSH host key of 127.0.0.1:",
    );
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn shutting_down_an_unpinned_agent_host_is_recorded_once_while_unacknowledged(
    pool: sqlx::PgPool,
) {
    let server = unpinned_ssh_server().await;
    let agent = agent(
        &pool,
        "unpinned-shutdown",
        woken(true),
        false,
        false,
        Some(("127.0.0.1", server.port)),
    )
    .await;
    let power = Power::new();

    for run in ["run-1", "run-2"] {
        power
            .sessions
            .begin(PowerHostKey::Agent(agent.id), true, false)
            .await;
        teardown_agent_power(power.ctx(&pool), &agent, 1, run).await;
    }
    server.shutdown().await;

    assert_one_refusal(
        &events(&pool).await,
        Some("unpinned-shutdown"),
        "Could not shut down 127.0.0.1: ",
    );
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn stopping_an_agent_on_an_unpinned_host_is_recorded(pool: sqlx::PgPool) {
    let server = unpinned_ssh_server().await;
    let agent = agent(
        &pool,
        "unpinned-stop",
        woken(false),
        true,
        true,
        Some(("127.0.0.1", server.port)),
    )
    .await;
    let power = Power::new();
    power
        .sessions
        .begin(PowerHostKey::Agent(agent.id), false, true)
        .await;

    teardown_agent_power(power.ctx(&pool), &agent, 1, "run-1").await;
    server.shutdown().await;

    assert_one_refusal(
        &events(&pool).await,
        Some("unpinned-stop"),
        "Could not stop the agent on 127.0.0.1: ",
    );
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn shutting_down_an_unpinned_repository_host_is_recorded_for_its_repository(
    pool: sqlx::PgPool,
) {
    let server = unpinned_ssh_server().await;
    let repo = repo(&pool, "unpinned-repo", "127.0.0.1", server.port).await;
    let power = Power::new();
    power
        .sessions
        .begin(PowerHostKey::RepoHost(repo.repo_host_id), true, false)
        .await;

    teardown_repo_power(
        power.ctx(&pool),
        &repo,
        repo.repo_host_id,
        1,
        "run-1",
        "repo-host",
    )
    .await;
    server.shutdown().await;

    assert_one_refusal(
        &events(&pool).await,
        None,
        "Could not shut down 127.0.0.1: ",
    );
    let unrelated = [repo.id.wrapping_add(1)];
    let hidden = db::get_system_events(
        &pool,
        50,
        AcknowledgedFilter::All,
        SystemEventScope {
            hostnames: None,
            repo_ids: Some(&unrelated),
        },
    )
    .await
    .unwrap();
    assert!(hidden.is_empty(), "filed under its repository: {hidden:?}");
}

/// A host that does not answer is not a key an admin can pin: only the
/// caller's own log line reports it. Nor does an entry that cannot be stored
/// stop the run.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn only_a_refused_key_is_recorded(pool: sqlx::PgPool) {
    let owner = PowerHostOwner::Agent("down.lan".to_owned());
    let unreachable = SshError::Connection("down.lan:22: connection refused".to_owned());
    report_refusal(
        &pool,
        owner.clone(),
        PowerStep::ShutDown,
        "down.lan",
        &unreachable,
    )
    .await;
    assert!(events(&pool).await.is_empty());

    let server = unpinned_ssh_server().await;
    let refused = crate::ssh::host_keys::refusal("127.0.0.1", server.port).await;
    server.shutdown().await;
    assert!(matches!(refused, SshError::HostKey(_)));
    pool.close().await;
    report_refusal(&pool, owner, PowerStep::ShutDown, "down.lan", &refused).await;
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn startup_records_each_power_managed_host_with_no_pinned_key_once(pool: sqlx::PgPool) {
    agent(
        &pool,
        "b-starts-and-shuts-down",
        woken(true),
        true,
        false,
        Some(("b.lan", 22)),
    )
    .await;
    agent(
        &pool,
        "a-shuts-down",
        woken(true),
        false,
        false,
        Some(("A.lan", 2222)),
    )
    .await;
    // Pinned (in any case), so it is fine.
    agent(
        &pool,
        "pinned",
        woken(true),
        true,
        false,
        Some(("pinned.lan", 22)),
    )
    .await;
    db::ssh_host_keys::pin(
        &pool,
        "PINNED.lan",
        22,
        &crate::ssh::host_keys::tests::key_line(),
    )
    .await
    .unwrap();
    // Never logged in to over SSH.
    agent(&pool, "no-ssh-host", woken(true), false, false, None).await;
    agent(
        &pool,
        "not-power-managed",
        woken(false),
        false,
        false,
        Some(("idle.lan", 22)),
    )
    .await;
    let nas = repo(&pool, "nas-repo", "nas.lan", 22).await;

    let hosts = db::ssh_host_keys::list_unpinned_power_hosts(&pool)
        .await
        .unwrap();
    let listed = hosts.iter().map(ToString::to_string).collect::<Vec<_>>();
    assert_eq!(
        listed,
        [
            "agent a-shuts-down (A.lan:2222)",
            "agent b-starts-and-shuts-down (b.lan:22)",
            "repository host nas.lan:22",
        ]
    );
    assert_eq!(
        hosts.last().unwrap().owner,
        PowerHostOwner::Repository(nas.id)
    );

    warn_of_unpinned_hosts(&pool).await;
    warn_of_unpinned_hosts(&pool).await;

    let mut recorded = events(&pool).await;
    recorded.sort_by(|a, b| a.message.cmp(&b.message));
    assert!(
        recorded
            .iter()
            .all(|e| e.event_type == SystemEventType::SshHostKeyUnpinned)
    );
    let messages = recorded
        .iter()
        .map(|e| (e.hostname.as_deref(), e.message.as_str()))
        .collect::<Vec<_>>();
    let hint = "SSH host keys are pinned on System > SSH public key > Host keys";
    assert_eq!(
        messages,
        [
            (
                Some("a-shuts-down"),
                format!(
                    "The agent a-shuts-down (A.lan:2222) is set to have the server shut it down \
                     after a backup over SSH, but no SSH host key is pinned for that address, so \
                     the server will refuse to log in to it. {hint}"
                )
                .as_str()
            ),
            (
                Some("b-starts-and-shuts-down"),
                format!(
                    "The agent b-starts-and-shuts-down (b.lan:22) is set to have the server start \
                     its agent before a backup and shut it down after a backup over SSH, but no \
                     SSH host key is pinned for that address, so the server will refuse to log in \
                     to it. {hint}"
                )
                .as_str()
            ),
            (
                None,
                format!(
                    "The repository host nas.lan:22 is set to have the server shut it down after \
                     a backup over SSH, but no SSH host key is pinned for that address, so the \
                     server will refuse to log in to it. {hint}"
                )
                .as_str()
            ),
        ]
    );
}

/// With every power-managed host pinned there is nothing to warn of, and a
/// database that cannot be asked does not stop the server from starting.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn startup_records_nothing_when_every_host_is_pinned(pool: sqlx::PgPool) {
    agent(
        &pool,
        "pinned-only",
        woken(true),
        true,
        false,
        Some(("pinned-only.lan", 22)),
    )
    .await;
    db::ssh_host_keys::pin(
        &pool,
        "pinned-only.lan",
        22,
        &crate::ssh::host_keys::tests::key_line(),
    )
    .await
    .unwrap();

    warn_of_unpinned_hosts(&pool).await;
    assert!(events(&pool).await.is_empty());

    pool.close().await;
    warn_of_unpinned_hosts(&pool).await;
}
