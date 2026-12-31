// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Upgrading many agents at once: the API of the upgrade rollout.
//!
//! The rollout runs on the server, in memory; a server restart forgets it.
//! Who may start one, and to which SSH destinations, is decided as for
//! **Deploy agent**.

use std::sync::Arc;

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use shared::{
    audit::{AuditEvent, UpgradeRolloutHost},
    responses::{
        RetryUpgradeHostRequest, StartUpgradeRolloutRequest, UpgradeMethod, UpgradeRolloutResponse,
        UpgradeRolloutState,
    },
};

use super::{
    audit_trail::{self, ClientIp},
    auth::AuthUser,
    deploy::{self, DeployRequester},
    read_scope,
};
use crate::{
    AppState, db,
    error::{ApiError, ApiJson},
    upgrade_rollout::{LiveDriver, RolloutError},
};

mod plan;
#[cfg(test)]
mod rollout_tests;
#[cfg(test)]
mod tests;

impl From<RolloutError> for ApiError {
    fn from(error: RolloutError) -> Self {
        match error {
            RolloutError::NotFound | RolloutError::NotInRollout => {
                Self::NotFound(error.to_string())
            }
            RolloutError::AlreadyRunning
            | RolloutError::NotFailed
            | RolloutError::Stopping
            | RolloutError::StillRunning => Self::Conflict(error.to_string()),
        }
    }
}

/// Requires what any rollout request requires: a server deployment and the
/// **Upgrade Agent** permission.
async fn authorize(state: &AppState, auth: &AuthUser) -> Result<deploy::DeployRole, ApiError> {
    deploy::ensure_agent_deploy_allowed(state.deployment_mode)?;
    deploy::require_upgrade_agent(&state.pool, auth.principal()).await
}

/// `rollout` with only the hosts `auth` may see.
async fn visible_to(
    state: &AppState,
    auth: &AuthUser,
    rollout: UpgradeRolloutResponse,
) -> Result<UpgradeRolloutResponse, ApiError> {
    let visible = read_scope::visible_agents(&state.pool, auth.principal()).await?;
    Ok(UpgradeRolloutResponse {
        hosts: rollout
            .hosts
            .into_iter()
            .filter(|host| visible.allows(host.agent_id))
            .collect(),
        ..rollout
    })
}

/// Requires that `auth` may see every host of the rollout, if there is one:
/// stopping or dismissing it reaches all of them, so whoever sees only some
/// must leave it to its starter or an admin.
async fn require_whole_rollout(state: &AppState, auth: &AuthUser) -> Result<(), ApiError> {
    let Some(rollout) = state.upgrade_rollouts.status() else {
        return Ok(());
    };
    let visible = read_scope::visible_agents(&state.pool, auth.principal()).await?;
    if rollout
        .hosts
        .iter()
        .all(|host| visible.allows(host.agent_id))
    {
        return Ok(());
    }
    Err(ApiError::Forbidden(
        "this rollout also upgrades hosts you cannot see; ask an admin to stop or dismiss it"
            .to_owned(),
    ))
}

#[utoipa::path(
    post,
    path = "/api/agent-upgrades",
    tag = "Deployment",
    operation_id = "startAgentUpgradeRollout",
    request_body = StartUpgradeRolloutRequest,
    responses(
        (status = 202, description = "The rollout started and keeps running on the server",
            body = UpgradeRolloutResponse),
        (status = 400, description = "No hosts, a host twice, a concurrency out of 1..=16, no \
            agent build on the server, no signature for agents that update themselves, or a host \
            that cannot be upgraded the way asked"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden -- upgrade agent permission required, an SSH \
            destination the caller may not use, or the server runs in desktop mode"),
        (status = 404, description = "No such agent, or one the caller may not see"),
        (status = 409, description = "A rollout is already running, a host's policy turns deploy \
            over SSH off, or a host's SSH key is not pinned"),
    )
)]
/// Start upgrading agents to the version the server carries (requires
/// `can_upgrade_agent` permission).
///
/// Each host either updates itself with the build the server relays, which CI
/// signed and the host checks, or is deployed over SSH as **Deploy agent**
/// does. At most `concurrency` hosts are upgraded at once; a host whose agent
/// is offline or running a backup waits without holding a slot, and a host
/// that fails never stops the others. Every host is checked before the
/// rollout starts, and the first problem refuses the whole request. The
/// rollout lives in the server's memory: a restart forgets it.
///
/// # Errors
///
/// Returns [`ApiError::Conflict`] if a rollout is already running.
pub async fn start_rollout(
    State(state): State<AppState>,
    auth: AuthUser,
    ip: ClientIp,
    ApiJson(req): ApiJson<StartUpgradeRolloutRequest>,
) -> Result<(StatusCode, Json<UpgradeRolloutResponse>), ApiError> {
    let role = authorize(&state, &auth).await?;
    if state
        .upgrade_rollouts
        .status()
        .is_some_and(|rollout| rollout.state != UpgradeRolloutState::Finished)
    {
        return Err(RolloutError::AlreadyRunning.into());
    }
    let concurrency = req.concurrency;
    let plan = plan::plan(&state, &auth, role, req).await?;
    let requester = DeployRequester::new(&auth, ip);
    let audited_hosts = plan
        .hosts
        .iter()
        .map(|host| UpgradeRolloutHost {
            agent_id: host.agent_id,
            hostname: host.hostname.clone(),
            method: host.method,
        })
        .collect();
    let driver = Arc::new(LiveDriver::new(state.clone(), requester.clone()));
    let started = state.upgrade_rollouts.start(
        plan.target_version.clone(),
        concurrency,
        plan.hosts,
        driver,
    )?;
    audit_trail::record(
        &state.pool,
        requester.actor(),
        None,
        AuditEvent::StartAgentUpgradeRollout {
            target_version: plan.target_version,
            concurrency,
            hosts: audited_hosts,
        },
    )
    .await;
    Ok((
        StatusCode::ACCEPTED,
        Json(visible_to(&state, &auth, started).await?),
    ))
}

#[utoipa::path(
    get,
    path = "/api/agent-upgrades",
    tag = "Deployment",
    operation_id = "getAgentUpgradeRollout",
    responses(
        (status = 200, description = "The rollout running, or the last one",
            body = UpgradeRolloutResponse),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden -- upgrade agent permission required, or the \
            server runs in desktop mode"),
        (status = 404, description = "No rollout is running or recent"),
    )
)]
/// Read how the upgrade rollout is going (requires `can_upgrade_agent`
/// permission). Only the hosts the caller may see are listed.
///
/// # Errors
///
/// Returns [`ApiError::NotFound`] if there is no rollout.
pub async fn get_rollout(
    State(state): State<AppState>,
    auth: AuthUser,
) -> Result<Json<UpgradeRolloutResponse>, ApiError> {
    authorize(&state, &auth).await?;
    let rollout = state
        .upgrade_rollouts
        .status()
        .ok_or(RolloutError::NotFound)?;
    Ok(Json(visible_to(&state, &auth, rollout).await?))
}

#[utoipa::path(
    post,
    path = "/api/agent-upgrades/stop",
    tag = "Deployment",
    operation_id = "stopAgentUpgradeRollout",
    responses(
        (status = 200, description = "The rollout is stopping: hosts being upgraded finish, no \
            others start", body = UpgradeRolloutResponse),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden -- upgrade agent permission required, a host in \
            the rollout the caller may not see, or the server runs in desktop mode"),
        (status = 404, description = "No rollout is running or recent"),
    )
)]
/// Stop the upgrade rollout (requires `can_upgrade_agent` permission, and
/// that the caller may see every host in it): the hosts being upgraded
/// finish, and the ones still waiting are not started.
///
/// # Errors
///
/// Returns [`ApiError::NotFound`] if there is no rollout, or
/// [`ApiError::Forbidden`] if it has a host the caller may not see.
pub async fn stop_rollout(
    State(state): State<AppState>,
    auth: AuthUser,
) -> Result<Json<UpgradeRolloutResponse>, ApiError> {
    authorize(&state, &auth).await?;
    require_whole_rollout(&state, &auth).await?;
    let rollout = state.upgrade_rollouts.stop()?;
    Ok(Json(visible_to(&state, &auth, rollout).await?))
}

#[utoipa::path(
    post,
    path = "/api/agent-upgrades/hosts/{agent_id}/retry",
    tag = "Deployment",
    operation_id = "retryAgentUpgradeHost",
    params(("agent_id" = i64, Path, description = "The agent to retry")),
    request_body = RetryUpgradeHostRequest,
    responses(
        (status = 200, description = "The host is queued again", body = UpgradeRolloutResponse),
        (status = 400, description = "SSH details that cannot be used"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden -- upgrade agent permission required, an SSH \
            destination the caller may not use, or the server runs in desktop mode"),
        (status = 404, description = "No rollout, or the agent is not in it or not visible"),
        (status = 409, description = "The host has not failed, or the rollout is stopping"),
    )
)]
/// Retry a host whose upgrade failed (requires `can_upgrade_agent`
/// permission), with new SSH details if given. A finished rollout runs again
/// for it.
///
/// # Errors
///
/// Returns [`ApiError::Conflict`] if the host has not failed.
pub async fn retry_host(
    State(state): State<AppState>,
    auth: AuthUser,
    ip: ClientIp,
    Path(agent_id): Path<i64>,
    ApiJson(req): ApiJson<RetryUpgradeHostRequest>,
) -> Result<Json<UpgradeRolloutResponse>, ApiError> {
    let role = authorize(&state, &auth).await?;
    let agent = db::get_agent_by_id(&state.pool, agent_id).await?;
    read_scope::require_visible_agent(&state.pool, &auth, &agent).await?;
    let (method, previous) = state.upgrade_rollouts.retryable(agent_id)?;
    let ssh = match method {
        UpgradeMethod::SelfUpdate => {
            plan::check_self_update(&agent)?;
            None
        }
        UpgradeMethod::Ssh => {
            let ssh = match (req.ssh.as_ref(), previous) {
                (Some(credentials), _) => plan::ssh_target(&agent, Some(credentials))?,
                (None, Some(previous)) => previous,
                (None, None) => plan::ssh_target(&agent, None)?,
            };
            deploy::check_ssh_upgrade(role, &agent, &ssh).await?;
            Some(ssh)
        }
    };
    let driver = Arc::new(LiveDriver::new(
        state.clone(),
        DeployRequester::new(&auth, ip),
    ));
    let rollout = state.upgrade_rollouts.retry(agent_id, ssh, driver)?;
    Ok(Json(visible_to(&state, &auth, rollout).await?))
}

#[utoipa::path(
    delete,
    path = "/api/agent-upgrades",
    tag = "Deployment",
    operation_id = "dismissAgentUpgradeRollout",
    responses(
        (status = 204, description = "The finished rollout was dismissed, or there was none"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden -- upgrade agent permission required, a host in \
            the rollout the caller may not see, or the server runs in desktop mode"),
        (status = 409, description = "The rollout is still running; stop it first"),
    )
)]
/// Dismiss a finished upgrade rollout (requires `can_upgrade_agent`
/// permission, and that the caller may see every host in it).
///
/// # Errors
///
/// Returns [`ApiError::Conflict`] if it is still running, or
/// [`ApiError::Forbidden`] if it has a host the caller may not see.
pub async fn dismiss_rollout(
    State(state): State<AppState>,
    auth: AuthUser,
) -> Result<StatusCode, ApiError> {
    authorize(&state, &auth).await?;
    require_whole_rollout(&state, &auth).await?;
    state.upgrade_rollouts.dismiss()?;
    Ok(StatusCode::NO_CONTENT)
}
