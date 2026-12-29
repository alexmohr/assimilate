// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use std::{str::FromStr, time::Duration};

use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use serde::Deserialize;
use shared::{
    audit::AuditEvent,
    hooks::HookCommand,
    machines::UpdateMachinePowerRequest,
    protocol::ServerToAgent,
    responses::{
        AgentResponse, CreateAgentResponse, DeleteAgentArchivesResponse, MergeAgentResponse,
    },
    types::RepoId,
};
use tokio::sync::oneshot;
use uuid::Uuid;

use super::{
    audit_trail::{self, Actor, AuditTarget, ClientIp},
    auth::{AuthUser, RequireAdmin},
    helpers::{self, DomainQuery, MaxLen},
    permissions::check_repo_permission,
    principal,
    read_scope::{get_visible_agent, require_visible_agent, visible_agents},
};
use crate::{
    AppState, borg_2, config_assembler,
    db::{self, AgentRow, IMPORTED_TOKEN_HASH, patterns::HostnamePatternRow},
    error::{ApiError, ApiJson},
    repo_jobs, ssh,
    ws::stopped_backup,
};

/// Request payload for registering a new agent.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct CreateAgentRequest {
    /// Agent hostname.
    pub hostname: String,
    /// Optional display name.
    pub display_name: Option<String>,
    /// Optional DNS domain, to disambiguate this agent from others that
    /// report the same hostname.
    pub domain: Option<String>,
}

/// Request payload for updating an agent's configuration.
///
/// A default that is left out keeps its value. An empty one clears it.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct UpdateAgentRequest {
    /// New hostname (if changing).
    pub hostname: Option<String>,
    /// New display name.
    pub display_name: Option<String>,
    /// New DNS domain, to disambiguate this agent from others that report
    /// the same hostname.
    pub domain: Option<String>,
    /// Default backup source paths.
    pub default_backup_paths: Option<Vec<String>>,
    /// Default exclude patterns.
    pub default_exclude_patterns: Option<Vec<String>>,
    /// Include patterns: exceptions to the excludes.
    pub default_include_patterns: Option<Vec<String>>,
    /// Default pre-backup commands.
    pub default_pre_backup_commands: Option<Vec<HookCommand>>,
    /// Default post-backup commands.
    pub default_post_backup_commands: Option<Vec<HookCommand>>,
    /// Default file change detection patterns.
    pub default_file_change_patterns_raw: Option<String>,
}

/// Rejects an agent update whose strings exceed their [`MaxLen`] caps.
fn validate_update_agent_lengths(req: &UpdateAgentRequest) -> Result<(), ApiError> {
    helpers::validate_opt_max_len(req.hostname.as_deref(), "hostname", MaxLen::Hostname)?;
    helpers::validate_opt_max_len(req.display_name.as_deref(), "display_name", MaxLen::Name)?;
    helpers::validate_opt_max_len(req.domain.as_deref(), "domain", MaxLen::Hostname)?;
    helpers::validate_backup_sources(
        req.default_backup_paths.as_deref().unwrap_or_default(),
        "default_backup_paths",
    )?;
    helpers::validate_each_max_len(
        req.default_exclude_patterns.as_deref().unwrap_or_default(),
        "default_exclude_patterns",
        MaxLen::Path,
    )?;
    helpers::validate_each_max_len(
        req.default_include_patterns.as_deref().unwrap_or_default(),
        "default_include_patterns",
        MaxLen::Path,
    )?;
    helpers::validate_opt_max_len(
        req.default_file_change_patterns_raw.as_deref(),
        "default_file_change_patterns_raw",
        MaxLen::Text,
    )
}

fn default_agent_service_name() -> String {
    "assimilate-agent".to_owned()
}

/// Validates a machine's wake settings, whatever roles it plays: a positive
/// timeout, a well-formed MAC/
/// broadcast address whenever one is present (regardless of `wake_enabled`
/// -- the DB's MAC-format CHECK constraint applies unconditionally, and the
/// UI deliberately keeps stale values in the form after the wake toggle is
/// switched off), `wake_enabled` requiring a MAC, and `shutdown_after_backup`
/// requiring a MAC too.
///
/// Shutting down deliberately keys off having a MAC address rather than off
/// `wake_enabled`: a schedule's own `wake_override` can wake a host whose
/// `wake_enabled` is off (see [`shared::types::ScheduleWakeOverride`]), and
/// such a host still has to be allowed to shut down afterwards. Mirrors the
/// `agents_shutdown_requires_mac` / `repos_shutdown_requires_mac` CHECK
/// constraints.
pub(crate) fn validate_host_wake(wake: &UpdateMachinePowerRequest) -> Result<(), ApiError> {
    // Checked before parsing so an oversized value is reported as too long
    // rather than as malformed.
    helpers::validate_opt_max_len(
        wake.wake_mac_address.as_deref(),
        "wake_mac_address",
        MaxLen::Name,
    )?;
    helpers::validate_opt_max_len(
        wake.wake_broadcast_address.as_deref(),
        "wake_broadcast_address",
        MaxLen::Hostname,
    )?;
    if wake.wake_timeout_seconds <= 0 {
        return Err(ApiError::BadRequest(
            "wake timeout must be greater than zero".to_owned(),
        ));
    }
    if let Some(mac) = wake.wake_mac_address.as_deref() {
        crate::power::MacAddress::from_str(mac)
            .map_err(|e| ApiError::BadRequest(format!("invalid MAC address: {e}")))?;
    }
    if let Some(broadcast) = wake.wake_broadcast_address.as_deref() {
        // IPv4 only: send_wol_packet (power.rs) binds an IPv4 UdpSocket, and
        // Wake-on-LAN has no real IPv6 equivalent to begin with (IPv6 uses
        // multicast, not broadcast). A syntactically valid IPv6 address would
        // otherwise persist successfully and only fail silently at wake time.
        broadcast
            .parse::<std::net::Ipv4Addr>()
            .map_err(|_| ApiError::BadRequest("invalid broadcast address".to_owned()))?;
    }
    if wake.wake_mac_address.is_none() {
        if wake.wake_enabled {
            return Err(ApiError::BadRequest(
                "a MAC address is required to wake this host".to_owned(),
            ));
        }
        if wake.shutdown_after_backup {
            return Err(ApiError::BadRequest(
                "shutting down after backup requires a MAC address to wake this host with"
                    .to_owned(),
            ));
        }
    }
    Ok(())
}

/// Request payload for how the agent process is started and stopped around a
/// backup, and the SSH destination that is also used to shut the agent's
/// machine down. Waking and shutting the machine down are set on the machine
/// (`PUT /api/machines/{machine_id}/power`).
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct UpdateAgentProcessRequest {
    /// Whether to start the agent process over SSH before a backup if it
    /// isn't already connected once the host is up.
    pub start_agent_enabled: bool,
    /// Whether to stop the agent process after the backup, but only if this
    /// run is what started it.
    pub stop_agent_after_backup: bool,
    /// SSH hostname used to start/stop the agent process and to shut the
    /// host down, required when `start_agent_enabled`.
    pub ssh_host: Option<String>,
    /// SSH port for `ssh_host`.
    pub ssh_port: Option<i32>,
    /// Name of the systemd unit managing the agent process.
    #[serde(default = "default_agent_service_name")]
    pub agent_service_name: String,
}

/// Builds an [`AgentResponse`] for `agent`, resolving live connection and
/// restart capability from the registry by the agent's own hostname.
async fn build_agent_response(state: &AppState, agent: AgentRow) -> AgentResponse {
    let is_connected = state.registry.is_connected(agent.id).await;
    let (supports_restart, restart_unavailable_reason) =
        state.registry.restart_capability(agent.id).await;
    let snapshot_tools = state.registry.snapshot_tools(agent.id).await;
    let borg = state.registry.borg(agent.id).await;
    let borg_2 = state.registry.borg_2(agent.id).await;
    AgentResponse {
        id: agent.id,
        hostname: agent.hostname,
        display_name: agent.display_name,
        domain: agent.domain,
        agent_version: agent.agent_version,
        agent_git_sha: agent.agent_git_sha,
        agent_build_time: agent.agent_build_time,
        agent_commit_count: agent.agent_commit_count,
        created_at: agent.created_at,
        last_seen_at: agent.last_seen_at,
        default_backup_paths: agent.default_backup_paths,
        default_exclude_patterns: agent.default_exclude_patterns,
        default_include_patterns: agent.default_include_patterns,
        default_pre_backup_commands: agent.default_pre_backup_commands.0,
        default_post_backup_commands: agent.default_post_backup_commands.0,
        default_file_change_patterns_raw: agent.default_file_change_patterns_raw,
        is_connected,
        is_imported: agent.agent_token_hash == IMPORTED_TOKEN_HASH,
        is_hidden: agent.is_hidden,
        supports_restart,
        snapshot_tools,
        untested_borg: borg.as_ref().and_then(shared::borg::BorgStatus::untested),
        borg,
        borg_2,
        owner_id: agent.owner_id,
        visibility: agent.visibility,
        restart_unavailable_reason,
        last_ssh_user: agent.last_ssh_user,
        machine_id: agent.machine_id,
        power: shared::responses::AgentPowerSettingsResponse {
            wake: shared::responses::HostWakeSettingsResponse {
                wake_enabled: agent.wake_enabled,
                wake_mac_address: agent.wake_mac_address,
                wake_broadcast_address: agent.wake_broadcast_address,
                wake_timeout_seconds: agent.wake_timeout_seconds,
                shutdown_after_backup: agent.shutdown_after_backup,
            },
            start_agent_enabled: agent.start_agent_enabled,
            stop_agent_after_backup: agent.stop_agent_after_backup,
            ssh_host: agent.ssh_host,
            ssh_port: agent.ssh_port,
            agent_service_name: agent.agent_service_name,
        },
        host_policy: agent.host_policy.map(|policy| policy.0),
    }
}

/// Strips the Wake-on-LAN MAC/broadcast address from a response destined for
/// a viewer who isn't an operator/admin - like `RepoWithStatsResponse.quota`,
/// these enable remotely powering the host on and shouldn't be embedded for
/// anyone who can merely see the agent.
fn redact_wake_secrets(response: &mut AgentResponse) {
    response.power.wake.wake_mac_address = None;
    response.power.wake.wake_broadcast_address = None;
}

#[utoipa::path(
    post,
    path = "/api/agents",
    tag = "Agents",
    operation_id = "createAgent",
    request_body = CreateAgentRequest,
    responses(
        (status = 201, description = "Agent registered", body = CreateAgentResponse),
        (status = 400, description = "Validation error"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden"),
    )
)]
/// Register a new agent. Needs the **Create Agent** role capability; the
/// caller becomes the agent's owner.
///
/// # Errors
///
/// Returns [`ApiError::Forbidden`] without the role capability, or another
/// error if the underlying operation fails.
pub async fn create_agent(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiJson(req): ApiJson<CreateAgentRequest>,
) -> Result<(StatusCode, Json<CreateAgentResponse>), ApiError> {
    let effective = principal::effective_permissions(&state.pool, auth.principal()).await?;
    if !effective.can_create_agent && !principal::administers_repos(auth.principal(), &effective) {
        return Err(ApiError::Forbidden(
            "creating agents requires the create agent permission".to_owned(),
        ));
    }
    register_agent(&state, &auth, &req).await
}

/// Stores the agent `req` describes, owned by `owner`, and hands out its
/// token, which is not stored and cannot be read again.
async fn register_agent(
    state: &AppState,
    owner: &AuthUser,
    req: &CreateAgentRequest,
) -> Result<(StatusCode, Json<CreateAgentResponse>), ApiError> {
    helpers::validate_non_empty(&req.hostname, "hostname")?;
    helpers::validate_max_len(&req.hostname, "hostname", MaxLen::Hostname)?;
    helpers::validate_opt_max_len(req.display_name.as_deref(), "display_name", MaxLen::Name)?;
    helpers::validate_opt_max_len(req.domain.as_deref(), "domain", MaxLen::Hostname)?;

    let token_hex = helpers::generate_random_hex(32);

    let token_hash = bcrypt::hash(&token_hex, bcrypt::DEFAULT_COST)?;

    let agent = db::insert_agent(
        &state.pool,
        &req.hostname,
        req.display_name.as_deref(),
        &token_hash,
        Some(owner.user_id),
        req.domain.as_deref(),
    )
    .await?;

    Ok((
        StatusCode::CREATED,
        Json(CreateAgentResponse {
            agent: build_agent_response(state, agent).await,
            token: token_hex,
        }),
    ))
}

/// Query parameters for listing agents.
#[derive(Debug, Deserialize)]
pub struct ListAgentsQuery {
    /// Whether to include hidden agents in the response.
    #[serde(default)]
    pub include_hidden: bool,
}

#[utoipa::path(
    get,
    path = "/api/agents",
    tag = "Agents",
    operation_id = "listAgents",
    responses(
        (status = 200, description = "List of agents", body = Vec<AgentResponse>),
        (status = 401, description = "Unauthorized"),
    )
)]
/// List all agents.
///
/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn list_agents(
    State(state): State<AppState>,
    auth: AuthUser,
    Query(query): Query<ListAgentsQuery>,
) -> Result<Json<Vec<AgentResponse>>, ApiError> {
    let effective =
        crate::api::principal::effective_permissions(&state.pool, auth.principal()).await?;
    let is_admin = crate::api::principal::administers_repos(auth.principal(), &effective);
    let can_view_wake_secrets =
        crate::api::principal::reads_every_repo(auth.principal(), &effective);
    let include_hidden = query.include_hidden && is_admin;
    let agents = db::list_agents(&state.pool, include_hidden).await?;
    let visible = visible_agents(&state.pool, auth.principal()).await?;
    let mut responses = Vec::with_capacity(agents.len());
    for a in agents {
        if !visible.allows(a.id) {
            continue;
        }
        let mut response = build_agent_response(&state, a).await;
        if !can_view_wake_secrets {
            redact_wake_secrets(&mut response);
        }
        responses.push(response);
    }
    Ok(Json(responses))
}

#[utoipa::path(
    get,
    path = "/api/agents/{hostname}",
    tag = "Agents",
    operation_id = "getAgent",
    params(
        ("hostname" = String, Path, description = "Agent hostname"),
        ("domain" = Option<String>, Query, description = "Required if the hostname is ambiguous"),
    ),
    responses(
        (status = 200, description = "Agent details", body = AgentResponse),
        (status = 401, description = "Unauthorized"),
        (status = 404, description = "Not found"),
        (status = 409, description = "Hostname is ambiguous; specify a domain"),
    )
)]
/// Get an agent by hostname.
///
/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn get_agent(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(hostname): Path<String>,
    Query(query): Query<DomainQuery>,
) -> Result<Json<AgentResponse>, ApiError> {
    let agent = get_visible_agent(&state.pool, &auth, &hostname, query.domain.as_deref()).await?;
    let mut response = build_agent_response(&state, agent).await;
    let effective =
        crate::api::principal::effective_permissions(&state.pool, auth.principal()).await?;
    if !crate::api::principal::reads_every_repo(auth.principal(), &effective) {
        redact_wake_secrets(&mut response);
    }
    Ok(Json(response))
}

#[utoipa::path(
    put,
    path = "/api/agents/{hostname}",
    tag = "Agents",
    operation_id = "updateAgent",
    params(
        ("hostname" = String, Path, description = "Agent hostname"),
        ("domain" = Option<String>, Query, description = "Required if the hostname is ambiguous"),
    ),
    request_body = UpdateAgentRequest,
    responses(
        (status = 200, description = "Updated agent", body = AgentResponse),
        (status = 401, description = "Unauthorized"),
        (status = 404, description = "Not found"),
        (status = 409, description = "Hostname is ambiguous; specify a domain"),
    )
)]
/// Update an agent. Defaults that are left out of the request keep their value.
///
/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn update_agent(
    State(state): State<AppState>,
    RequireAdmin(_admin): RequireAdmin,
    Path(hostname): Path<String>,
    Query(query): Query<DomainQuery>,
    ApiJson(req): ApiJson<UpdateAgentRequest>,
) -> Result<Json<AgentResponse>, ApiError> {
    validate_update_agent_lengths(&req)?;
    let existing =
        db::get_agent_by_hostname(&state.pool, &hostname, query.domain.as_deref()).await?;
    for commands in [
        &req.default_pre_backup_commands,
        &req.default_post_backup_commands,
    ]
    .into_iter()
    .flatten()
    {
        super::schedules::validate_hook_commands(commands)?;
    }
    let new_hostname = req.hostname.as_deref().unwrap_or(&hostname);
    let agent = db::update_agent(
        &state.pool,
        existing.id,
        new_hostname,
        db::AgentDefaults {
            display_name: req.display_name.as_deref(),
            domain: req.domain.as_deref(),
            default_backup_paths: req
                .default_backup_paths
                .as_deref()
                .unwrap_or(&existing.default_backup_paths),
            default_exclude_patterns: req
                .default_exclude_patterns
                .as_deref()
                .unwrap_or(&existing.default_exclude_patterns),
            default_include_patterns: req
                .default_include_patterns
                .as_deref()
                .unwrap_or(&existing.default_include_patterns),
            default_pre_backup_commands: req
                .default_pre_backup_commands
                .as_deref()
                .unwrap_or(&existing.default_pre_backup_commands),
            default_post_backup_commands: req
                .default_post_backup_commands
                .as_deref()
                .unwrap_or(&existing.default_post_backup_commands),
            default_file_change_patterns_raw: req
                .default_file_change_patterns_raw
                .as_deref()
                .unwrap_or(&existing.default_file_change_patterns_raw),
        },
    )
    .await?;
    config_assembler::push_config_to_agent(&state, agent.id).await;
    Ok(Json(build_agent_response(&state, agent).await))
}

#[utoipa::path(
    put,
    path = "/api/agents/{hostname}/process",
    tag = "Agents",
    operation_id = "updateAgentProcess",
    params(
        ("hostname" = String, Path, description = "Agent hostname"),
        ("domain" = Option<String>, Query, description = "Required if the hostname is ambiguous"),
    ),
    request_body = UpdateAgentProcessRequest,
    responses(
        (status = 200, description = "Updated agent", body = AgentResponse),
        (status = 400, description = "Validation error"),
        (status = 401, description = "Unauthorized"),
        (status = 404, description = "Not found"),
        (status = 409, description = "Hostname is ambiguous; specify a domain, or the SSH host \
            the settings log in to is not pinned or presents another key than the pinned one \
            (the body's `host_key` is the key it presents)"),
    )
)]
/// Update how an agent's process is started and stopped around a backup, and
/// the SSH destination its machine is shut down through.
///
/// When the settings have the server log in to the SSH destination (starting
/// the agent, or shutting its machine down), the destination's host key is
/// checked first, since those steps run in the background where nobody can
/// confirm it: a host that answers with an unpinned or changed key refuses
/// the save, and nothing is written.
///
/// # Errors
///
/// Returns an error if:
/// - [`ApiError::BadRequest`]: the request is invalid
/// - [`ApiError::NotFound`]: the agent does not exist
/// - [`ApiError::HostKeyRefused`]: the SSH destination's key is not pinned,
///   or it presents another one
pub async fn update_agent_process(
    State(state): State<AppState>,
    RequireAdmin(_admin): RequireAdmin,
    Path(hostname): Path<String>,
    Query(query): Query<DomainQuery>,
    ApiJson(req): ApiJson<UpdateAgentProcessRequest>,
) -> Result<Json<AgentResponse>, ApiError> {
    helpers::validate_opt_max_len(req.ssh_host.as_deref(), "ssh_host", MaxLen::Hostname)?;
    helpers::validate_max_len(&req.agent_service_name, "agent_service_name", MaxLen::Name)?;
    if req.stop_agent_after_backup && !req.start_agent_enabled {
        return Err(ApiError::BadRequest(
            "stopping the agent after backup requires starting it to be enabled".to_owned(),
        ));
    }

    let existing =
        db::get_agent_by_hostname(&state.pool, &hostname, query.domain.as_deref()).await?;

    // Shutting the machine down goes over this same SSH destination
    // (teardown_agent_power), so a machine set to shut down after a backup
    // needs it just as much as starting the agent does.
    let needs_ssh = req.start_agent_enabled || existing.shutdown_after_backup;
    if needs_ssh && req.ssh_host.as_deref().is_none_or(str::is_empty) {
        return Err(ApiError::BadRequest(
            "an SSH host is required to start the agent process or to shut the host down after \
             backup"
                .to_owned(),
        ));
    }
    if req.start_agent_enabled && existing.last_ssh_user.is_none() {
        return Err(ApiError::BadRequest(
            "deploy the SSH key to this host (Deploy SSH key) before enabling start agent -- no \
             SSH user on record for it yet"
                .to_owned(),
        ));
    }
    if req.start_agent_enabled && req.agent_service_name.trim().is_empty() {
        return Err(ApiError::BadRequest(
            "a service name is required to start the agent process".to_owned(),
        ));
    }

    let ssh_port = req.ssh_port.unwrap_or(22);
    let port = u16::try_from(ssh_port)
        .map_err(|_| ApiError::BadRequest("ssh_port out of range".into()))?;

    // The power steps log in to this host in the background, where nobody can
    // confirm its key, so the admin saving them is asked for it now.
    if let Some(ssh_host) = req.ssh_host.as_deref().filter(|_| needs_ssh) {
        ssh::host_keys::check_presents_pinned(ssh_host, port).await?;
    }

    let agent = db::update_agent_process(
        &state.pool,
        existing.id,
        db::AgentProcessPatch {
            start_agent_enabled: req.start_agent_enabled,
            stop_agent_after_backup: req.stop_agent_after_backup,
            ssh_host: req.ssh_host.as_deref(),
            ssh_port,
            agent_service_name: &req.agent_service_name,
        },
    )
    .await?;
    Ok(Json(build_agent_response(&state, agent).await))
}

#[utoipa::path(
    delete,
    path = "/api/agents/{hostname}",
    tag = "Agents",
    operation_id = "deleteAgent",
    params(
        ("hostname" = String, Path, description = "Agent hostname"),
        ("domain" = Option<String>, Query, description = "Required if the hostname is ambiguous"),
    ),
    responses(
        (status = 204, description = "Deleted"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden"),
        (status = 404, description = "Not found"),
        (status = 409, description = "Hostname is ambiguous; specify a domain"),
    )
)]
/// Delete an agent. Needs the **Delete Agent** role capability, or **Delete
/// Own Agent** for one the caller created.
///
/// # Errors
///
/// Returns [`ApiError::Forbidden`] without the role capability,
/// [`ApiError::NotFound`] for an agent the caller cannot see, or another
/// error if the underlying operation fails.
pub async fn delete_agent(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(hostname): Path<String>,
    Query(query): Query<DomainQuery>,
) -> Result<StatusCode, ApiError> {
    let effective = principal::effective_permissions(&state.pool, auth.principal()).await?;
    let may_delete_some = effective.can_delete_agent
        || effective.can_delete_own_agent
        || principal::administers_repos(auth.principal(), &effective);
    if !may_delete_some {
        return Err(delete_agent_forbidden());
    }
    let agent = db::get_agent_by_hostname(&state.pool, &hostname, query.domain.as_deref()).await?;
    require_may_delete(&state.pool, &auth, &effective, &agent).await?;
    remove_agent(&state, agent.id).await?;
    Ok(StatusCode::NO_CONTENT)
}

fn delete_agent_forbidden() -> ApiError {
    ApiError::Forbidden("deleting this agent requires the delete agent permission".to_owned())
}

/// Requires that the caller, whose role grants `effective`, may delete
/// `agent`: an admin any, a holder of **Delete Agent** any they can see, a
/// holder of **Delete Own Agent** one they created. A hidden agent is only
/// the admin's to delete, whoever created it. Deleting an agent stops its
/// backups to every repository, so an API token limited to some repositories
/// deletes only an agent that backs up to no other.
async fn require_may_delete(
    pool: &sqlx::PgPool,
    auth: &AuthUser,
    effective: &db::RoleRow,
    agent: &AgentRow,
) -> Result<(), ApiError> {
    if principal::administers_repos(auth.principal(), effective) {
        return Ok(());
    }
    let owned = agent.owner_id == Some(auth.user_id) && !agent.is_hidden;
    if !(owned && effective.can_delete_own_agent) {
        require_visible_agent(pool, auth, agent).await?;
        if !effective.can_delete_agent {
            return Err(delete_agent_forbidden());
        }
    }
    let Some(token) = auth.principal().token else {
        return Ok(());
    };
    let repos = db::list_repos_for_agent_public(pool, agent.id).await?;
    if repos.iter().all(|repo| token.reaches_repo(repo.id)) {
        Ok(())
    } else {
        Err(ApiError::Forbidden(
            "this agent backs up to a repository the API token does not reach".to_owned(),
        ))
    }
}

/// Deletes an agent and ends what still runs for it.
async fn remove_agent(state: &AppState, agent_id: i64) -> Result<(), ApiError> {
    if let Ok(tunnel) = db::get_tunnel_by_agent_id(&state.pool, agent_id).await {
        state.tunnel_manager.stop_tunnel(tunnel.id).await;
    }

    db::delete_agent(&state.pool, agent_id).await?;
    // After the delete, so a session that checks the agent's token from here
    // on finds no agent.
    state.registry.revoke(agent_id).await;
    state.ui_broadcast.clear_active_backups_of(agent_id);
    Ok(())
}

#[utoipa::path(
    post,
    path = "/api/agents/{hostname}/regenerate-token",
    tag = "Agents",
    operation_id = "regenerateAgentToken",
    params(
        ("hostname" = String, Path, description = "Agent hostname"),
        ("domain" = Option<String>, Query, description = "Required if the hostname is ambiguous"),
    ),
    responses(
        (status = 200, description = "New token issued", body = CreateAgentResponse),
        (status = 401, description = "Unauthorized"),
        (status = 404, description = "Not found"),
        (status = 409, description = "Hostname is ambiguous; specify a domain"),
    )
)]
/// Regenerate the agent token for an agent.
///
/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn regenerate_token(
    State(state): State<AppState>,
    RequireAdmin(admin): RequireAdmin,
    ip: ClientIp,
    Path(hostname): Path<String>,
    Query(query): Query<DomainQuery>,
) -> Result<Json<CreateAgentResponse>, ApiError> {
    let existing =
        db::get_agent_by_hostname(&state.pool, &hostname, query.domain.as_deref()).await?;
    let was_imported = existing.agent_token_hash == IMPORTED_TOKEN_HASH;

    let token_hex = helpers::generate_random_hex(32);

    let token_hash = bcrypt::hash(&token_hex, bcrypt::DEFAULT_COST)?;

    let agent = db::regenerate_agent_token(&state.pool, existing.id, &token_hash).await?;
    // After the new token is stored, so a session that checks the old one
    // from here on is refused; one already open, or still being checked, ends.
    state.registry.revoke(agent.id).await;

    if was_imported {
        db::mark_agent_reports_matched(&state.pool, agent.id).await?;
    }
    audit_trail::record(
        &state.pool,
        Actor::new(&admin, ip),
        Some(AuditTarget::Agent(agent.id)),
        AuditEvent::RegenerateAgentToken {
            hostname: agent.hostname.clone(),
            domain: agent.domain.clone(),
        },
    )
    .await;

    Ok(Json(CreateAgentResponse {
        agent: shared::responses::AgentResponse {
            is_connected: false,
            is_imported: false,
            supports_restart: false,
            restart_unavailable_reason: None,
            ..build_agent_response(&state, agent).await
        },
        token: token_hex,
    }))
}

#[utoipa::path(
    post,
    path = "/api/agents/{hostname}/restart",
    tag = "Agents",
    operation_id = "restartAgent",
    params(
        ("hostname" = String, Path, description = "Agent hostname"),
        ("domain" = Option<String>, Query, description = "Required if the hostname is ambiguous"),
    ),
    responses(
        (status = 202, description = "Restart accepted"),
        (status = 400, description = "Restart not supported"),
        (status = 401, description = "Unauthorized"),
        (status = 404, description = "Not found"),
        (status = 409, description = "Hostname is ambiguous; specify a domain"),
    )
)]
/// Send a restart command to the agent.
///
/// # Errors
///
/// Returns an error if:
/// - [`ApiError::BadRequest`]: the request is invalid
/// - [`ApiError::Internal`]: an internal error occurs
pub async fn restart_agent(
    State(state): State<AppState>,
    RequireAdmin(_admin): RequireAdmin,
    Path(hostname): Path<String>,
    Query(query): Query<DomainQuery>,
) -> Result<StatusCode, ApiError> {
    let agent = db::get_agent_by_hostname(&state.pool, &hostname, query.domain.as_deref()).await?;
    let (supports_restart, reason) = state.registry.restart_capability(agent.id).await;

    if !supports_restart {
        return Err(ApiError::BadRequest(
            reason.unwrap_or_else(|| "restart not supported".to_owned()),
        ));
    }

    state
        .registry
        .send_to(agent.id, ServerToAgent::RestartAgent)
        .await
        .map_err(ApiError::admin_action_failed("agent not connected"))?;

    Ok(StatusCode::ACCEPTED)
}

#[utoipa::path(
    post,
    path = "/api/agents/{hostname}/check-borg",
    tag = "Agents",
    operation_id = "checkAgentBorg",
    params(
        ("hostname" = String, Path, description = "Agent hostname"),
        ("domain" = Option<String>, Query, description = "Required if the hostname is ambiguous"),
    ),
    responses(
        (status = 202, description = "The agent was asked to look for borg again"),
        (status = 401, description = "Unauthorized"),
        (status = 404, description = "Not found"),
        (status = 409, description = "Hostname is ambiguous, or the agent is not connected"),
    )
)]
/// Ask the agent to look for borg again. It answers over its connection and
/// the new status shows on the agent once it has.
///
/// # Errors
///
/// Returns an error if:
/// - [`ApiError::NotFound`]: the agent does not exist
/// - [`ApiError::Conflict`]: the agent is not connected
pub async fn check_agent_borg(
    State(state): State<AppState>,
    RequireAdmin(_admin): RequireAdmin,
    Path(hostname): Path<String>,
    Query(query): Query<DomainQuery>,
) -> Result<StatusCode, ApiError> {
    let agent = db::get_agent_by_hostname(&state.pool, &hostname, query.domain.as_deref()).await?;
    state
        .registry
        .send_to(agent.id, ServerToAgent::CheckBorg)
        .await
        .map_err(|e| ApiError::Conflict(format!("agent not connected: {e}")))?;
    Ok(StatusCode::ACCEPTED)
}

#[utoipa::path(
    get,
    path = "/api/agents/{hostname}/hostname-patterns",
    tag = "Agents",
    operation_id = "listHostnamePatterns",
    params(
        ("hostname" = String, Path, description = "Agent hostname"),
        ("domain" = Option<String>, Query, description = "Required if the hostname is ambiguous"),
    ),
    responses(
        (status = 200, description = "List of patterns", body = Vec<HostnamePatternRow>),
        (status = 401, description = "Unauthorized"),
        (status = 404, description = "Not found"),
        (status = 409, description = "Hostname is ambiguous; specify a domain"),
    )
)]
/// List hostname patterns for an agent.
///
/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn list_hostname_patterns(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(hostname): Path<String>,
    Query(query): Query<DomainQuery>,
) -> Result<Json<Vec<HostnamePatternRow>>, ApiError> {
    let agent = get_visible_agent(&state.pool, &auth, &hostname, query.domain.as_deref()).await?;
    let patterns = db::patterns::list_patterns_for_agent(&state.pool, agent.id).await?;
    Ok(Json(patterns))
}

/// Request payload for adding a hostname pattern to an agent.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct AddPatternRequest {
    /// Glob pattern for matching archive hostnames.
    pub pattern: String,
}

#[utoipa::path(
    post,
    path = "/api/agents/{hostname}/hostname-patterns",
    tag = "Agents",
    operation_id = "addHostnamePattern",
    params(
        ("hostname" = String, Path, description = "Agent hostname"),
        ("domain" = Option<String>, Query, description = "Required if the hostname is ambiguous"),
    ),
    request_body = AddPatternRequest,
    responses(
        (status = 201, description = "Pattern created", body = HostnamePatternRow),
        (status = 401, description = "Unauthorized"),
        (status = 404, description = "Not found"),
        (status = 409, description = "Duplicate pattern, or hostname is ambiguous"),
    )
)]
/// Add a hostname pattern to an agent.
///
/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn add_hostname_pattern(
    State(state): State<AppState>,
    RequireAdmin(_admin): RequireAdmin,
    Path(hostname): Path<String>,
    Query(query): Query<DomainQuery>,
    ApiJson(req): ApiJson<AddPatternRequest>,
) -> Result<(StatusCode, Json<HostnamePatternRow>), ApiError> {
    helpers::validate_non_empty(&req.pattern, "pattern")?;
    helpers::validate_max_len(&req.pattern, "pattern", MaxLen::Name)?;
    let agent = db::get_agent_by_hostname(&state.pool, &hostname, query.domain.as_deref()).await?;
    let row = db::patterns::add_hostname_pattern(&state.pool, agent.id, &req.pattern).await?;
    Ok((StatusCode::CREATED, Json(row)))
}

#[utoipa::path(
    delete,
    path = "/api/agents/{hostname}/hostname-patterns/{pattern_id}",
    tag = "Agents",
    operation_id = "deleteHostnamePattern",
    params(
        ("hostname" = String, Path, description = "Agent hostname"),
        ("pattern_id" = i64, Path, description = "Pattern ID"),
        ("domain" = Option<String>, Query, description = "Required if the hostname is ambiguous"),
    ),
    responses(
        (status = 204, description = "Deleted"),
        (status = 401, description = "Unauthorized"),
        (status = 404, description = "Not found"),
        (status = 409, description = "Hostname is ambiguous; specify a domain"),
    )
)]
/// Delete a hostname pattern.
///
/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn delete_hostname_pattern(
    State(state): State<AppState>,
    RequireAdmin(_admin): RequireAdmin,
    Path((hostname, pattern_id)): Path<(String, i64)>,
    Query(query): Query<DomainQuery>,
) -> Result<StatusCode, ApiError> {
    db::get_agent_by_hostname(&state.pool, &hostname, query.domain.as_deref()).await?;
    db::patterns::delete_hostname_pattern(&state.pool, pattern_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Request payload for merging a placeholder agent into a real one.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct MergeAgentRequest {
    /// Optional hostname pattern to create on the target agent.
    pub create_pattern: Option<String>,
}

#[utoipa::path(
    post,
    path = "/api/agents/{hostname}/merge-from/{source_id}",
    tag = "Agents",
    operation_id = "mergeAgent",
    params(
        ("hostname" = String, Path, description = "Target agent hostname"),
        ("source_id" = i64, Path, description = "Source placeholder agent ID"),
        ("domain" = Option<String>, Query, description = "Required if the hostname is ambiguous"),
    ),
    request_body(content = Option<MergeAgentRequest>, content_type = "application/json"),
    responses(
        (status = 200, description = "Merge completed", body = MergeAgentResponse),
        (status = 400, description = "Source is not a placeholder"),
        (status = 401, description = "Unauthorized"),
        (status = 404, description = "Not found"),
        (status = 409, description = "Hostname is ambiguous; specify a domain"),
    )
)]
/// Merge a placeholder agent into this agent.
///
/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn merge_agent(
    State(state): State<AppState>,
    RequireAdmin(_admin): RequireAdmin,
    Path((hostname, source_id)): Path<(String, i64)>,
    Query(query): Query<DomainQuery>,
    ApiJson(req): ApiJson<MergeAgentRequest>,
) -> Result<Json<MergeAgentResponse>, ApiError> {
    helpers::validate_opt_max_len(
        req.create_pattern.as_deref(),
        "create_pattern",
        MaxLen::Name,
    )?;
    let target = db::get_agent_by_hostname(&state.pool, &hostname, query.domain.as_deref()).await?;
    db::merge_agent(&state.pool, source_id, target.id).await?;

    if let Some(pattern) = &req.create_pattern
        && !pattern.is_empty()
    {
        db::patterns::add_hostname_pattern(&state.pool, target.id, pattern).await?;
    }

    Ok(Json(MergeAgentResponse { merged: true }))
}

#[utoipa::path(
    put,
    path = "/api/agents/{hostname}/hide",
    tag = "Agents",
    operation_id = "hideAgent",
    params(
        ("hostname" = String, Path, description = "Agent hostname"),
        ("domain" = Option<String>, Query, description = "Required if the hostname is ambiguous"),
    ),
    responses(
        (status = 200, description = "Agent hidden"),
        (status = 401, description = "Unauthorized"),
        (status = 404, description = "Not found"),
        (status = 409, description = "Hostname is ambiguous; specify a domain"),
    )
)]
/// Hide an agent from all views.
///
/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn hide_agent(
    State(state): State<AppState>,
    RequireAdmin(_admin): RequireAdmin,
    Path(hostname): Path<String>,
    Query(query): Query<DomainQuery>,
) -> Result<Json<AgentResponse>, ApiError> {
    let existing =
        db::get_agent_by_hostname(&state.pool, &hostname, query.domain.as_deref()).await?;
    let a = db::set_agent_hidden(&state.pool, existing.id, true).await?;
    Ok(Json(build_agent_response(&state, a).await))
}

#[utoipa::path(
    put,
    path = "/api/agents/{hostname}/unhide",
    tag = "Agents",
    operation_id = "unhideAgent",
    params(
        ("hostname" = String, Path, description = "Agent hostname"),
        ("domain" = Option<String>, Query, description = "Required if the hostname is ambiguous"),
    ),
    responses(
        (status = 200, description = "Agent unhidden"),
        (status = 401, description = "Unauthorized"),
        (status = 404, description = "Not found"),
        (status = 409, description = "Hostname is ambiguous; specify a domain"),
    )
)]
/// Unhide a previously hidden agent.
///
/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn unhide_agent(
    State(state): State<AppState>,
    RequireAdmin(_admin): RequireAdmin,
    Path(hostname): Path<String>,
    Query(query): Query<DomainQuery>,
) -> Result<Json<AgentResponse>, ApiError> {
    let existing =
        db::get_agent_by_hostname(&state.pool, &hostname, query.domain.as_deref()).await?;
    let a = db::set_agent_hidden(&state.pool, existing.id, false).await?;
    Ok(Json(build_agent_response(&state, a).await))
}

#[utoipa::path(
    post,
    path = "/api/agents/{hostname}/delete-archives",
    tag = "Agents",
    operation_id = "deleteAgentArchives",
    params(
        ("hostname" = String, Path, description = "Agent hostname"),
        ("domain" = Option<String>, Query, description = "Required if the hostname is ambiguous"),
    ),
    responses(
        (status = 200, description = "Archives deleted", body = DeleteAgentArchivesResponse),
        (status = 401, description = "Unauthorized"),
        (status = 404, description = "Not found"),
        (status = 409, description = "Hostname is ambiguous; specify a domain"),
        (status = 503, description = "Agent offline"),
    )
)]
/// Delete all borg archives belonging to this agent and remove the agent.
///
/// The archives are the agent's own and those of imported placeholders one
/// of its hostname aliases matches, never those of another registered agent.
///
/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn delete_agent_archives(
    State(state): State<AppState>,
    RequireAdmin(admin): RequireAdmin,
    ip: ClientIp,
    Path(hostname): Path<String>,
    Query(query): Query<DomainQuery>,
) -> Result<Json<DeleteAgentArchivesResponse>, ApiError> {
    let agent = db::get_agent_by_hostname(&state.pool, &hostname, query.domain.as_deref()).await?;
    // Carried on when the caller goes away, so every archive that was deleted
    // is also recorded.
    let (done, removal) = oneshot::channel();
    state
        .background_task_tracker
        .clone()
        .spawn_tracked(async move {
            done.send(remove_agent_and_archives(&state, &agent, Actor::new(&admin, ip)).await)
        });
    removal
        .await
        .map_err(|_| ApiError::Internal("the deletion ended unexpectedly".to_owned()))?
        .map(Json)
}

/// Deletes `agent`'s archives, one repository after the other, and then the
/// agent, unless some archives could not be deleted.
async fn remove_agent_and_archives(
    state: &AppState,
    agent: &AgentRow,
    actor: Actor<'_>,
) -> Result<DeleteAgentArchivesResponse, ApiError> {
    let archives_by_repo = db::get_archives_for_agent_with_patterns(&state.pool, agent.id).await?;

    let mut total_deleted: u32 = 0;
    let mut errors: Vec<String> = Vec::new();
    for (repo_id, mut archive_names) in archives_by_repo {
        archive_names.sort_unstable();
        archive_names.dedup();
        let outcome = delete_archives_in_repo(state, repo_id, archive_names, actor).await?;
        total_deleted = total_deleted.saturating_add(outcome.deleted);
        errors.extend(outcome.error);
    }

    if errors.is_empty() {
        remove_agent(state, agent.id).await?;
    }

    Ok(DeleteAgentArchivesResponse {
        success: errors.is_empty(),
        total_deleted,
        errors,
    })
}

/// How deleting an agent's archives from one repository went.
struct RepoDeletion {
    deleted: u32,
    error: Option<String>,
}

impl RepoDeletion {
    fn skipped(error: String) -> Self {
        Self {
            deleted: 0,
            error: Some(error),
        }
    }
}

/// Has a connected agent delete `archive_names` from `repo_id`, while nothing
/// else works on the repository, and records each deletion as
/// `delete_archive` does.
///
/// Skips a repository something else is using rather than waiting for it, as
/// a backup can take hours, and an append-only one, where the agents' key
/// cannot delete: an archive there is deleted on the repository's page and
/// goes once its waiting time is over.
async fn delete_archives_in_repo(
    state: &AppState,
    repo_id: RepoId,
    archive_names: Vec<String>,
    actor: Actor<'_>,
) -> Result<RepoDeletion, ApiError> {
    let RepoId(id) = repo_id;
    let count = archive_names.len();
    let Some(_repo_guard) = state.repo_lock.try_acquire(id).await else {
        return Ok(RepoDeletion::skipped(format!(
            "repo {id} is busy with another operation -- skipped {count} archives, try again once \
             it has finished"
        )));
    };
    if db::append_only::is_repo_append_only(&state.pool, id).await? {
        return Ok(RepoDeletion::skipped(format!(
            "repo {id} is append-only -- skipped {count} archives, delete them on the \
             repository's Archives tab"
        )));
    }

    let targets = db::get_schedule_target_agents_for_repo(&state.pool, id).await?;
    let mut connected_agent_id = None;
    for t in &targets {
        if state.registry.is_connected(t.agent_id).await {
            connected_agent_id = Some(t.agent_id);
            break;
        }
    }
    let Some(connected_agent_id) = connected_agent_id else {
        return Ok(RepoDeletion::skipped(format!(
            "no connected agent for repo {id} -- skipped {count} archives"
        )));
    };

    let hostname = db::get_agent_by_id(&state.pool, connected_agent_id)
        .await?
        .hostname;
    let version = db::get_repo_borg_version(&state.pool, id).await?;
    let can_open =
        borg_2::agent_can_open(&state.registry, connected_agent_id, &hostname, version).await;
    if let Err(e) = can_open {
        return Ok(RepoDeletion::skipped(format!(
            "{e} -- skipped {count} archives"
        )));
    }

    let request_id = Uuid::new_v4().to_string();
    let (tx, rx) = oneshot::channel();
    state
        .pending_deletes
        .insert(request_id.clone(), connected_agent_id, tx)
        .await;
    let msg = ServerToAgent::DeleteArchives {
        request_id: request_id.clone(),
        repo_id,
        archive_names: archive_names.clone(),
    };
    if repo_jobs::send(&state.pool, &state.registry, connected_agent_id, msg)
        .await
        .is_err()
    {
        state.pending_deletes.remove(&request_id).await;
        return Ok(RepoDeletion::skipped(format!(
            "failed to send to agent for repo {id}"
        )));
    }

    let reply = tokio::time::timeout(ARCHIVE_DELETION_TIMEOUT, rx).await;
    let (confirmed, error) = match reply {
        Ok(Ok((true, deleted, _))) => (Some(deleted), None),
        Ok(Ok((false, deleted, why))) => {
            let why = why.unwrap_or_else(|| "unknown error".to_owned());
            (Some(deleted), Some(format!("repo {id}: {why}")))
        }
        Ok(Err(_)) => (None, Some(format!("repo {id}: response channel closed"))),
        Err(_) => {
            state.pending_deletes.remove(&request_id).await;
            (None, Some(format!("repo {id}: timed out")))
        }
    };
    record_deleted_archives(state, id, &archive_names, confirmed, actor).await;
    Ok(RepoDeletion {
        deleted: confirmed.unwrap_or(0),
        error,
    })
}

/// How long an agent has to delete an agent's archives from one repository.
const ARCHIVE_DELETION_TIMEOUT: Duration = Duration::from_mins(5);

/// Writes an audit log entry for each archive an agent deleted, and forgets
/// those it `confirmed` as gone. The agent deletes them in the order they
/// were sent and stops at the first that fails, so `confirmed` names how many
/// of the first ones are gone. Without an answer it may still be deleting
/// them, so all of them are recorded, as unconfirmed.
async fn record_deleted_archives(
    state: &AppState,
    repo_id: i64,
    archive_names: &[String],
    confirmed: Option<u32>,
    actor: Actor<'_>,
) {
    let gone = confirmed.map_or(0, |deleted| {
        usize::try_from(deleted).map_or(archive_names.len(), |n| n.min(archive_names.len()))
    });
    let (gone, left) = archive_names.split_at(gone);
    let unconfirmed = confirmed.is_none();
    for archive in if unconfirmed { left } else { gone } {
        audit_trail::record(
            &state.pool,
            actor,
            Some(AuditTarget::Repo(repo_id)),
            AuditEvent::DeleteArchive {
                archive: archive.clone(),
                forced: false,
                unconfirmed,
            },
        )
        .await;
    }
    if let Err(e) = db::delete_archive_records_by_names(&state.pool, repo_id, gone).await {
        tracing::error!(repo_id, error = %e, "failed to delete archive records");
    }
}

#[utoipa::path(
    post,
    path = "/api/agents/{hostname}/repos/{repo_id}/cancel-backup",
    tag = "Agents",
    operation_id = "cancelAgentBackup",
    params(
        ("hostname" = String, Path, description = "Agent hostname"),
        ("repo_id" = i64, Path, description = "Repository ID"),
        ("domain" = Option<String>, Query, description = "Required if the hostname is ambiguous"),
    ),
    responses(
        (status = 202, description = "Accepted"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden"),
        (status = 404, description = "Not found"),
        (status = 409, description = "Hostname is ambiguous; specify a domain"),
    )
)]
/// Cancel the backup currently in progress for a repository on an agent.
///
/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn cancel_agent_backup(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((hostname, repo_id)): Path<(String, i64)>,
    Query(query): Query<DomainQuery>,
) -> Result<StatusCode, ApiError> {
    check_repo_permission(&state.pool, &auth, repo_id, |p| p.can_modify_schedules).await?;
    let agent = db::get_agent_by_hostname(&state.pool, &hostname, query.domain.as_deref()).await?;

    if let Err(e) = stopped_backup::request_cancel(&state, agent.id, repo_id).await {
        tracing::warn!(
            hostname = %hostname,
            error = %e,
            "agent not connected for cancel_agent_backup"
        );
        stopped_backup::cancel(&state, agent.id, repo_id, stopped_backup::Announce::Always).await?;
    }

    Ok(StatusCode::ACCEPTED)
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};
    use sqlx::PgPool;

    use super::*;
    use crate::test_support::{audit_entries, build_test_state, insert_auth_user, make_admin};

    /// Registers an agent as someone with the admin role.
    async fn create_agent(
        State(state): State<AppState>,
        RequireAdmin(admin): RequireAdmin,
        ApiJson(req): ApiJson<CreateAgentRequest>,
    ) -> Result<(StatusCode, Json<CreateAgentResponse>), ApiError> {
        make_admin(&state.pool, admin.user_id).await;
        super::create_agent(State(state), admin, ApiJson(req)).await
    }

    /// Deletes an agent as someone with the admin role.
    async fn delete_agent(
        State(state): State<AppState>,
        RequireAdmin(admin): RequireAdmin,
        hostname: Path<String>,
        query: Query<DomainQuery>,
    ) -> Result<StatusCode, ApiError> {
        make_admin(&state.pool, admin.user_id).await;
        super::delete_agent(State(state), admin, hostname, query).await
    }

    /// Deletes an agent and its archives for a caller with no known address.
    async fn delete_agent_archives(
        state: State<AppState>,
        admin: RequireAdmin,
        hostname: Path<String>,
        query: Query<DomainQuery>,
    ) -> Result<Json<DeleteAgentArchivesResponse>, ApiError> {
        super::delete_agent_archives(state, admin, ClientIp::default(), hostname, query).await
    }

    fn update_request(body: &Value) -> UpdateAgentRequest {
        serde_json::from_value(body.clone()).unwrap()
    }

    fn over(max: MaxLen) -> String {
        "a".repeat(max.chars().saturating_add(1))
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_new_agents_token_is_returned_but_never_debug_printed(pool: PgPool) {
        let admin = insert_auth_user(&pool, "agent-admin").await;
        let req = serde_json::from_value(json!({ "hostname": "web-01" })).unwrap();

        let (_, Json(created)) = create_agent(
            State(build_test_state(pool, b"agents-token-test-key")),
            RequireAdmin(admin),
            ApiJson(req),
        )
        .await
        .unwrap();

        assert_eq!(created.token.len(), 64);
        let printed = format!("{created:?}");
        assert!(!printed.contains(&created.token));
        assert!(printed.contains("token: \"[REDACTED]\""));
    }

    #[test]
    fn agent_update_accepts_every_field_at_its_limit() {
        let at = |max: MaxLen| "a".repeat(max.chars());
        let req = update_request(&json!({
            "hostname": at(MaxLen::Hostname),
            "display_name": at(MaxLen::Name),
            "domain": at(MaxLen::Hostname),
            "default_backup_paths": [at(MaxLen::Path)],
            "default_exclude_patterns": [at(MaxLen::Path)],
            "default_include_patterns": [at(MaxLen::Path)],
            "default_file_change_patterns_raw": at(MaxLen::Text),
        }));
        assert!(validate_update_agent_lengths(&req).is_ok());
        assert!(validate_update_agent_lengths(&update_request(&json!({}))).is_ok());
    }

    #[test]
    fn agent_update_rejects_each_over_limit_field_by_name() {
        let cases = [
            (json!({ "hostname": over(MaxLen::Hostname) }), "hostname "),
            (
                json!({ "display_name": over(MaxLen::Name) }),
                "display_name ",
            ),
            (json!({ "domain": over(MaxLen::Hostname) }), "domain "),
            (
                json!({ "default_backup_paths": ["/etc", over(MaxLen::Path)] }),
                "default_backup_paths[1] ",
            ),
            (
                json!({ "default_backup_paths": ["C:/data", "C:/data/a.txt:stream"] }),
                "default_backup_paths[1] names an alternate data stream",
            ),
            (
                json!({ "default_exclude_patterns": [over(MaxLen::Path)] }),
                "default_exclude_patterns[0] ",
            ),
            (
                json!({ "default_include_patterns": ["/keep", over(MaxLen::Path)] }),
                "default_include_patterns[1] ",
            ),
            (
                json!({ "default_file_change_patterns_raw": over(MaxLen::Text) }),
                "default_file_change_patterns_raw ",
            ),
        ];
        for (body, field) in cases {
            let message =
                helpers::rejection_message(validate_update_agent_lengths(&update_request(&body)));
            assert!(message.starts_with(field), "{field}: {message}");
        }
    }

    #[test]
    fn wake_addresses_are_rejected_as_too_long_before_they_are_parsed() {
        let wake = |mac: &str, broadcast: &str| -> UpdateMachinePowerRequest {
            serde_json::from_value(json!({
                "wake_enabled": false,
                "wake_mac_address": mac,
                "wake_broadcast_address": broadcast,
                "shutdown_after_backup": false,
            }))
            .unwrap()
        };
        assert!(validate_host_wake(&wake("aa:bb:cc:dd:ee:ff", "192.168.1.255")).is_ok());

        let message = helpers::rejection_message(validate_host_wake(&wake(
            &over(MaxLen::Name),
            "192.168.1.255",
        )));
        assert!(message.starts_with("wake_mac_address "), "{message}");

        let message = helpers::rejection_message(validate_host_wake(&wake(
            "aa:bb:cc:dd:ee:ff",
            &over(MaxLen::Hostname),
        )));
        assert!(message.starts_with("wake_broadcast_address "), "{message}");
    }

    /// A deleted agent never reports the end of its backup, so its progress
    /// goes with it, whichever way it is deleted.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn deleting_an_agent_drops_its_active_backup(pool: PgPool) {
        let state = build_test_state(pool.clone(), b"agents-delete-test-key");
        let admin = insert_auth_user(&pool, "agent-deleter").await;
        for hostname in ["deleted-one", "deleted-two"] {
            let agent = db::insert_agent(&pool, hostname, None, "hash", None, None)
                .await
                .unwrap();
            state
                .ui_broadcast
                .set_active_backup(crate::ws::ui_broadcast::ActiveBackupSnapshot {
                    hostname: hostname.to_owned(),
                    agent_id: agent.id,
                    target_name: "shared-repo".to_owned(),
                    archive_name: None,
                    schedule_id: None,
                    repo_id: 1,
                    progress_line: None,
                    hook_lines: std::collections::VecDeque::new(),
                    started_at: agent.created_at,
                });
        }
        let query = || Query(DomainQuery { domain: None });

        delete_agent(
            State(state.clone()),
            RequireAdmin(admin.clone()),
            Path("deleted-one".to_owned()),
            query(),
        )
        .await
        .unwrap();
        let left: Vec<String> = state
            .ui_broadcast
            .current_active_backups()
            .into_iter()
            .map(|backup| backup.hostname)
            .collect();
        assert_eq!(left, ["deleted-two"]);

        let Json(deleted) = delete_agent_archives(
            State(state.clone()),
            RequireAdmin(admin),
            Path("deleted-two".to_owned()),
            query(),
        )
        .await
        .unwrap();
        assert!(deleted.success);
        assert!(state.ui_broadcast.current_active_backups().is_empty());
    }

    /// The defaults of `agent`, as its `GET` answer names them.
    fn defaults_of(agent: &AgentResponse) -> Value {
        json!({
            "default_backup_paths": agent.default_backup_paths,
            "default_exclude_patterns": agent.default_exclude_patterns,
            "default_include_patterns": agent.default_include_patterns,
            "default_pre_backup_commands": agent.default_pre_backup_commands,
            "default_post_backup_commands": agent.default_post_backup_commands,
            "default_file_change_patterns_raw": agent.default_file_change_patterns_raw,
        })
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn an_agent_update_keeps_the_defaults_it_leaves_out(pool: PgPool) {
        let state = build_test_state(pool.clone(), b"agents-update-test-key");
        let admin = insert_auth_user(&pool, "agent-editor").await;
        db::insert_agent(&pool, "files-host", None, "hash", None, None)
            .await
            .unwrap();
        let update = async |body: Value| {
            update_agent(
                State(state.clone()),
                RequireAdmin(admin.clone()),
                Path("files-host".to_owned()),
                Query(DomainQuery { domain: None }),
                ApiJson(update_request(&body)),
            )
            .await
            .map(|Json(agent)| agent)
        };
        let all = json!({
            "default_backup_paths": ["/home"],
            "default_exclude_patterns": ["/home/*/.cache"],
            "default_include_patterns": ["/home/*/.cache/keep"],
            "default_pre_backup_commands": [{ "command": "sync", "timeout_seconds": 30 }],
            "default_post_backup_commands": [{ "command": "date", "timeout_seconds": null }],
            "default_file_change_patterns_raw": "*.log ignore",
        });
        let set = update(all.clone()).await.unwrap();
        assert_eq!(defaults_of(&set), all);

        let renamed = update(json!({ "display_name": "Files" })).await.unwrap();
        assert_eq!(renamed.display_name.as_deref(), Some("Files"));
        assert_eq!(defaults_of(&renamed), all);

        let refused = update(json!({
            "default_post_backup_commands": [{ "command": "date", "timeout_seconds": 0 }],
        }))
        .await;
        assert!(matches!(refused, Err(ApiError::BadRequest(_))));

        let empty = json!({
            "default_backup_paths": [],
            "default_exclude_patterns": [],
            "default_include_patterns": [],
            "default_pre_backup_commands": [],
            "default_post_backup_commands": [],
            "default_file_change_patterns_raw": "",
        });
        let cleared = update(empty.clone()).await.unwrap();
        assert_eq!(defaults_of(&cleared), empty);
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn regenerating_an_agent_token_is_audited_without_the_token(pool: PgPool) {
        let state = build_test_state(pool.clone(), b"agents-audit-test-key");
        let admin = insert_auth_user(&pool, "agent-admin").await;
        let agent = db::insert_agent(&pool, "edge-proxy", None, "old-hash", None, Some("dc2"))
            .await
            .unwrap();

        let Json(response) = regenerate_token(
            State(state),
            RequireAdmin(admin),
            ClientIp::default(),
            Path("edge-proxy".to_owned()),
            Query(DomainQuery {
                domain: Some("dc2".to_owned()),
            }),
        )
        .await
        .unwrap();

        let entries = audit_entries(&pool).await;
        let [entry] = entries.as_slice() else {
            panic!("expected exactly one audit entry, got {entries:?}");
        };
        assert_eq!(
            entry.event,
            AuditEvent::RegenerateAgentToken {
                hostname: "edge-proxy".to_owned(),
                domain: Some("dc2".to_owned()),
            }
        );
        assert_eq!(entry.target_type.as_deref(), Some("agent"));
        assert_eq!(entry.target_id, Some(agent.id));
        assert!(
            !serde_json::to_string(&entries)
                .unwrap()
                .contains(&response.token),
            "the new agent token must never reach the audit log"
        );
    }

    /// A live connection for `agent_id`, registered as an agent that just
    /// checked its token would be, and the receiving end of its channel.
    async fn connect(
        state: &AppState,
        agent_id: i64,
    ) -> (
        crate::ws::registry::Registration,
        tokio::sync::mpsc::Receiver<ServerToAgent>,
    ) {
        let since = state.registry.revocation_epoch().await;
        let (tx, rx) = tokio::sync::mpsc::channel(4);
        let registration = state
            .registry
            .register_authenticated(agent_id, since, tx, false, None, None)
            .await
            .expect("not revoked");
        (registration, rx)
    }

    /// Asserts the connection `connect` made is gone: out of the registry,
    /// its channel closed, and told to end.
    async fn assert_disconnected(
        state: &AppState,
        agent_id: i64,
        (registration, mut rx): (
            crate::ws::registry::Registration,
            tokio::sync::mpsc::Receiver<ServerToAgent>,
        ),
    ) {
        assert!(!state.registry.is_connected(agent_id).await);
        assert!(registration.revoked.is_cancelled());
        assert!(rx.recv().await.is_none());
    }

    fn query(domain: Option<&str>) -> Query<DomainQuery> {
        Query(DomainQuery {
            domain: domain.map(str::to_owned),
        })
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn regenerating_an_agent_token_ends_its_live_connection(pool: PgPool) {
        let state = build_test_state(pool.clone(), b"agents-revoke-test-key");
        let admin = insert_auth_user(&pool, "agent-admin").await;
        let agent = db::insert_agent(&pool, "stolen-host", None, "old-hash", None, None)
            .await
            .unwrap();
        let connection = connect(&state, agent.id).await;

        let Json(_) = regenerate_token(
            State(state.clone()),
            RequireAdmin(admin),
            ClientIp::default(),
            Path("stolen-host".to_owned()),
            query(None),
        )
        .await
        .unwrap();

        assert_disconnected(&state, agent.id, connection).await;
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn deleting_an_agent_ends_its_live_connection(pool: PgPool) {
        let state = build_test_state(pool.clone(), b"agents-revoke-test-key");
        let admin = insert_auth_user(&pool, "agent-admin").await;
        let agent = db::insert_agent(&pool, "deleted-host", None, "hash", None, None)
            .await
            .unwrap();
        let connection = connect(&state, agent.id).await;

        let status = delete_agent(
            State(state.clone()),
            RequireAdmin(admin),
            Path("deleted-host".to_owned()),
            query(None),
        )
        .await
        .unwrap();

        assert_eq!(status, StatusCode::NO_CONTENT);
        assert_disconnected(&state, agent.id, connection).await;
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn deleting_an_agent_with_its_archives_ends_its_live_connection(pool: PgPool) {
        let state = build_test_state(pool.clone(), b"agents-revoke-test-key");
        let admin = insert_auth_user(&pool, "agent-admin").await;
        let agent = db::insert_agent(&pool, "archived-host", None, "hash", None, None)
            .await
            .unwrap();
        let connection = connect(&state, agent.id).await;

        let Json(response) = delete_agent_archives(
            State(state.clone()),
            RequireAdmin(admin),
            Path("archived-host".to_owned()),
            query(None),
        )
        .await
        .unwrap();

        assert!(response.success);
        assert_disconnected(&state, agent.id, connection).await;
    }

    /// The agent's connection ends between the capability check and the
    /// command: the admin is told so instead of a bare internal error.
    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires DATABASE_URL"]
    async fn a_restart_the_agent_never_receives_says_why(pool: PgPool) {
        let state = build_test_state(pool.clone(), b"restart-agent");
        let agent = db::insert_agent(&pool, "web-01", None, "hash", None, None)
            .await
            .unwrap();
        let (sender, receiver) = tokio::sync::mpsc::channel(1);
        drop(receiver);
        state
            .registry
            .register(agent.id, sender, true, None, None)
            .await;

        let result = restart_agent(
            State(state),
            RequireAdmin(insert_auth_user(&pool, "restarter").await),
            Path("web-01".to_owned()),
            Query(DomainQuery { domain: None }),
        )
        .await;

        assert!(
            matches!(result, Err(ApiError::AdminActionFailed(ref msg)) if msg.starts_with("agent not connected")),
            "{result:?}"
        );
    }
}
