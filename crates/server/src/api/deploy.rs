// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use std::{collections::HashMap, path::PathBuf};

use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use serde::Deserialize;
use shared::{
    responses::{
        DeployJobState, DeployStatusResponse, DeployStep, DeployStepResponse, DeployStepStatus,
        UpgradeHostState,
    },
    types::DeploymentMode,
};
use strum::IntoEnumIterator;
use tracing::info;

mod audit;
mod destination;
pub(crate) mod run;
#[cfg(test)]
mod upgrade_tests;

pub use audit::DeployRequester;
use audit::{DeployAudit, StartedDeploy};
use destination::RecordedDestination;
use run::{DEPLOY_DEADLINE, DeployRun, RECONNECT_POLL, RECONNECT_TIMEOUT, run_deploy};

use super::{
    audit_trail::ClientIp,
    auth::AuthUser,
    helpers::{self, DomainQuery, MaxLen},
    install, read_scope,
};
use crate::{
    AppState, db,
    deploy_jobs::JobId,
    error::{ApiError, ApiJson},
    ssh,
    upgrade_rollout::{Progress, SshTarget},
};

/// Request payload for deploying the agent binary via SSH.
#[derive(Deserialize, utoipa::ToSchema)]
pub struct DeployAgentRequest {
    /// SSH hostname or IP address.
    pub ssh_host: String,
    /// SSH user (defaults to "borg").
    #[serde(default = "super::helpers::default_ssh_user")]
    pub ssh_user: String,
    /// SSH port (defaults to 22).
    pub ssh_port: Option<u16>,
    /// Server URL the agent should connect to (e.g. `<ws://host:8080>`). Only
    /// an admin may change it: anyone else's deploy keeps the URL the host's
    /// agent unit sets, and fails if a URL given here is another one. Omit it
    /// to keep the host's. A host reached through an enabled SSH tunnel always
    /// gets the tunnel's URL.
    #[serde(default)]
    pub server_url: Option<String>,
    /// Optional SSH password (key-based auth preferred).
    pub ssh_password: Option<String>,
    /// Redeploy even if the agent already reports the latest version --
    /// e.g. after the host was reimaged or the installation was otherwise lost.
    #[serde(default)]
    pub force: bool,
}

shared::redacted_debug!(struct DeployAgentRequest {
    ssh_host,
    ssh_user,
    ssh_port,
    server_url,
    ssh_password: _,
    force,
});

fn tunnel_server_url(tunnel: &db::SshTunnel) -> Option<String> {
    tunnel
        .enabled
        .then(|| format!("ws://127.0.0.1:{}", tunnel.tunnel_port))
}

/// Resolve the directory containing agent binaries.
pub async fn agent_binary_dir() -> PathBuf {
    if let Ok(path) = std::env::var("AGENT_BINARY_DIR") {
        return PathBuf::from(path);
    }

    let docker_path = PathBuf::from("/app");
    if !ssh::list_agent_binaries(&docker_path).await.is_empty() {
        return docker_path;
    }

    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        return dir.to_path_buf();
    }

    docker_path
}

/// The agent binary the server offers: the one for its own architecture,
/// else whichever it carries.
async fn preferred_agent_binary(binary_dir: &std::path::Path) -> Option<PathBuf> {
    let server_arch = std::env::consts::ARCH;
    let candidates = [
        binary_dir.join(format!("agent-{server_arch}")),
        binary_dir.join("agent-x86_64"),
        binary_dir.join("agent-aarch64"),
    ];
    for candidate in candidates {
        if tokio::fs::try_exists(&candidate).await.unwrap_or(false) {
            return Some(candidate);
        }
    }
    None
}

/// Whether the server carries a minisign signature beside the agent binary it
/// offers, which agents need to update themselves.
pub async fn signed_agent_available(binary_dir: &std::path::Path) -> bool {
    let Some(binary) = preferred_agent_binary(binary_dir).await else {
        return false;
    };
    let mut signature = binary.into_os_string();
    signature.push(".minisig");
    tokio::fs::try_exists(PathBuf::from(signature))
        .await
        .unwrap_or(false)
}

/// Whether the server carries the Windows package with its signature, which
/// Windows agents need to update themselves.
pub async fn signed_windows_agent_available(binary_dir: &std::path::Path) -> bool {
    for name in [install::WINDOWS_PACKAGE, install::WINDOWS_PACKAGE_SIGNATURE] {
        if !tokio::fs::try_exists(binary_dir.join(name))
            .await
            .unwrap_or(false)
        {
            return false;
        }
    }
    true
}

/// Query the available agent version from the binary directory.
pub async fn query_available_agent_version(binary_dir: &std::path::Path) -> Option<String> {
    let binary_path = preferred_agent_binary(binary_dir).await?;
    let output = tokio::process::Command::new(&binary_path)
        .arg("--version")
        // Printing a version takes none of the server's secrets.
        .env_clear()
        .envs(crate::borg::isolated_env(&HashMap::new()))
        .output()
        .await
        .inspect_err(|e| {
            tracing::debug!(path = ?binary_path, error = %e, "failed to query agent version");
        })
        .ok()?;

    if !output.status.success() {
        return None;
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    stdout
        .trim()
        .strip_prefix("agent ")
        .map(str::to_owned)
        .or_else(|| Some(stdout.trim().to_owned()))
}

#[utoipa::path(
    post,
    path = "/api/agents/{hostname}/deploy",
    tag = "Deployment",
    operation_id = "deployAgent",
    params(
        ("hostname" = String, Path, description = "Agent hostname"),
        ("domain" = Option<String>, Query, description = "Required if the hostname is ambiguous"),
    ),
    request_body = DeployAgentRequest,
    responses(
        (status = 202, description = "The deploy was started and keeps running on the server; \
            poll its status", body = DeployStatusResponse),
        (status = 200, description = "Nothing to do: the agent already runs the latest version",
            body = DeployStatusResponse),
        (status = 400, description = "Validation error"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden -- upgrade agent permission required, or the \
            server runs in desktop mode"),
        (status = 404, description = "No such agent, or one the caller may not see"),
        (status = 409, description = "Hostname is ambiguous; specify a domain, or a deploy of \
            this agent is already running, or the host's SSH key is not pinned (the body's \
            `host_key` is the key it presents), or the host's policy turns deploys over SSH off, \
            or its agent does not run on Linux with systemd"),
        (status = 500, description = "Agent binary not found or internal error"),
    )
)]
/// Start deploying the agent binary to a host via SSH (requires `can_upgrade_agent`
/// permission).
///
/// The deploy runs on the server, not for the length of this request: read its progress
/// from `GET /api/agents/{hostname}/deploy`. An agent the caller may not see, such as a
/// hidden one for anyone but an admin, is answered like one that does not exist. Anyone
/// but an admin may only deploy to the SSH destination recorded for the agent, and keeps
/// the server URL the host's agent unit sets. The start and the outcome of every deploy
/// are written to the audit log.
///
/// # Errors
///
/// Returns [`ApiError::Conflict`] if a deploy of this agent is already running.
pub async fn deploy_agent(
    State(state): State<AppState>,
    auth: AuthUser,
    ip: ClientIp,
    Path(hostname): Path<String>,
    Query(query): Query<DomainQuery>,
    ApiJson(req): ApiJson<DeployAgentRequest>,
) -> Result<(StatusCode, Json<DeployStatusResponse>), ApiError> {
    ensure_agent_deploy_allowed(state.deployment_mode)?;
    let role = require_upgrade_agent(&state.pool, auth.principal()).await?;
    helpers::validate_non_empty(&req.ssh_host, "ssh_host")?;
    helpers::validate_non_empty(&req.ssh_user, "ssh_user")?;
    validate_deploy_lengths(&req)?;
    if let Some(server_url) = &req.server_url {
        validate_server_url(server_url)?;
    }
    let agent =
        read_scope::get_visible_agent(&state.pool, &auth, &hostname, query.domain.as_deref())
            .await?;
    ensure_ssh_deploy_allowed(&agent)?;
    if role == DeployRole::Upgrader {
        RecordedDestination::from(&agent).require(
            &req.ssh_host,
            req.ssh_port.unwrap_or(22),
            &req.ssh_user,
        )?;
    }

    ssh::host_keys::check_pinned(&req.ssh_host, req.ssh_port.unwrap_or(22)).await?;

    let binary_dir = agent_binary_dir().await;
    let (status, started) = start_deploy(
        &state,
        &DeployRequester::new(&auth, ip),
        &hostname,
        query.domain.as_deref(),
        DeployRequest { req, role },
        binary_dir,
    )
    .await?;
    Ok((status, Json(without_token(started))))
}

/// A deploy request and who made it, which decides what it may change.
struct DeployRequest {
    req: DeployAgentRequest,
    role: DeployRole,
}

/// The server URL a deploy writes into the agent's unit: the tunnel's when the
/// agent is reached through an enabled one, the requested one when an admin
/// asked for it, and otherwise the one the host's unit already sets.
fn deploy_server_url(
    tunnel_url: Option<String>,
    requested: Option<String>,
    role: DeployRole,
) -> ssh::ServerUrl {
    match (tunnel_url, requested, role) {
        (Some(tunnel_url), _, _) => ssh::ServerUrl::Set(tunnel_url),
        (None, Some(url), DeployRole::Admin) => ssh::ServerUrl::Set(url),
        (None, requested, _) => ssh::ServerUrl::Keep { requested },
    }
}

/// Starts the deploy `request` asks for, on behalf of `requester`, and returns
/// how it stands: finished at once when the agent is already current, otherwise
/// running on the server.
async fn start_deploy(
    state: &AppState,
    requester: &DeployRequester,
    hostname: &str,
    domain: Option<&str>,
    request: DeployRequest,
    binary_dir: PathBuf,
) -> Result<(StatusCode, DeployStatusResponse), ApiError> {
    let DeployRequest { req, role } = request;
    let agent = db::get_agent_by_hostname(&state.pool, hostname, domain).await?;
    let spec = DeploySpec {
        ssh_port: req.ssh_port.unwrap_or(22),
        ssh_host: req.ssh_host,
        ssh_user: req.ssh_user,
        ssh_password: req.ssh_password,
        server_url: req.server_url,
        role,
        force: req.force,
    };
    match prepare_deploy(state, requester, &agent, spec, binary_dir).await? {
        PreparedDeploy::Skipped(status) => Ok((StatusCode::OK, status)),
        PreparedDeploy::Ready(ready) => {
            let ReadyDeploy { run, audit } = *ready;
            state.task_registry.register(tokio::spawn(async move {
                execute_deploy(run, audit).await;
            }));
            let status = state
                .deploy_jobs
                .status(agent.id, requester.user_id)
                .ok_or_else(|| ApiError::Internal("the deploy was not recorded".to_owned()))?;
            Ok((StatusCode::ACCEPTED, status))
        }
    }
}

/// What a deploy is asked to do, by the deploy dialog or an upgrade rollout.
struct DeploySpec {
    ssh_host: String,
    ssh_user: String,
    ssh_port: u16,
    ssh_password: Option<String>,
    /// The server URL the deploy was asked for; whether it is given to the
    /// agent depends on `role` (see [`deploy_server_url`]).
    server_url: Option<String>,
    /// What the requester may do, which decides whether the server URL
    /// changes.
    role: DeployRole,
    force: bool,
}

/// A deploy ready to run, or the answer when there is nothing to do.
enum PreparedDeploy {
    /// The agent is already current; nothing was done.
    Skipped(DeployStatusResponse),
    /// The deploy is registered and its start recorded; it runs with
    /// [`execute_deploy`].
    Ready(Box<ReadyDeploy>),
}

/// A deploy registered and ready to run.
struct ReadyDeploy {
    run: DeployRun,
    audit: DeployAudit,
}

/// Gets the deploy `spec` asks for of `agent` ready, on behalf of
/// `requester`: registers it, stages the agent's new token and records its
/// start. An agent that is already current is skipped, and that recorded.
async fn prepare_deploy(
    state: &AppState,
    requester: &DeployRequester,
    agent: &db::AgentRow,
    spec: DeploySpec,
    binary_dir: PathBuf,
) -> Result<PreparedDeploy, ApiError> {
    ensure_ssh_deploy_allowed(agent)?;
    let audit = DeployAudit::new(&state.pool, requester, agent);
    let tunnel_server_url = db::get_tunnel_by_agent_id(&state.pool, agent.id)
        .await
        .ok()
        .and_then(|tunnel| tunnel_server_url(&tunnel));
    let uses_tunnel = tunnel_server_url.is_some();
    let server_url = deploy_server_url(tunnel_server_url, spec.server_url, spec.role);

    let available_version = query_available_agent_version(&binary_dir).await;
    let server_commit_count = server_commit_count();

    let already_current = agent_is_current(
        server_commit_count,
        agent.agent_commit_count,
        available_version.as_deref(),
        agent.agent_version.as_deref(),
    );

    let started = StartedDeploy {
        ssh_host: &spec.ssh_host,
        ssh_user: &spec.ssh_user,
        ssh_port: spec.ssh_port,
        server_url: audited_server_url(&server_url),
        force: spec.force,
    };

    if should_skip_deploy(uses_tunnel, already_current, spec.force) {
        let version = available_version
            .clone()
            .or_else(|| agent.agent_version.clone());
        info!(
            hostname = %agent.hostname,
            "agent already at latest version, skipping deploy"
        );
        audit.started(started).await;
        audit.skipped().await;
        return Ok(PreparedDeploy::Skipped(skipped_status(version)));
    }

    let server_key = state
        .channel_keys
        .current()
        .public_key()
        .map_err(|e| ApiError::Internal(e.to_string()))?
        .to_string();

    let (job, token) = begin_job(state, agent.id, requester.user_id).await?;
    audit.started(started).await;

    let run = DeployRun {
        pool: state.pool.clone(),
        registry: state.registry.clone(),
        jobs: state.deploy_jobs.clone(),
        job,
        agent_id: agent.id,
        hostname: agent.hostname.clone(),
        ssh_host: spec.ssh_host,
        ssh_user: spec.ssh_user,
        ssh_port: spec.ssh_port,
        ssh_password: spec.ssh_password,
        binary_dir,
        server_url,
        token,
        server_key,
        available_version,
        server_commit_count,
        reconnect_timeout: RECONNECT_TIMEOUT,
        reconnect_poll: RECONNECT_POLL,
        deadline: DEPLOY_DEADLINE,
    };
    Ok(PreparedDeploy::Ready(Box::new(ReadyDeploy { run, audit })))
}

/// Runs a prepared deploy to its end and records how it ended. Returns why it
/// failed, `None` when it succeeded.
async fn execute_deploy(run: DeployRun, audit: DeployAudit) -> Option<String> {
    let error = run_deploy(run).await;
    audit.ended(error.clone()).await;
    error
}

/// The commit count the server was built from, when the build knows it.
fn server_commit_count() -> Option<i32> {
    option_env!("GIT_COMMIT_COUNT")
        .and_then(|s| s.parse::<i32>().ok())
        .filter(|&n| n > 0)
}

/// Whether `agent` already runs `target_version`, as a deploy judges it.
#[must_use]
pub(crate) fn agent_runs(agent: &db::AgentRow, target_version: &str) -> bool {
    agent_is_current(
        server_commit_count(),
        agent.agent_commit_count,
        Some(target_version),
        agent.agent_version.as_deref(),
    )
}

/// Refuses to deploy over SSH to a host whose policy turns that off, or
/// where it cannot install the agent.
///
/// # Errors
///
/// Returns [`ApiError::Conflict`] saying so.
pub(crate) fn ensure_ssh_deploy_allowed(agent: &db::AgentRow) -> Result<(), ApiError> {
    let Some(report) = agent.host_policy.as_ref() else {
        return Ok(());
    };
    if !report.policy.ssh_deploy {
        return Err(ApiError::Conflict(format!(
            "the policy on {} turns deploy over SSH off (ssh_deploy = false in {}); upgrade the \
             agent on the host, or let it update itself",
            agent.hostname,
            shared::host_policy::POLICY_FILE
        )));
    }
    if !report.can_install_over_ssh() {
        return Err(ApiError::Conflict(format!(
            "a deploy over SSH needs Linux with systemd, which the agent on {} does not run on; \
             install or upgrade it on the host",
            agent.hostname
        )));
    }
    Ok(())
}

/// Checks an SSH upgrade of `agent` at `ssh` as a deploy from the dialog is
/// checked: the host must allow and support it, a holder of **Upgrade Agent**
/// who is not an admin may only use the destination recorded for the agent,
/// and the host's SSH key must be pinned.
///
/// # Errors
///
/// Returns the first check that fails, as the deploy dialog would.
pub(crate) async fn check_ssh_upgrade(
    role: DeployRole,
    agent: &db::AgentRow,
    ssh: &SshTarget,
) -> Result<(), ApiError> {
    ensure_ssh_deploy_allowed(agent)?;
    if role == DeployRole::Upgrader {
        RecordedDestination::from(agent).require(&ssh.host, ssh.port, &ssh.user)?;
    }
    ssh::host_keys::check_pinned(&ssh.host, ssh.port).await?;
    Ok(())
}

/// Upgrades `agent_id` over SSH at `ssh` for an upgrade rollout, by the same
/// deploy the dialog runs, keeping the server URL the host's unit has, and
/// reports its steps on `progress`. Returns why it failed.
pub(crate) async fn upgrade_over_ssh(
    state: &AppState,
    requester: &DeployRequester,
    agent_id: i64,
    ssh: &SshTarget,
    progress: &Progress,
) -> Result<(), String> {
    let agent = db::get_agent_by_id(&state.pool, agent_id)
        .await
        .map_err(|e| e.to_string())?;
    let spec = DeploySpec {
        ssh_host: ssh.host.clone(),
        ssh_user: ssh.user.clone(),
        ssh_port: ssh.port,
        ssh_password: ssh.password.clone(),
        server_url: None,
        // An upgrade never moves the agent to another server.
        role: DeployRole::Upgrader,
        force: false,
    };
    let prepared = prepare_deploy(state, requester, &agent, spec, agent_binary_dir().await)
        .await
        .map_err(|e| e.to_string())?;
    let PreparedDeploy::Ready(ready) = prepared else {
        return Ok(());
    };
    let ReadyDeploy { run, audit } = *ready;
    let deploy = execute_deploy(run, audit);
    tokio::pin!(deploy);
    loop {
        tokio::select! {
            error = &mut deploy => return error.map_or(Ok(()), Err),
            () = tokio::time::sleep(RECONNECT_POLL) => {
                let running = state
                    .deploy_jobs
                    .status(agent_id, requester.user_id)
                    .and_then(|status| {
                        status
                            .steps
                            .iter()
                            .find(|step| step.status == DeployStepStatus::Running)
                            .map(|step| step.step)
                    });
                if let Some(step) = running {
                    progress.set(rollout_state_of(step));
                }
            }
        }
    }
}

/// Where a host of a rollout stands while its deploy is at `step`.
fn rollout_state_of(step: DeployStep) -> UpgradeHostState {
    match step {
        DeployStep::Connect | DeployStep::Upload => UpgradeHostState::Fetching,
        DeployStep::Install | DeployStep::Restart => UpgradeHostState::Installing,
        DeployStep::Reconnect => UpgradeHostState::Reconnecting,
    }
}

/// Registers the agent's deploy and stages its new token beside the current
/// one. The deploy is forgotten again if the token cannot be staged, so the
/// agent is not left looking busy.
async fn begin_job(
    state: &AppState,
    agent_id: i64,
    user_id: i64,
) -> Result<(JobId, String), ApiError> {
    let job = state
        .deploy_jobs
        .start(agent_id, user_id)
        .map_err(|e| ApiError::Conflict(e.to_string()))?;
    let token = stage_agent_token(&state.pool, agent_id)
        .await
        .inspect_err(|_| state.deploy_jobs.remove(agent_id))?;
    Ok((job, token))
}

#[utoipa::path(
    get,
    path = "/api/agents/{hostname}/deploy",
    tag = "Deployment",
    operation_id = "getAgentDeployStatus",
    params(
        ("hostname" = String, Path, description = "Agent hostname"),
        ("domain" = Option<String>, Query, description = "Required if the hostname is ambiguous"),
    ),
    responses(
        (status = 200, description = "The agent's current deploy, or the last one", body =
            DeployStatusResponse),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden -- upgrade agent permission required, or the \
            server runs in desktop mode"),
        (status = 404, description = "No such agent, one the caller may not see, or no deploy \
            of it is running or recent"),
    )
)]
/// Read how the agent's deploy is going (requires `can_upgrade_agent` permission).
///
/// The new agent token is never included: the agent reads it from the token file the
/// deploy installed, so nobody needs it.
///
/// # Errors
///
/// Returns [`ApiError::NotFound`] if the agent has no running or recent deploy.
pub async fn deploy_status(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(hostname): Path<String>,
    Query(query): Query<DomainQuery>,
) -> Result<Json<DeployStatusResponse>, ApiError> {
    ensure_agent_deploy_allowed(state.deployment_mode)?;
    require_upgrade_agent(&state.pool, auth.principal()).await?;
    let agent =
        read_scope::get_visible_agent(&state.pool, &auth, &hostname, query.domain.as_deref())
            .await?;
    state
        .deploy_jobs
        .status(agent.id, auth.user_id)
        .map(|status| Json(without_token(status)))
        .ok_or_else(|| {
            ApiError::NotFound("no deploy of this agent is running or recent".to_owned())
        })
}

#[utoipa::path(
    delete,
    path = "/api/agents/{hostname}/deploy",
    tag = "Deployment",
    operation_id = "dismissAgentDeploy",
    params(
        ("hostname" = String, Path, description = "Agent hostname"),
        ("domain" = Option<String>, Query, description = "Required if the hostname is ambiguous"),
    ),
    responses(
        (status = 204, description = "The result was dismissed, or there was none or the deploy \
            is still running"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden -- upgrade agent permission required, or the \
            server runs in desktop mode"),
        (status = 404, description = "No such agent, or one the caller may not see"),
    )
)]
/// Dismiss the result of the agent's last deploy, dropping the token it holds (requires
/// `can_upgrade_agent` permission). Only the user who started the deploy can, and only once
/// it has finished: dismissing a running deploy does nothing.
///
/// # Errors
///
/// Returns an error if the agent cannot be resolved.
pub async fn dismiss_deploy(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(hostname): Path<String>,
    Query(query): Query<DomainQuery>,
) -> Result<StatusCode, ApiError> {
    ensure_agent_deploy_allowed(state.deployment_mode)?;
    require_upgrade_agent(&state.pool, auth.principal()).await?;
    let agent =
        read_scope::get_visible_agent(&state.pool, &auth, &hostname, query.domain.as_deref())
            .await?;
    state.deploy_jobs.dismiss(agent.id, auth.user_id);
    Ok(StatusCode::NO_CONTENT)
}

fn skipped_status(version: Option<String>) -> DeployStatusResponse {
    DeployStatusResponse {
        state: DeployJobState::Succeeded,
        steps: DeployStep::iter()
            .map(|step| DeployStepResponse {
                step,
                status: DeployStepStatus::Pending,
                duration_ms: None,
            })
            .collect(),
        skipped: true,
        token: None,
        available_version: version,
        error: None,
    }
}

/// Generates a new agent token and stages its hash as the agent's pending
/// token. The agent's current token keeps working beside it, so a deploy that
/// fails or is abandoned never locks out the agent that is running; the first
/// connection with the new token retires the old one. Returns the token, which
/// only the host being deployed to receives; the API never returns it to any
/// user, an admin included.
async fn stage_agent_token(pool: &sqlx::PgPool, agent_id: i64) -> Result<String, ApiError> {
    let token = helpers::generate_random_hex(32);
    let hash = bcrypt::hash(&token, bcrypt::DEFAULT_COST)?;
    db::set_pending_agent_token(pool, agent_id, &hash).await?;
    Ok(token)
}

/// Whether a deploy request can be skipped as a no-op: the agent is already
/// current, it isn't reached through a tunnel (which always redeploys, since
/// the tunnel itself may need re-establishing), and the caller didn't force it.
fn should_skip_deploy(uses_tunnel: bool, already_current: bool, force: bool) -> bool {
    !uses_tunnel && already_current && !force
}

fn agent_is_current(
    server_commit_count: Option<i32>,
    agent_commit_count: Option<i32>,
    available_version: Option<&str>,
    agent_version: Option<&str>,
) -> bool {
    if let (Some(server_count), Some(agent_count)) = (server_commit_count, agent_commit_count) {
        agent_count >= server_count
    } else {
        available_version
            .zip(agent_version)
            .is_some_and(|(av, dv)| av == dv)
    }
}

/// Refuses to deploy an agent over SSH in desktop mode. The desktop app ships
/// its own agent and updates it with the app; installing one as a systemd
/// service on top of it would leave two agents for the same computer.
pub(crate) fn ensure_agent_deploy_allowed(mode: DeploymentMode) -> Result<(), ApiError> {
    match mode {
        DeploymentMode::Server => Ok(()),
        DeploymentMode::Desktop => Err(ApiError::Forbidden(
            "The desktop app's agent can't be deployed over SSH; it's updated with the app"
                .to_string(),
        )),
    }
}

/// Who may deploy agents, and so where to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DeployRole {
    /// An admin, who may deploy to any SSH destination, a first install's
    /// included.
    Admin,
    /// A holder of **Upgrade Agent** who is not an admin: they may only deploy
    /// to the SSH destination recorded for the agent.
    Upgrader,
}

/// `status` as the API answers it: never with the agent token. The token
/// would let whoever reads it connect as the agent and receive its
/// repositories' passphrases, and the agent reads it from the token file the
/// deploy installed, so nobody needs to.
fn without_token(status: DeployStatusResponse) -> DeployStatusResponse {
    DeployStatusResponse {
        token: None,
        ..status
    }
}

/// Require the calling user to have the `can_upgrade_agent` permission, and
/// tell whether they are an admin.
pub(crate) async fn require_upgrade_agent(
    pool: &sqlx::PgPool,
    principal: crate::api::principal::Principal<'_>,
) -> Result<DeployRole, ApiError> {
    let effective = crate::api::principal::effective_permissions(pool, principal).await?;
    if effective.can_delete_repo {
        return Ok(DeployRole::Admin);
    }
    if effective.can_upgrade_agent {
        return Ok(DeployRole::Upgrader);
    }
    Err(ApiError::Forbidden(
        "upgrade agent permission required".to_string(),
    ))
}

/// Rejects a deploy request whose strings exceed their [`MaxLen`] caps.
fn validate_deploy_lengths(req: &DeployAgentRequest) -> Result<(), ApiError> {
    helpers::validate_max_len(&req.ssh_host, "ssh_host", MaxLen::Hostname)?;
    helpers::validate_max_len(&req.ssh_user, "ssh_user", MaxLen::Name)?;
    req.server_url.as_deref().map_or(Ok(()), |server_url| {
        helpers::validate_max_len(server_url, "server_url", MaxLen::Url)
    })
}

/// Rejects a server URL that is blank or holds a control character, such as
/// a line break. The URL is written into the agent's systemd unit.
fn validate_server_url(server_url: &str) -> Result<(), ApiError> {
    helpers::validate_non_empty(server_url.trim(), "server_url")?;
    helpers::validate_single_line(server_url, "server_url")
}

/// The server URL a deploy's audit entry records: the one it sets, or the one
/// it was asked to keep; empty when it keeps the host's without being told
/// which that is.
fn audited_server_url(server_url: &ssh::ServerUrl) -> &str {
    match server_url {
        ssh::ServerUrl::Set(url) => url,
        ssh::ServerUrl::Keep { requested } => requested.as_deref().unwrap_or_default(),
    }
}

#[cfg(test)]
mod tests {
    use shared::time::Timestamp;

    use super::*;

    fn deploy_request(overrides: &serde_json::Value) -> DeployAgentRequest {
        let mut body = serde_json::json!({
            "ssh_host": "web-server-01.example.com",
            "ssh_user": "root",
            "server_url": "https://backup.example.com",
        });
        body.as_object_mut()
            .unwrap()
            .extend(overrides.as_object().unwrap().clone());
        serde_json::from_value(body).unwrap()
    }

    #[test]
    fn deploy_lengths_accept_every_field_at_its_limit() {
        let req = deploy_request(&serde_json::json!({
            "ssh_host": "a".repeat(MaxLen::Hostname.chars()),
            "ssh_user": "a".repeat(MaxLen::Name.chars()),
            "server_url": "a".repeat(MaxLen::Url.chars()),
        }));
        assert!(validate_deploy_lengths(&req).is_ok());
    }

    #[test]
    fn deploy_lengths_reject_each_over_limit_field_by_name() {
        let cases = [
            ("ssh_host", MaxLen::Hostname),
            ("ssh_user", MaxLen::Name),
            ("server_url", MaxLen::Url),
        ];
        for (field, max) in cases {
            let req = deploy_request(
                &serde_json::json!({ field: "a".repeat(max.chars().saturating_add(1)) }),
            );
            let message = helpers::rejection_message(validate_deploy_lengths(&req));
            assert!(message.starts_with(&format!("{field} ")), "{message}");
        }
    }

    #[tokio::test]
    async fn a_signed_agent_needs_a_signature_beside_the_offered_binary() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!signed_agent_available(dir.path()).await);

        let binary = format!("agent-{}", std::env::consts::ARCH);
        tokio::fs::write(dir.path().join(&binary), b"agent")
            .await
            .unwrap();
        assert!(!signed_agent_available(dir.path()).await);

        tokio::fs::write(dir.path().join(format!("{binary}.minisig")), b"sig")
            .await
            .unwrap();
        assert!(signed_agent_available(dir.path()).await);
    }

    #[tokio::test]
    async fn a_signed_windows_agent_is_the_package_with_its_signature() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!signed_windows_agent_available(dir.path()).await);

        tokio::fs::write(dir.path().join(install::WINDOWS_PACKAGE), b"package")
            .await
            .unwrap();
        assert!(!signed_windows_agent_available(dir.path()).await);

        let signature = dir.path().join(install::WINDOWS_PACKAGE_SIGNATURE);
        tokio::fs::write(signature, b"sig").await.unwrap();
        assert!(signed_windows_agent_available(dir.path()).await);
        // It is no binary a deploy over SSH could install.
        assert_eq!(
            ssh::list_agent_binaries(dir.path()).await,
            Vec::<String>::new()
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_offered_agent_runs_without_the_servers_environment() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let binary = dir.path().join(format!("agent-{}", std::env::consts::ARCH));
        // Cargo sets this one for the test process, which stands in for the server.
        assert!(std::env::var_os("CARGO_MANIFEST_DIR").is_some());
        let script = "#!/bin/sh\necho \"agent ${CARGO_MANIFEST_DIR:-1.2.0}\"\n";
        tokio::fs::write(&binary, script).await.unwrap();
        tokio::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755))
            .await
            .unwrap();

        // Tried again while another test's fork still holds the script open for writing.
        let version = async {
            let mut version = None;
            while version.is_none() {
                version = query_available_agent_version(dir.path()).await;
            }
            version
        };
        let version = tokio::time::timeout(std::time::Duration::from_secs(10), version).await;

        assert_eq!(version.unwrap().as_deref(), Some("1.2.0"));
    }

    #[test]
    fn a_rollout_host_follows_its_deploy_through_the_steps() {
        let states: Vec<_> = DeployStep::iter().map(rollout_state_of).collect();

        assert_eq!(
            states,
            [
                UpgradeHostState::Fetching,
                UpgradeHostState::Fetching,
                UpgradeHostState::Installing,
                UpgradeHostState::Installing,
                UpgradeHostState::Reconnecting,
            ]
        );
    }

    #[test]
    fn a_server_url_with_a_control_character_or_nothing_in_it_is_refused() {
        for refused in [
            "",
            "  ",
            "wss://backup.example\nExecStartPre=/bin/sh",
            "wss://backup.example\r",
            "wss://backup\u{0}.example",
            "wss://backup.example\t",
        ] {
            let result = validate_server_url(refused);
            assert!(
                matches!(result, Err(ApiError::BadRequest(_))),
                "{refused:?}: {result:?}"
            );
        }
        assert!(validate_server_url("wss://backup.example:8443/ws?x=1").is_ok());
    }

    #[test]
    fn a_line_break_in_the_server_url_is_named_in_the_refusal() {
        let message = helpers::rejection_message(validate_server_url("a\nb"));

        assert!(message.contains("control characters"), "{message}");
    }

    #[test]
    fn only_an_admin_sets_the_server_url_and_a_tunnel_always_does() {
        let url = || Some("wss://chosen.example".to_owned());
        let tunnel = || Some("ws://127.0.0.1:18080".to_owned());
        let set = |url: &str| ssh::ServerUrl::Set(url.to_owned());
        let keep = |requested: Option<String>| ssh::ServerUrl::Keep { requested };

        assert_eq!(
            deploy_server_url(None, url(), DeployRole::Admin),
            set("wss://chosen.example")
        );
        assert_eq!(deploy_server_url(None, None, DeployRole::Admin), keep(None));
        assert_eq!(
            deploy_server_url(None, url(), DeployRole::Upgrader),
            keep(url())
        );
        assert_eq!(
            deploy_server_url(None, None, DeployRole::Upgrader),
            keep(None)
        );
        for role in [DeployRole::Admin, DeployRole::Upgrader] {
            assert_eq!(
                deploy_server_url(tunnel(), url(), role),
                set("ws://127.0.0.1:18080")
            );
        }
    }

    #[test]
    fn the_audit_records_the_server_url_set_or_asked_to_be_kept() {
        let set = ssh::ServerUrl::Set("wss://set.example".to_owned());
        let asked = ssh::ServerUrl::Keep {
            requested: Some("wss://asked.example".to_owned()),
        };
        let kept = ssh::ServerUrl::Keep { requested: None };

        assert_eq!(audited_server_url(&set), "wss://set.example");
        assert_eq!(audited_server_url(&asked), "wss://asked.example");
        assert_eq!(audited_server_url(&kept), "");
    }

    #[test]
    fn a_skipped_deploy_reports_success_without_running_any_step() {
        let status = skipped_status(Some("1.2.0".to_owned()));

        assert_eq!(status.state, DeployJobState::Succeeded);
        assert!(status.skipped);
        assert_eq!(status.available_version.as_deref(), Some("1.2.0"));
        assert_eq!(status.token, None);
        assert_eq!(status.steps.len(), DeployStep::iter().count());
        assert!(
            status
                .steps
                .iter()
                .all(|s| s.status == DeployStepStatus::Pending)
        );
    }

    /// Nobody reads a deploy's token through the API, an admin included:
    /// whoever has it can connect as the agent and receive its passphrases.
    #[test]
    fn the_api_never_answers_with_a_deploys_token() {
        let finished = DeployStatusResponse {
            token: Some("t0ken-s3cret".to_owned()),
            ..skipped_status(Some("1.2.0".to_owned()))
        };

        let answered = without_token(finished);

        assert_eq!(answered.token, None);
        assert_eq!(answered.available_version.as_deref(), Some("1.2.0"));
    }

    #[test]
    fn enabled_tunnel_uses_loopback_server_url() {
        let tunnel = db::SshTunnel {
            id: 1,
            agent_id: 2,
            ssh_host: "agent.example.com".to_string(),
            ssh_user: "root".to_string(),
            ssh_port: 22,
            tunnel_port: 18080,
            enabled: true,
            ssh_host_key: None,
            created_at: Timestamp::now(),
        };

        assert_eq!(
            tunnel_server_url(&tunnel),
            Some("ws://127.0.0.1:18080".to_string())
        );
    }

    #[test]
    fn disabled_tunnel_does_not_override_server_url() {
        let tunnel = db::SshTunnel {
            id: 1,
            agent_id: 2,
            ssh_host: "agent.example.com".to_string(),
            ssh_user: "root".to_string(),
            ssh_port: 22,
            tunnel_port: 18080,
            enabled: false,
            ssh_host_key: None,
            created_at: Timestamp::now(),
        };

        assert_eq!(tunnel_server_url(&tunnel), None);
    }

    // Tests combined into one: both mutate AGENT_BINARY_DIR env var, causing races when parallel.
    #[tokio::test]
    async fn agent_binary_dir_selection() {
        let _gate = crate::test_support::AGENT_BINARY_DIR_GATE.lock().await;
        unsafe { std::env::set_var("AGENT_BINARY_DIR", "/custom/path") };
        assert_eq!(agent_binary_dir().await, PathBuf::from("/custom/path"));

        unsafe { std::env::remove_var("AGENT_BINARY_DIR") };
        assert!(agent_binary_dir().await.is_absolute());
    }

    #[test]
    fn should_skip_deploy_skips_only_when_current_untunneled_and_not_forced() {
        assert!(should_skip_deploy(false, true, false));
        assert!(
            !should_skip_deploy(false, true, true),
            "force must bypass the skip"
        );
        assert!(
            !should_skip_deploy(false, false, false),
            "not current -> never skip"
        );
        assert!(
            !should_skip_deploy(true, true, false),
            "a tunnel must always redeploy so it can be re-established"
        );
        assert!(!should_skip_deploy(true, true, true));
    }

    #[test]
    fn agent_is_current_uses_commit_count_when_both_present() {
        assert!(agent_is_current(Some(10), Some(10), None, None));
        assert!(agent_is_current(Some(10), Some(11), None, None));
        assert!(!agent_is_current(Some(11), Some(10), None, None));
    }

    #[test]
    fn agent_is_current_falls_back_to_version_string() {
        assert!(agent_is_current(None, None, Some("1.2.3"), Some("1.2.3")));
        assert!(!agent_is_current(None, None, Some("1.2.4"), Some("1.2.3")));
        assert!(!agent_is_current(None, None, None, Some("1.2.3")));
        // falls back to version when only one count is available
        assert!(agent_is_current(
            Some(5),
            None,
            Some("1.2.3"),
            Some("1.2.3")
        ));
        assert!(!agent_is_current(
            Some(5),
            None,
            Some("1.2.4"),
            Some("1.2.3")
        ));
    }

    #[test]
    fn agent_deploy_is_refused_only_in_desktop_mode() {
        assert!(ensure_agent_deploy_allowed(DeploymentMode::Server).is_ok());
        assert!(matches!(
            ensure_agent_deploy_allowed(DeploymentMode::Desktop),
            Err(ApiError::Forbidden(msg)) if msg.contains("desktop app")
        ));
    }

    /// Deploys that run on the server, against a stand-in SSH host, a real
    /// database and a registry the test connects the "restarted" agent to.
    mod server_side {
        use std::time::Duration;

        use axum::http::StatusCode;
        use shared::{
            audit::{AgentDeployOutcome, AuditEvent},
            responses::{DeployJobState, DeployStatusResponse, DeployStepStatus},
        };
        use sqlx::PgPool;

        use super::super::{
            DeployAgentRequest, DeployRequest, DeployRequester, DeployRole, DeployRun, begin_job,
            run_deploy, start_deploy,
        };
        use crate::{
            AppState,
            api::audit_trail::ClientIp,
            db,
            deploy_jobs::JobId,
            error::ApiError,
            ssh::deploy_tests::stand_in_host,
            test_support::{build_test_state, insert_auth_user},
        };

        const USER_PASSWORD: &str = "passw0rd-s3cret";

        fn state(pool: &PgPool) -> AppState {
            build_test_state(pool.clone(), b"agent-deploy-test-key")
        }

        /// A deploy of `agent_id` to the stand-in host on `port`, which waits
        /// `reconnect_timeout` for the agent to come back.
        fn run_for(
            state: &AppState,
            agent_id: i64,
            job: JobId,
            port: u16,
            binaries: &std::path::Path,
            reconnect_timeout: Duration,
        ) -> DeployRun {
            DeployRun {
                pool: state.pool.clone(),
                registry: state.registry.clone(),
                jobs: state.deploy_jobs.clone(),
                job,
                agent_id,
                hostname: "deploy-host".to_owned(),
                ssh_host: "127.0.0.1".to_owned(),
                ssh_user: "deployer".to_owned(),
                ssh_port: port,
                ssh_password: Some(USER_PASSWORD.to_owned()),
                binary_dir: binaries.to_path_buf(),
                server_url: crate::ssh::ServerUrl::Set("wss://backup.example".to_owned()),
                token: "t0ken-s3cret".to_owned(),
                server_key: "S3rverKey=".to_owned(),
                available_version: Some("1.2.0".to_owned()),
                server_commit_count: None,
                reconnect_timeout,
                reconnect_poll: Duration::from_millis(10),
                deadline: Duration::from_mins(1),
            }
        }

        async fn binaries() -> tempfile::TempDir {
            let dir = tempfile::tempdir().expect("tempdir");
            tokio::fs::write(dir.path().join("agent-x86_64"), b"agent")
                .await
                .expect("write binary");
            dir
        }

        async fn agent_id(pool: &PgPool) -> i64 {
            db::insert_agent(pool, "deploy-host", None, "old-hash", None, None)
                .await
                .expect("insert agent")
                .id
        }

        const USER: i64 = 1;

        /// Makes the agent connect, as the restarted process would.
        fn reconnect_soon(state: &AppState, agent_id: i64) {
            let registry = state.registry.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(100)).await;
                let (sender, _receiver) = tokio::sync::mpsc::channel(1);
                registry
                    .register(agent_id, sender, false, None, Some("new".to_owned()))
                    .await;
            });
        }

        #[ignore = "requires DATABASE_URL"]
        #[sqlx::test(migrations = "./migrations")]
        async fn a_deploy_ends_once_the_restarted_agent_has_connected_and_is_recorded(
            pool: PgPool,
        ) {
            let state = state(&pool);
            let agent_id = agent_id(&pool).await;
            let (port, _recorded) = stand_in_host(None).await;
            let binaries = binaries().await;
            let job = state.deploy_jobs.start(agent_id, USER).expect("start");
            reconnect_soon(&state, agent_id);

            run_deploy(run_for(
                &state,
                agent_id,
                job,
                port,
                binaries.path(),
                Duration::from_secs(30),
            ))
            .await;

            let status = state.deploy_jobs.status(agent_id, USER).expect("a result");
            assert_eq!(status.state, DeployJobState::Succeeded, "{status:?}");
            assert!(
                status
                    .steps
                    .iter()
                    .all(|s| s.status == DeployStepStatus::Done),
                "{status:?}"
            );
            assert_eq!(status.token.as_deref(), Some("t0ken-s3cret"));
            assert_eq!(status.error, None);
            let agent = db::get_agent_by_hostname(&pool, "deploy-host", None)
                .await
                .expect("the agent");
            assert_eq!(agent.agent_version.as_deref(), Some("1.2.0"));
            assert_eq!(agent.last_ssh_user.as_deref(), Some("deployer"));
        }

        /// Recording what was deployed is bookkeeping after the fact: the host
        /// is already deployed, so failing to write it down is not the deploy's
        /// failure.
        #[ignore = "requires DATABASE_URL"]
        #[sqlx::test(migrations = "./migrations")]
        async fn a_deploy_still_succeeds_when_it_cannot_be_recorded(pool: PgPool) {
            let state = state(&pool);
            let agent_id = agent_id(&pool).await;
            let (port, _recorded) = stand_in_host(None).await;
            let binaries = binaries().await;
            let job = state.deploy_jobs.start(agent_id, USER).expect("start");
            reconnect_soon(&state, agent_id);
            pool.close().await;

            run_deploy(run_for(
                &state,
                agent_id,
                job,
                port,
                binaries.path(),
                Duration::from_secs(30),
            ))
            .await;

            let status = state.deploy_jobs.status(agent_id, USER).expect("a result");
            assert_eq!(status.state, DeployJobState::Succeeded, "{status:?}");
            assert_eq!(status.error, None);
        }

        #[ignore = "requires DATABASE_URL"]
        #[sqlx::test(migrations = "./migrations")]
        async fn a_deploy_whose_agent_never_returns_fails_in_the_reconnect_step(pool: PgPool) {
            let state = state(&pool);
            let agent_id = agent_id(&pool).await;
            let (port, _recorded) = stand_in_host(None).await;
            let binaries = binaries().await;
            let job = state.deploy_jobs.start(agent_id, USER).expect("start");

            run_deploy(run_for(
                &state,
                agent_id,
                job,
                port,
                binaries.path(),
                Duration::from_millis(200),
            ))
            .await;

            let status = state.deploy_jobs.status(agent_id, USER).expect("a result");
            assert_eq!(status.state, DeployJobState::Failed, "{status:?}");
            let steps: Vec<_> = status.steps.iter().map(|s| s.status).collect();
            assert_eq!(
                steps,
                [
                    DeployStepStatus::Done,
                    DeployStepStatus::Done,
                    DeployStepStatus::Done,
                    DeployStepStatus::Done,
                    DeployStepStatus::Failed,
                ]
            );
            assert!(
                status
                    .error
                    .as_deref()
                    .is_some_and(|e| e.contains("did not connect back")),
                "{status:?}"
            );
            assert!(
                status.token.is_some(),
                "the token is on the host, so it is kept"
            );
        }

        /// A deploy that may not set the server URL, such as one a holder of
        /// **Upgrade Agent** started, fails on a host whose unit sets none,
        /// before anything is installed or recorded.
        #[ignore = "requires DATABASE_URL"]
        #[sqlx::test(migrations = "./migrations")]
        async fn a_deploy_that_must_keep_a_server_url_the_host_lacks_fails_in_the_connect_step(
            pool: PgPool,
        ) {
            let state = state(&pool);
            let agent_id = agent_id(&pool).await;
            let (port, recorded) = stand_in_host(None).await;
            let binaries = binaries().await;
            let job = state.deploy_jobs.start(agent_id, USER).expect("start");
            let mut run = run_for(
                &state,
                agent_id,
                job,
                port,
                binaries.path(),
                Duration::from_secs(30),
            );
            run.server_url = crate::ssh::ServerUrl::Keep { requested: None };

            run_deploy(run).await;

            let status = state.deploy_jobs.status(agent_id, USER).expect("a result");
            assert_eq!(status.state, DeployJobState::Failed, "{status:?}");
            assert!(
                status
                    .error
                    .as_deref()
                    .is_some_and(|e| e.contains("an admin must deploy it")),
                "{status:?}"
            );
            assert_eq!(
                status.steps.first().map(|s| s.status),
                Some(DeployStepStatus::Failed)
            );
            assert!(recorded.lock().expect("recorded").files.is_empty());
            let agent = db::get_agent_by_hostname(&pool, "deploy-host", None)
                .await
                .expect("the agent");
            assert_eq!(agent.last_ssh_user, None);
        }

        /// A host that takes the connection and never says anything must not hold
        /// the deploy for ever: it ends at its deadline, in the step it was in.
        #[ignore = "requires DATABASE_URL"]
        #[sqlx::test(migrations = "./migrations")]
        async fn a_host_that_never_answers_ends_the_deploy_at_its_deadline(pool: PgPool) {
            let state = state(&pool);
            let agent_id = agent_id(&pool).await;
            // The connection is made - the system completes it for a listener
            // that is bound - but nothing ever answers the SSH handshake.
            let silent = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind");
            let port = silent.local_addr().expect("address").port();
            let binaries = binaries().await;
            let job = state.deploy_jobs.start(agent_id, USER).expect("start");
            let mut run = run_for(
                &state,
                agent_id,
                job,
                port,
                binaries.path(),
                Duration::from_secs(30),
            );
            run.deadline = Duration::from_millis(300);

            run_deploy(run).await;

            let status = state.deploy_jobs.status(agent_id, USER).expect("a result");
            assert_eq!(status.state, DeployJobState::Failed, "{status:?}");
            assert!(
                status
                    .error
                    .as_deref()
                    .is_some_and(|e| e.contains("did not finish")),
                "{status:?}"
            );
            let steps: Vec<_> = status.steps.iter().map(|s| s.status).collect();
            assert_eq!(steps.first(), Some(&DeployStepStatus::Failed));
            assert!(
                steps
                    .iter()
                    .skip(1)
                    .all(|s| *s == DeployStepStatus::Pending),
                "{status:?}"
            );
        }

        #[ignore = "requires DATABASE_URL"]
        #[sqlx::test(migrations = "./migrations")]
        async fn a_host_that_refuses_the_install_fails_the_deploy_there_and_leaves_the_agent_alone(
            pool: PgPool,
        ) {
            let state = state(&pool);
            let agent_id = agent_id(&pool).await;
            let (port, _recorded) = stand_in_host(Some("assimilate-agent-binary-")).await;
            let binaries = binaries().await;
            let job = state.deploy_jobs.start(agent_id, USER).expect("start");

            run_deploy(run_for(
                &state,
                agent_id,
                job,
                port,
                binaries.path(),
                Duration::from_secs(30),
            ))
            .await;

            let status = state.deploy_jobs.status(agent_id, USER).expect("a result");
            assert_eq!(status.state, DeployJobState::Failed, "{status:?}");
            assert!(
                status
                    .error
                    .as_deref()
                    .is_some_and(|e| e.contains("failed to install the agent binary")),
                "{status:?}"
            );
            let agent = db::get_agent_by_hostname(&pool, "deploy-host", None)
                .await
                .expect("the agent");
            assert_eq!(agent.agent_version, None, "a failed deploy records nothing");
            assert_eq!(agent.last_ssh_user, None);
        }

        #[ignore = "requires DATABASE_URL"]
        #[sqlx::test(migrations = "./migrations")]
        async fn a_deploy_that_cannot_get_its_token_is_forgotten_so_the_agent_is_not_left_busy(
            pool: PgPool,
        ) {
            let state = state(&pool);

            // No such agent: the token cannot be stored.
            let missing = begin_job(&state, 424_242, USER).await;

            assert!(matches!(missing, Err(ApiError::NotFound(_))), "{missing:?}");
            state
                .deploy_jobs
                .start(424_242, USER)
                .expect("the failed attempt left no deploy behind");
        }

        #[ignore = "requires DATABASE_URL"]
        #[sqlx::test(migrations = "./migrations")]
        async fn a_second_attempt_while_one_runs_is_a_conflict(pool: PgPool) {
            let state = state(&pool);
            let agent_id = agent_id(&pool).await;
            state.deploy_jobs.start(agent_id, USER).expect("start");

            let second = begin_job(&state, agent_id, USER).await;

            assert!(matches!(second, Err(ApiError::Conflict(_))), "{second:?}");
        }

        /// Asks to deploy `agent_id`, which already runs 1.2.0, from a binary
        /// directory that offers 1.2.0 too, as `username`.
        #[cfg(unix)]
        async fn deploy_current_agent(
            state: &AppState,
            agent_id: i64,
            username: &str,
        ) -> (StatusCode, DeployStatusResponse, i64) {
            use std::os::unix::fs::PermissionsExt;

            db::update_last_seen_and_version(&state.pool, agent_id, "1.2.0", None, None, None)
                .await
                .expect("set version");
            let dir = tempfile::tempdir().expect("tempdir");
            let binary = dir.path().join(format!("agent-{}", std::env::consts::ARCH));
            tokio::fs::write(&binary, "#!/bin/sh\necho 'agent 1.2.0'\n")
                .await
                .expect("write binary");
            tokio::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755))
                .await
                .expect("make it executable");
            let user = insert_auth_user(&state.pool, username).await;
            let request: DeployAgentRequest = serde_json::from_value(serde_json::json!({
                "ssh_host": "127.0.0.1",
                "ssh_user": "root",
                "server_url": "https://backup.example.com",
            }))
            .expect("request");

            let (code, started) = start_deploy(
                state,
                &DeployRequester::new(&user, ClientIp::default()),
                "deploy-host",
                None,
                DeployRequest {
                    req: request,
                    role: DeployRole::Admin,
                },
                dir.path().to_path_buf(),
            )
            .await
            .expect("started");
            (code, started, user.user_id)
        }

        /// An agent that already runs the version on offer is not deployed to,
        /// and no deploy is recorded for it.
        #[cfg(unix)]
        #[ignore = "requires DATABASE_URL"]
        #[sqlx::test(migrations = "./migrations")]
        async fn an_agent_that_is_already_current_is_reported_as_skipped(pool: PgPool) {
            let state = state(&pool);
            let agent_id = agent_id(&pool).await;

            let (code, started, user_id) =
                deploy_current_agent(&state, agent_id, "skip-user").await;

            assert_eq!(code, StatusCode::OK);
            assert!(started.skipped, "{started:?}");
            assert_eq!(started.available_version.as_deref(), Some("1.2.0"));
            assert!(state.deploy_jobs.status(agent_id, user_id).is_none());
        }

        /// A deploy that had nothing to do is still audited, as started and
        /// skipped, so every request to deploy an agent leaves a trace.
        #[cfg(unix)]
        #[ignore = "requires DATABASE_URL"]
        #[sqlx::test(migrations = "./migrations")]
        async fn a_skipped_deploy_is_audited_as_started_and_skipped(pool: PgPool) {
            let state = state(&pool);
            let agent_id = agent_id(&pool).await;

            deploy_current_agent(&state, agent_id, "skip-auditor").await;

            // Newest first, as the audit log lists them.
            let events = crate::test_support::audit_events(&pool).await;
            assert_eq!(
                events,
                [
                    AuditEvent::FinishAgentDeploy {
                        hostname: "deploy-host".to_owned(),
                        domain: None,
                        outcome: AgentDeployOutcome::Skipped,
                        error: None,
                    },
                    AuditEvent::StartAgentDeploy {
                        hostname: "deploy-host".to_owned(),
                        domain: None,
                        ssh_host: "127.0.0.1".to_owned(),
                        ssh_user: "root".to_owned(),
                        ssh_port: 22,
                        server_url: "https://backup.example.com".to_owned(),
                        force: false,
                    },
                ]
            );
        }
    }

    mod desktop_mode {
        use axum::extract::{Path, Query, State};
        use shared::types::DeploymentMode;
        use sqlx::PgPool;

        use super::{
            super::{DeployAgentRequest, DeployRole, deploy_agent},
            deployer,
        };
        use crate::{
            AppState,
            api::{audit_trail::ClientIp, helpers::DomainQuery},
            error::{ApiError, ApiJson},
            test_support::build_test_state,
        };

        fn desktop_state(pool: &PgPool) -> AppState {
            AppState {
                deployment_mode: DeploymentMode::Desktop,
                ..build_test_state(pool.clone(), b"agent-deploy-test-key")
            }
        }

        fn refused_for_desktop<T>(result: Result<T, ApiError>) -> bool {
            matches!(result, Err(ApiError::Forbidden(msg)) if msg.contains("desktop app"))
        }

        // Refused before any SSH connection is attempted: nothing listens
        // on the requested host.
        #[ignore = "requires DATABASE_URL"]
        #[sqlx::test(migrations = "./migrations")]
        async fn deploy_is_refused_in_desktop_mode(pool: PgPool) {
            // A user who may deploy agents in server mode, so only the mode
            // can refuse them.
            let auth = deployer(&pool, "desktop-deploy-user", DeployRole::Upgrader).await;
            let request = DeployAgentRequest {
                ssh_host: "192.0.2.1".to_owned(),
                ssh_user: "borg".to_owned(),
                ssh_port: None,
                ssh_password: None,
                server_url: Some("http://127.0.0.1:3000".to_owned()),
                force: false,
            };

            let result = deploy_agent(
                State(desktop_state(&pool)),
                auth,
                ClientIp::default(),
                Path("desktop-host".to_owned()),
                Query(DomainQuery { domain: None }),
                ApiJson(request),
            )
            .await;

            assert!(refused_for_desktop(result));
        }
    }

    /// A user who holds **Upgrade Agent**, or is an admin.
    async fn deployer(
        pool: &sqlx::PgPool,
        username: &str,
        role: DeployRole,
    ) -> crate::api::auth::AuthUser {
        let auth = crate::test_support::insert_auth_user(pool, username).await;
        let mut params = empty_role_params(username);
        params.can_upgrade_agent = true;
        params.can_delete_repo = role == DeployRole::Admin;
        let role = db::insert_role(pool, &params).await.expect("insert role");
        db::set_user_roles(pool, auth.user_id, &[role.id])
            .await
            .expect("assign role");
        auth
    }

    /// What a deploy request may name, and what it may leave out.
    mod request_scope {
        use axum::{
            extract::{Path, Query, State},
            http::StatusCode,
        };
        use shared::audit::AuditEvent;
        use sqlx::PgPool;

        use super::{
            super::{DeployAgentRequest, DeployRole, deploy_agent},
            deployer,
        };
        use crate::{
            api::{audit_trail::ClientIp, auth::AuthUser, helpers::DomainQuery},
            db,
            error::{ApiError, ApiJson},
            test_support::build_test_state,
        };

        fn request(server_url: Option<&str>) -> DeployAgentRequest {
            DeployAgentRequest {
                ssh_host: "127.0.0.1".to_owned(),
                ssh_user: "root".to_owned(),
                ssh_port: Some(1),
                ssh_password: None,
                server_url: server_url.map(str::to_owned),
                force: true,
            }
        }

        async fn deploy(
            pool: &PgPool,
            auth: AuthUser,
            req: DeployAgentRequest,
        ) -> Result<StatusCode, ApiError> {
            deploy_agent(
                State(build_test_state(pool.clone(), b"agent-deploy-test-key")),
                auth,
                ClientIp::default(),
                Path("scope-host".to_owned()),
                Query(DomainQuery { domain: None }),
                ApiJson(req),
            )
            .await
            .map(|(status, _)| status)
        }

        /// The agent the tests deploy, recorded as deployed to 127.0.0.1 on
        /// port 1 as root, which refuses SSH.
        async fn recorded_agent(pool: &PgPool) -> i64 {
            let agent = db::insert_agent(pool, "scope-host", None, "hash", None, None)
                .await
                .expect("insert agent");
            db::update_agent_process(
                pool,
                agent.id,
                db::AgentProcessPatch {
                    start_agent_enabled: false,
                    stop_agent_after_backup: false,
                    ssh_host: Some("127.0.0.1"),
                    ssh_port: 1,
                    agent_service_name: "assimilate-agent",
                },
            )
            .await
            .expect("record the SSH host");
            db::update_last_ssh_user(pool, agent.id, "root")
                .await
                .expect("record the SSH user");
            agent.id
        }

        /// A server URL is written into the agent's systemd unit, so one with
        /// a line break or another control character is refused for everyone,
        /// an admin included, before a token is staged.
        #[ignore = "requires DATABASE_URL"]
        #[sqlx::test(migrations = "./migrations")]
        async fn a_server_url_with_a_control_character_is_refused_for_everyone(pool: PgPool) {
            recorded_agent(&pool).await;
            let admin = deployer(&pool, "scope-admin", DeployRole::Admin).await;
            let upgrader = deployer(&pool, "scope-upgrader", DeployRole::Upgrader).await;

            for url in [
                "https://backup.example.com\nExecStartPre=/bin/sh -c id",
                "https://backup.example.com\r",
                "https://backup\u{7f}.example.com",
            ] {
                for auth in [admin.clone(), upgrader.clone()] {
                    let who = auth.username.clone();
                    let result = deploy(&pool, auth, request(Some(url))).await;
                    assert!(
                        matches!(&result, Err(ApiError::BadRequest(message))
                            if message.contains("server_url")),
                        "{who}, {url:?}: {result:?}"
                    );
                }
            }
            let pending = db::get_agent_token_hashes(&pool, "scope-host")
                .await
                .expect("token hashes")
                .first()
                .and_then(|agent| agent.pending_token_hash.clone());
            assert_eq!(pending, None, "a refused deploy stages no token");
        }

        /// A holder of **Upgrade Agent** need not name a server URL: their
        /// deploy to the recorded destination keeps the one the host's unit
        /// sets, and is audited without one.
        #[ignore = "requires DATABASE_URL"]
        #[sqlx::test(migrations = "./migrations")]
        async fn an_upgrader_may_deploy_without_a_server_url(pool: PgPool) {
            recorded_agent(&pool).await;
            let upgrader = deployer(&pool, "keep-url-upgrader", DeployRole::Upgrader).await;

            let status = deploy(&pool, upgrader, request(None)).await;

            assert_eq!(status.expect("started"), StatusCode::ACCEPTED);
            let events = crate::test_support::audit_events(&pool).await;
            assert!(
                events.iter().any(|event| matches!(
                    event,
                    AuditEvent::StartAgentDeploy { server_url, .. } if server_url.is_empty()
                )),
                "{events:?}"
            );
        }
    }

    fn empty_role_params(name: &str) -> db::InsertRoleParams<'_> {
        db::InsertRoleParams {
            name,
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
            can_upgrade_agent: false,
            can_view_all_agents: false,
        }
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn require_upgrade_agent_rejects_user_without_the_permission(pool: sqlx::PgPool) {
        let user = db::insert_user(&pool, "no-perms", "hash")
            .await
            .expect("insert user");
        let role = db::insert_role(&pool, &empty_role_params("no-perms-role"))
            .await
            .expect("insert role");
        db::set_user_roles(&pool, user.id, &[role.id])
            .await
            .expect("assign role");

        let result =
            require_upgrade_agent(&pool, crate::api::principal::Principal::user(user.id)).await;
        assert!(matches!(result, Err(ApiError::Forbidden(_))));
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn require_upgrade_agent_allows_user_with_can_upgrade_agent(pool: sqlx::PgPool) {
        let user = db::insert_user(&pool, "upgrader", "hash")
            .await
            .expect("insert user");
        let mut params = empty_role_params("upgrader-role");
        params.can_upgrade_agent = true;
        let role = db::insert_role(&pool, &params).await.expect("insert role");
        db::set_user_roles(&pool, user.id, &[role.id])
            .await
            .expect("assign role");

        require_upgrade_agent(&pool, crate::api::principal::Principal::user(user.id))
            .await
            .expect("user with can_upgrade_agent should pass");
    }

    /// The deploy endpoints tell an admin from a holder of **Upgrade Agent**,
    /// since only the admin may read a deploy's token.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn require_upgrade_agent_tells_an_admin_from_an_upgrader(pool: sqlx::PgPool) {
        let mut roles = Vec::new();
        for (name, admin) in [("upgrader-only", false), ("admin-ish", true)] {
            let user = db::insert_user(&pool, name, "hash")
                .await
                .expect("insert user");
            let mut params = empty_role_params(name);
            params.can_upgrade_agent = !admin;
            params.can_delete_repo = admin;
            let role = db::insert_role(&pool, &params).await.expect("insert role");
            db::set_user_roles(&pool, user.id, &[role.id])
                .await
                .expect("assign role");
            roles.push(
                require_upgrade_agent(&pool, crate::api::principal::Principal::user(user.id))
                    .await
                    .expect("allowed"),
            );
        }

        assert_eq!(roles, [DeployRole::Upgrader, DeployRole::Admin]);
    }

    // Regression test for the missing admin-bypass clause: a role with
    // can_delete_repo (the codebase-wide "admin" bit - see
    // docs/access-control.md) but without can_upgrade_agent explicitly set
    // must still pass, matching every other per-capability check
    // (tags.rs::ensure_manage_tags and friends).
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn require_upgrade_agent_allows_admin_bypass_via_can_delete_repo(pool: sqlx::PgPool) {
        let user = db::insert_user(&pool, "admin-like", "hash")
            .await
            .expect("insert user");
        let mut params = empty_role_params("admin-like-role");
        params.can_delete_repo = true;
        let role = db::insert_role(&pool, &params).await.expect("insert role");
        db::set_user_roles(&pool, user.id, &[role.id])
            .await
            .expect("assign role");

        require_upgrade_agent(&pool, crate::api::principal::Principal::user(user.id))
            .await
            .expect("can_delete_repo should bypass the upgrade-agent check");
    }
}
