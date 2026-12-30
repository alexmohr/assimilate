// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Checking a rollout before it starts: every host is checked up front, and
//! the first problem refuses the whole request, so a rollout never starts
//! with hosts it was always going to fail.

use std::collections::HashSet;

use shared::{
    host_policy::{SelfUpdateStatus, UpdatePolicy},
    responses::{StartUpgradeRolloutRequest, UpgradeMethod, UpgradeSshCredentials},
};

use super::super::{
    auth::AuthUser,
    deploy::{self, DeployRole},
    helpers::{self, MaxLen},
    read_scope,
};
use crate::{
    AppState, db,
    error::ApiError,
    upgrade_rollout::{MAX_CONCURRENCY, PlannedHost, SshTarget},
};

/// The most hosts one rollout may hold.
pub(super) const MAX_HOSTS: usize = 1000;
/// The longest SSH password accepted.
const MAX_PASSWORD_LEN: usize = 1024;

/// A rollout, checked and ready to start.
pub(super) struct Plan {
    pub(super) target_version: String,
    pub(super) hosts: Vec<PlannedHost>,
}

/// Checks `req` for `auth`, whose deploy role is `role`.
///
/// # Errors
///
/// Returns [`ApiError::BadRequest`] for a request that cannot run, and the
/// error a single deploy would give for an SSH host it would refuse.
pub(super) async fn plan(
    state: &AppState,
    auth: &AuthUser,
    role: DeployRole,
    req: StartUpgradeRolloutRequest,
) -> Result<Plan, ApiError> {
    check_shape(&req)?;
    let binary_dir = deploy::agent_binary_dir().await;
    let target_version = deploy::query_available_agent_version(&binary_dir)
        .await
        .ok_or_else(|| {
            ApiError::BadRequest(
                "this server carries no agent build to upgrade to; put one in its agent binary \
                 directory"
                    .to_owned(),
            )
        })?;
    let signed = SignedBuilds {
        linux: deploy::signed_agent_available(&binary_dir).await,
        windows: deploy::signed_windows_agent_available(&binary_dir).await,
    };
    let visible = read_scope::visible_agents(&state.pool, auth.principal()).await?;
    let mut hosts = Vec::with_capacity(req.hosts.len());
    for host in req.hosts {
        let agent = db::get_agent_by_id(&state.pool, host.agent_id).await?;
        if !visible.allows(agent.id) {
            return Err(ApiError::NotFound(format!(
                "agent id '{}' not found",
                host.agent_id
            )));
        }
        if host.method == UpgradeMethod::SelfUpdate {
            signed.check_for(&agent)?;
        }
        let already_current = deploy::agent_runs(&agent, &target_version);
        let ssh = match (host.method, already_current) {
            (UpgradeMethod::SelfUpdate | UpgradeMethod::Ssh, true) => None,
            (UpgradeMethod::SelfUpdate, false) => {
                check_self_update(&agent)?;
                None
            }
            (UpgradeMethod::Ssh, false) => {
                let ssh = ssh_target(&agent, host.ssh.as_ref())?;
                deploy::check_ssh_upgrade(role, &agent, &ssh).await?;
                Some(ssh)
            }
        };
        hosts.push(PlannedHost {
            agent_id: agent.id,
            hostname: agent.hostname,
            domain: agent.domain,
            from_version: agent.agent_version,
            method: host.method,
            ssh,
            already_current,
        });
    }
    Ok(Plan {
        target_version,
        hosts,
    })
}

/// Which signed builds the server carries for agents that update themselves.
#[derive(Debug, Clone, Copy)]
pub(super) struct SignedBuilds {
    pub(super) linux: bool,
    pub(super) windows: bool,
}

impl SignedBuilds {
    /// Refuses to have `agent` update itself to a build the server lacks.
    pub(super) fn check_for(self, agent: &db::AgentRow) -> Result<(), ApiError> {
        let windows = agent
            .host_policy
            .as_ref()
            .is_some_and(|report| report.is_windows());
        let message = match (windows, self) {
            (true, Self { windows: true, .. }) | (false, Self { linux: true, .. }) => {
                return Ok(());
            }
            (true, _) => {
                "this server carries no signed Windows agent, so Windows agents cannot update \
                 themselves; run the install command on the host again, or install a server image \
                 that CI published"
            }
            (false, _) => {
                "this server carries no signature for its agent build, so agents cannot update \
                 themselves; upgrade them over SSH, or install a build that CI signed"
            }
        };
        Err(ApiError::BadRequest(message.to_owned()))
    }
}

/// Refuses a request with no hosts, too many, one twice, or a concurrency
/// out of range.
pub(super) fn check_shape(req: &StartUpgradeRolloutRequest) -> Result<(), ApiError> {
    if req.hosts.is_empty() {
        return Err(ApiError::BadRequest(
            "choose at least one agent to upgrade".to_owned(),
        ));
    }
    if req.hosts.len() > MAX_HOSTS {
        return Err(ApiError::BadRequest(format!(
            "a rollout upgrades at most {MAX_HOSTS} agents"
        )));
    }
    if req.concurrency == 0 || req.concurrency > MAX_CONCURRENCY {
        return Err(ApiError::BadRequest(format!(
            "concurrency must be between 1 and {MAX_CONCURRENCY}"
        )));
    }
    let mut seen = HashSet::with_capacity(req.hosts.len());
    if let Some(twice) = req.hosts.iter().find(|host| !seen.insert(host.agent_id)) {
        return Err(ApiError::BadRequest(format!(
            "agent id '{}' is in the rollout twice",
            twice.agent_id
        )));
    }
    Ok(())
}

/// Refuses to ask an agent to update itself when its host said it cannot.
/// An agent that never reported a policy is asked anyway: one too old to
/// update itself says so, and fails on its own.
pub(super) fn check_self_update(agent: &db::AgentRow) -> Result<(), ApiError> {
    let Some(report) = agent.host_policy.as_ref() else {
        return Ok(());
    };
    if report.policy.updates == UpdatePolicy::Off {
        return Err(ApiError::BadRequest(format!(
            "{} cannot update itself: the host's policy turns updates from the server off",
            agent.hostname
        )));
    }
    let reason = match report.self_update {
        SelfUpdateStatus::Ready => return Ok(()),
        SelfUpdateStatus::DisabledByHost => "the host's policy turns updates from the server off",
        SelfUpdateStatus::NoUpdater => {
            "the host has no updater installed; upgrade it over SSH once to install it"
        }
        SelfUpdateStatus::NoReleaseKey => "the agent has no release key to check a build against",
        SelfUpdateStatus::Unsupported => "the agent's platform has no updater",
    };
    Err(ApiError::BadRequest(format!(
        "{} cannot update itself: {reason}",
        agent.hostname
    )))
}

/// Where to reach `agent` over SSH: the host given, else the host in its
/// power settings, else its hostname; the port given, else the power
/// settings' when going there, else 22; the user given, else the one it was
/// last deployed as.
///
/// # Errors
///
/// Returns [`ApiError::BadRequest`] when no user is known, or a value is too
/// long or not a host name.
pub(super) fn ssh_target(
    agent: &db::AgentRow,
    credentials: Option<&UpgradeSshCredentials>,
) -> Result<SshTarget, ApiError> {
    let power = agent
        .ssh_host
        .as_deref()
        .filter(|host| !host.is_empty())
        .map(|host| (host, u16::try_from(agent.ssh_port).unwrap_or(22)));
    let given_host = credentials
        .and_then(|credentials| credentials.host.as_deref())
        .map(str::trim)
        .filter(|host| !host.is_empty());
    if let Some(host) = given_host {
        helpers::validate_max_len(host, "ssh.host", MaxLen::Hostname)?;
        if host.starts_with('-') || host.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(ApiError::BadRequest(format!(
                "ssh.host for {} is not a host name or address",
                agent.hostname
            )));
        }
    }
    let host = given_host
        .or(power.map(|(host, _)| host))
        .unwrap_or(&agent.hostname)
        .to_owned();
    let recorded_port = power
        .filter(|(power_host, _)| power_host.eq_ignore_ascii_case(&host))
        .map_or(22, |(_, port)| port);
    let port = credentials
        .and_then(|credentials| credentials.port)
        .unwrap_or(recorded_port);
    let user = credentials
        .and_then(|credentials| credentials.user.clone())
        .filter(|user| !user.trim().is_empty())
        .or_else(|| agent.last_ssh_user.clone())
        .ok_or_else(|| {
            ApiError::BadRequest(format!(
                "give an SSH user for {}: it was never deployed over SSH",
                agent.hostname
            ))
        })?;
    helpers::validate_max_len(&user, "ssh.user", MaxLen::Name)?;
    let password = credentials
        .and_then(|credentials| credentials.password.clone())
        .filter(|password| !password.is_empty());
    if password
        .as_ref()
        .is_some_and(|password| password.len() > MAX_PASSWORD_LEN)
    {
        return Err(ApiError::BadRequest(format!(
            "ssh.password must be at most {MAX_PASSWORD_LEN} bytes"
        )));
    }
    Ok(SshTarget {
        host,
        user,
        port,
        password,
    })
}
