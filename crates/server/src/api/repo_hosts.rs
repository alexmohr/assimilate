// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Repository hosts: the machines borg writes to.
//!
//! Everything that is a fact about the host rather than about one repository
//! on it is set here, once, for every repository on it: where it is reached
//! (hostname and port), the SSH host key it presents, and the dependencies
//! every backup written to it needs. How it is woken and whether it is always
//! online are its machine's settings, in [`super::machines`].
//!
//! Admin only throughout: a host's list of repositories names every
//! repository on it regardless of who may see which, and its wake settings
//! let whoever has them power the machine on.

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use serde::Deserialize;
use shared::{
    dependency_hosts::RepoHostDependenciesBody,
    provider::{HostProvider, ProviderPreset},
    repo_address::SshHost,
    responses::{RepoHostKeyResponse, RepoHostResponse, RepoOnHostResponse},
};
use tracing::info;

use super::{auth::RequireAdmin, helpers, machines::wake_settings_response};
use crate::{
    AppState, config_assembler,
    db::{
        self,
        machines::MachineRow,
        repo_hosts::{RepoHostRow, RepoOnHostRow},
    },
    error::{ApiError, ApiJson},
};

impl From<RepoOnHostRow> for RepoOnHostResponse {
    fn from(row: RepoOnHostRow) -> Self {
        Self {
            id: row.id,
            name: row.name,
            ssh_user: row.ssh_user,
            repo_path: row.repo_path,
            enabled: row.enabled,
        }
    }
}

fn host_response(
    host: RepoHostRow,
    machine: &MachineRow,
    repositories: Vec<RepoOnHostRow>,
) -> RepoHostResponse {
    RepoHostResponse {
        id: host.id,
        ssh_host: host.ssh_host,
        ssh_port: host.ssh_port,
        ssh_host_key: host.ssh_host_key,
        provider: host.provider,
        machine_id: host.machine_id,
        intermittent: machine.intermittent,
        power: wake_settings_response(machine, true),
        repositories: repositories
            .into_iter()
            .map(RepoOnHostResponse::from)
            .collect(),
    }
}

async fn load_host_response(
    state: &AppState,
    host: RepoHostRow,
) -> Result<RepoHostResponse, ApiError> {
    let repositories = db::repo_hosts::list_repos_on_host(&state.pool, host.id).await?;
    let machine = db::machines::get_machine(&state.pool, host.machine_id).await?;
    Ok(host_response(host, &machine, repositories))
}

/// Re-sends config to every agent that writes to a repository on this host,
/// so a new address or key reaches them without waiting for a reconnect.
async fn push_config_for_host(state: &AppState, repo_host_id: i64) -> Result<(), ApiError> {
    let targets =
        db::repo_hosts::list_target_agents_for_repo_host(&state.pool, repo_host_id).await?;
    for target in &targets {
        config_assembler::push_config_to_agent(state, target.agent_id).await;
    }
    state
        .ui_broadcast
        .send(shared::protocol::ServerToUi::DataChanged);
    Ok(())
}

pub(super) fn validate_port(ssh_port: i32) -> Result<u16, ApiError> {
    u16::try_from(ssh_port)
        .ok()
        .filter(|port| *port > 0)
        .ok_or_else(|| ApiError::BadRequest("ssh_port must be between 1 and 65535".into()))
}

#[utoipa::path(
    get,
    path = "/api/repo-hosts/providers",
    tag = "Repository hosts",
    operation_id = "listHostProviders",
    responses(
        (status = 200, description = "Provider presets", body = Vec<ProviderPreset>),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden"),
    )
)]
/// List the provider presets a new repository host can start from, each with
/// the defaults it fills in and locks (admin only).
pub fn list_host_providers(
    RequireAdmin(_admin): RequireAdmin,
) -> std::future::Ready<Json<Vec<ProviderPreset>>> {
    std::future::ready(Json(HostProvider::presets()))
}

#[utoipa::path(
    get,
    path = "/api/repo-hosts",
    tag = "Repository hosts",
    operation_id = "listRepoHosts",
    responses(
        (status = 200, description = "Repository hosts", body = Vec<RepoHostResponse>),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden"),
    )
)]
/// List every repository host with its repositories (admin only).
///
/// # Errors
///
/// Returns [`ApiError::Database`] if a query fails.
pub async fn list_repo_hosts(
    State(state): State<AppState>,
    RequireAdmin(_admin): RequireAdmin,
) -> Result<Json<Vec<RepoHostResponse>>, ApiError> {
    let hosts = db::repo_hosts::list_repo_hosts(&state.pool).await?;
    let mut repos_by_host = db::repo_hosts::list_repos_by_host(&state.pool).await?;
    let mut responses = Vec::with_capacity(hosts.len());
    for summary in hosts {
        let repositories = repos_by_host.remove(&summary.host.id).unwrap_or_default();
        let machine = db::machines::get_machine(&state.pool, summary.host.machine_id).await?;
        responses.push(host_response(summary.host, &machine, repositories));
    }
    Ok(Json(responses))
}

#[utoipa::path(
    get,
    path = "/api/repo-hosts/{repo_host_id}",
    tag = "Repository hosts",
    operation_id = "getRepoHost",
    params(("repo_host_id" = i64, Path, description = "Repository host ID")),
    responses(
        (status = 200, description = "Repository host", body = RepoHostResponse),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden"),
        (status = 404, description = "Not found"),
    )
)]
/// One repository host with its repositories (admin only).
///
/// # Errors
///
/// Returns [`ApiError::NotFound`] if the host does not exist.
pub async fn get_repo_host(
    State(state): State<AppState>,
    RequireAdmin(_admin): RequireAdmin,
    Path(repo_host_id): Path<i64>,
) -> Result<Json<RepoHostResponse>, ApiError> {
    let host = db::repo_hosts::get_repo_host(&state.pool, repo_host_id).await?;
    Ok(Json(load_host_response(&state, host).await?))
}

/// Request payload for changing where a repository host is reached and who
/// runs it.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct UpdateRepoHostRequest {
    /// Hostname or IP borg connects to. Unique across hosts.
    pub ssh_host: String,
    /// SSH port (1-65535).
    pub ssh_port: i32,
    /// The hosting service the host belongs to. Left out, it stays as it is.
    pub provider: Option<HostProvider>,
}

#[utoipa::path(
    put,
    path = "/api/repo-hosts/{repo_host_id}",
    tag = "Repository hosts",
    operation_id = "updateRepoHost",
    params(("repo_host_id" = i64, Path, description = "Repository host ID")),
    request_body = UpdateRepoHostRequest,
    responses(
        (status = 200, description = "Updated repository host", body = RepoHostResponse),
        (status = 400, description = "Validation error"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden"),
        (status = 404, description = "Not found"),
        (status = 409, description = "Another host already has this hostname, or a login of the \
                                     host is append-only while its provider changes"),
    )
)]
/// Change where a repository host is reached, and its provider (admin only).
///
/// Applies to every repository on the host: each is marked as relocated, so
/// its agents confirm the move before writing to it again. The pinned host key
/// is kept - a renamed machine presents the same key, and one that does not is
/// refused rather than trusted. A new provider moves nothing: the agents are
/// only told which borg the host runs.
///
/// # Errors
///
/// Returns [`ApiError::BadRequest`] for an empty hostname, one that is not a
/// host name or IP address, an invalid port, or a provider that does not fit
/// the port or the repositories on the host,
/// [`ApiError::Conflict`] if another host already has the hostname, or if the
/// provider changes while a login of the host is append-only, or
/// [`ApiError::NotFound`] if the host does not exist.
pub async fn update_repo_host(
    State(state): State<AppState>,
    RequireAdmin(_admin): RequireAdmin,
    Path(repo_host_id): Path<i64>,
    ApiJson(req): ApiJson<UpdateRepoHostRequest>,
) -> Result<Json<RepoHostResponse>, ApiError> {
    let ssh_host = req.ssh_host.trim();
    helpers::validate_non_empty(ssh_host, "ssh_host")?;
    helpers::validate_max_len(ssh_host, "ssh_host", helpers::MaxLen::Hostname)?;
    ssh_host.parse::<SshHost>()?;
    validate_port(req.ssh_port)?;

    let host = db::repo_hosts::update_repo_host(
        &state.pool,
        repo_host_id,
        ssh_host,
        req.ssh_port,
        req.provider,
    )
    .await?;
    move_append_only_logins(&state).await?;
    info!(
        repo_host_id,
        ssh_host = %host.ssh_host,
        ssh_port = host.ssh_port,
        provider = %host.provider,
        "repository host updated"
    );
    push_config_for_host(&state, repo_host_id).await?;
    Ok(Json(load_host_response(&state, host).await?))
}

/// The server remembers which logins are append-only by host name, so after a
/// rename it is brought in line with the database again.
async fn move_append_only_logins(state: &AppState) -> Result<(), ApiError> {
    crate::ssh::replace_append_only_logins(
        db::append_only::list_logins_with_hosts(&state.pool).await?,
    );
    Ok(())
}

#[utoipa::path(
    delete,
    path = "/api/repo-hosts/{repo_host_id}",
    tag = "Repository hosts",
    operation_id = "deleteRepoHost",
    params(("repo_host_id" = i64, Path, description = "Repository host ID")),
    responses(
        (status = 204, description = "Removed"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden"),
        (status = 404, description = "Not found"),
        (status = 409, description = "Repositories still use this host"),
    )
)]
/// Remove a repository host no repository uses any more (admin only).
///
/// # Errors
///
/// Returns [`ApiError::Conflict`] if a repository still uses the host, or
/// [`ApiError::NotFound`] if it does not exist.
pub async fn delete_repo_host(
    State(state): State<AppState>,
    RequireAdmin(_admin): RequireAdmin,
    Path(repo_host_id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    db::repo_hosts::delete_repo_host(&state.pool, repo_host_id).await?;
    // Its append-only login went with it; the logins the server remembers must
    // not outlive the rows they came from.
    crate::ssh::replace_append_only_logins(
        db::append_only::list_logins_with_hosts(&state.pool).await?,
    );
    state
        .ui_broadcast
        .send(shared::protocol::ServerToUi::DataChanged);
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    get,
    path = "/api/repo-hosts/{repo_host_id}/dependencies",
    tag = "Repository hosts",
    operation_id = "getRepoHostDependencies",
    params(("repo_host_id" = i64, Path, description = "Repository host ID")),
    responses(
        (status = 200, description = "Required dependencies", body = RepoHostDependenciesBody),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden"),
        (status = 404, description = "Not found"),
    )
)]
/// The dependency hosts every backup written to this repository host needs
/// (admin only).
///
/// # Errors
///
/// Returns [`ApiError::NotFound`] if the host does not exist.
pub async fn get_repo_host_dependencies(
    State(state): State<AppState>,
    RequireAdmin(_admin): RequireAdmin,
    Path(repo_host_id): Path<i64>,
) -> Result<Json<RepoHostDependenciesBody>, ApiError> {
    db::repo_hosts::get_repo_host(&state.pool, repo_host_id).await?;
    Ok(Json(RepoHostDependenciesBody {
        dependency_host_ids: db::dependency_hosts::list_repo_host_dependencies(
            &state.pool,
            repo_host_id,
        )
        .await?,
    }))
}

#[utoipa::path(
    put,
    path = "/api/repo-hosts/{repo_host_id}/dependencies",
    tag = "Repository hosts",
    operation_id = "updateRepoHostDependencies",
    params(("repo_host_id" = i64, Path, description = "Repository host ID")),
    request_body = RepoHostDependenciesBody,
    responses(
        (status = 200, description = "Required dependencies", body = RepoHostDependenciesBody),
        (status = 400, description = "Unknown dependency"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden"),
        (status = 404, description = "Not found"),
    )
)]
/// Replace the dependency hosts every backup written to this repository host
/// needs (admin only). Every schedule that writes to a repository on it
/// checks them before its agents run, as if it had set them itself.
///
/// # Errors
///
/// Returns [`ApiError::BadRequest`] for an unknown dependency, or
/// [`ApiError::NotFound`] if the host does not exist.
pub async fn update_repo_host_dependencies(
    State(state): State<AppState>,
    RequireAdmin(_admin): RequireAdmin,
    Path(repo_host_id): Path<i64>,
    ApiJson(req): ApiJson<RepoHostDependenciesBody>,
) -> Result<Json<RepoHostDependenciesBody>, ApiError> {
    db::repo_hosts::get_repo_host(&state.pool, repo_host_id).await?;
    db::dependency_hosts::replace_repo_host_dependencies(
        &state.pool,
        repo_host_id,
        &req.dependency_host_ids,
    )
    .await?;
    state
        .ui_broadcast
        .send(shared::protocol::ServerToUi::DataChanged);
    Ok(Json(RepoHostDependenciesBody {
        dependency_host_ids: db::dependency_hosts::list_repo_host_dependencies(
            &state.pool,
            repo_host_id,
        )
        .await?,
    }))
}

/// Request payload for accepting a scanned SSH host key.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct AcceptRepoHostKeyRequest {
    /// The SSH host key string (e.g. "ssh-ed25519 AAAA...").
    pub ssh_host_key: String,
}

#[utoipa::path(
    post,
    path = "/api/repo-hosts/{repo_host_id}/ssh-host-key/scan",
    tag = "Repository hosts",
    operation_id = "scanRepoHostKey",
    params(("repo_host_id" = i64, Path, description = "Repository host ID")),
    responses(
        (status = 200, description = "Scanned SSH host key", body = RepoHostKeyResponse),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden"),
        (status = 404, description = "Not found"),
        (status = 502, description = "SSH host key scan failed"),
    )
)]
/// Scan the key a repository host presents now, without pinning it (admin
/// only).
///
/// # Errors
///
/// Returns [`ApiError::NotFound`] if the host does not exist, or
/// [`ApiError::BadGateway`] if the scan fails.
pub async fn scan_repo_host_key(
    State(state): State<AppState>,
    RequireAdmin(_admin): RequireAdmin,
    Path(repo_host_id): Path<i64>,
) -> Result<Json<RepoHostKeyResponse>, ApiError> {
    let host = db::repo_hosts::get_repo_host(&state.pool, repo_host_id).await?;
    let ssh_host_key = crate::ssh::scan_host_key(&host.ssh_host, validate_port(host.ssh_port)?)
        .await
        .map_err(|e| ApiError::BadGateway(e.to_string()))?;
    Ok(Json(RepoHostKeyResponse { ssh_host_key }))
}

#[utoipa::path(
    post,
    path = "/api/repo-hosts/{repo_host_id}/ssh-host-key",
    tag = "Repository hosts",
    operation_id = "acceptRepoHostKey",
    params(("repo_host_id" = i64, Path, description = "Repository host ID")),
    request_body = AcceptRepoHostKeyRequest,
    responses(
        (status = 200, description = "SSH host key accepted", body = RepoHostKeyResponse),
        (status = 400, description = "Validation error"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden"),
        (status = 404, description = "Not found"),
    )
)]
/// Pin a scanned SSH host key for every repository on the host, and push the
/// new key to the agents that write to them (admin only). The key is stored
/// as `algorithm base64`, without its comment.
///
/// # Errors
///
/// Returns [`ApiError::BadRequest`] for an empty key, or one that is not a
/// single OpenSSH public key of a known algorithm, or
/// [`ApiError::NotFound`] if the host does not exist.
pub async fn accept_repo_host_key(
    State(state): State<AppState>,
    RequireAdmin(_admin): RequireAdmin,
    Path(repo_host_id): Path<i64>,
    ApiJson(req): ApiJson<AcceptRepoHostKeyRequest>,
) -> Result<Json<RepoHostKeyResponse>, ApiError> {
    let ssh_host_key = req.ssh_host_key.trim();
    helpers::validate_non_empty(ssh_host_key, "ssh_host_key")?;
    helpers::validate_max_len(ssh_host_key, "ssh_host_key", helpers::MaxLen::Text)?;
    let host_key = helpers::parse_host_key(ssh_host_key, "ssh_host_key")?;
    db::repo_hosts::update_repo_host_key(&state.pool, repo_host_id, host_key.as_str()).await?;
    // The server's own connections to the host (shutting it down, append-only
    // setup) trust the accepted key too.
    let host = db::repo_hosts::get_repo_host(&state.pool, repo_host_id).await?;
    // The database keeps every port in range, so this never refuses a host.
    let port = validate_port(host.ssh_port)?;
    super::ssh_host_keys::store_pin(&state.pool, &host.ssh_host, port, &host_key).await?;
    push_config_for_host(&state, repo_host_id).await?;
    info!(repo_host_id, "repository host SSH host key accepted");
    Ok(Json(RepoHostKeyResponse {
        ssh_host_key: host_key.to_string(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_port_must_fit_the_tcp_range() {
        assert!(validate_port(0).is_err());
        assert!(validate_port(-1).is_err());
        assert!(validate_port(65_536).is_err());
        assert_eq!(validate_port(22).unwrap(), 22);
        assert_eq!(validate_port(65_535).unwrap(), 65_535);
    }

    fn admin() -> RequireAdmin {
        RequireAdmin(super::super::auth::AuthUser {
            user_id: 1,
            username: "admin".to_owned(),
            session_id: None,
            token: None,
        })
    }

    /// State whose database is never reached: the requests below are refused
    /// before they touch it.
    fn unreachable_state() -> AppState {
        let pool = sqlx::PgPool::connect_lazy("postgres://localhost/nonexistent_test_db").unwrap();
        crate::test_support::build_test_state(pool, b"repo-host-validation")
    }

    #[tokio::test]
    async fn a_host_is_not_renamed_to_anything_but_a_host_name_or_ip_address() {
        for ssh_host in ["-oProxyCommand=touch /tmp/pwned", "user@host", "a b"] {
            let result = update_repo_host(
                State(unreachable_state()),
                admin(),
                Path(1),
                ApiJson(UpdateRepoHostRequest {
                    ssh_host: ssh_host.to_owned(),
                    ssh_port: 22,
                    provider: None,
                }),
            )
            .await;
            assert!(
                matches!(&result, Err(ApiError::BadRequest(m)) if m.starts_with("ssh_host ")),
                "{ssh_host:?}: {:?}",
                result.err()
            );
        }
    }

    #[tokio::test]
    async fn an_accepted_host_key_cannot_add_a_second_known_hosts_line() {
        let key = crate::ssh::host_keys::tests::key_line();
        let result = accept_repo_host_key(
            State(unreachable_state()),
            admin(),
            Path(1),
            ApiJson(AcceptRepoHostKeyRequest {
                ssh_host_key: format!("{key}\n@cert-authority * {key}"),
            }),
        )
        .await;
        assert!(
            matches!(&result, Err(ApiError::BadRequest(m)) if m.starts_with("ssh_host_key ")),
            "{:?}",
            result.err()
        );
    }

    #[tokio::test]
    async fn an_accepted_host_key_must_be_an_openssh_public_key() {
        let unknown =
            "foo@example.com \
             AAAAD2Zvb0BleGFtcGxlLmNvbQAAACB4eHh4eHh4eHh4eHh4eHh4eHh4eHh4eHh4eHh4eHh4eA==";
        for (ssh_host_key, rule) in [
            (
                "ssh-ed25519 AAAAACCEPTED",
                "ssh_host_key must be an OpenSSH public key",
            ),
            (unknown, "ssh_host_key uses an SSH key algorithm"),
        ] {
            let result = accept_repo_host_key(
                State(unreachable_state()),
                admin(),
                Path(1),
                ApiJson(AcceptRepoHostKeyRequest {
                    ssh_host_key: ssh_host_key.to_owned(),
                }),
            )
            .await;
            assert!(
                matches!(&result, Err(ApiError::BadRequest(m)) if m.starts_with(rule)),
                "{ssh_host_key:?}: {:?}",
                result.err()
            );
        }
    }

    #[tokio::test]
    async fn the_presets_list_every_provider_with_its_locked_defaults() {
        let Json(presets) = list_host_providers(admin()).await;

        let hetzner = presets
            .iter()
            .find(|p| p.provider == HostProvider::Hetzner)
            .unwrap();
        assert_eq!(hetzner.defaults.ssh_port, Some(23));
        assert_eq!(hetzner.defaults.base_path, Some("./backups"));
        assert_eq!(presets, HostProvider::presets());
    }

    /// A repository named `name` on `ssh_host`, added on a host of `provider`.
    async fn add_repo_for_provider(
        pool: &sqlx::PgPool,
        name: &str,
        ssh_host: &str,
        ssh_port: i32,
        provider: Option<HostProvider>,
    ) -> Result<db::RepoRow, ApiError> {
        db::insert_repo_for_provider(
            pool,
            &db::InsertRepoParams {
                name,
                repo_path: "backups/r",
                ssh_user: "u",
                ssh_host,
                ssh_port,
                passphrase_encrypted: b"encrypted",
                compression: "lz4",
                encryption: "repokey",
                owner_id: None,
                sync_schedule: None,
            },
            provider,
        )
        .await
    }

    async fn host_named(
        pool: &sqlx::PgPool,
        ssh_host: &str,
    ) -> Option<db::repo_hosts::RepoHostRow> {
        db::repo_hosts::find_repo_host_by_name(pool, ssh_host)
            .await
            .unwrap()
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn an_accepted_key_is_pinned_for_the_servers_own_connections_too(pool: sqlx::PgPool) {
        let host = "accept-pin.example";
        let repo = add_repo_for_provider(&pool, "pinned", host, 2201, None)
            .await
            .unwrap();
        let state = crate::test_support::build_test_state(pool.clone(), b"repo-host-accept-key");
        let key = crate::ssh::host_keys::tests::key_line();
        let scanned = format!(" {key} root@nas\n");

        let Json(accepted) = accept_repo_host_key(
            State(state),
            admin(),
            Path(repo.repo_host_id),
            ApiJson(AcceptRepoHostKeyRequest {
                ssh_host_key: scanned.clone(),
            }),
        )
        .await
        .unwrap();

        // The repository host and the pin both keep the key without its comment.
        assert_eq!(accepted.ssh_host_key, key);
        assert_eq!(crate::ssh::host_keys::pinned(host, 2201), Some(key.clone()));
        assert_eq!(
            db::ssh_host_keys::get_pin(&pool, host, 2201).await.unwrap(),
            Some(key)
        );
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn an_accepted_key_is_stored_for_the_host_without_its_comment(pool: sqlx::PgPool) {
        let host = "accept-normalised.example";
        let repo = add_repo_for_provider(&pool, "normalised", host, 22, None)
            .await
            .unwrap();
        let state = crate::test_support::build_test_state(pool.clone(), b"repo-host-normalise");
        let key = crate::ssh::host_keys::tests::key_line();
        let (algorithm, data) = key.split_once(' ').unwrap();

        let Json(accepted) = accept_repo_host_key(
            State(state),
            admin(),
            Path(repo.repo_host_id),
            ApiJson(AcceptRepoHostKeyRequest {
                ssh_host_key: format!("\t{algorithm}  {data}   backup@nas  \n"),
            }),
        )
        .await
        .unwrap();

        assert_eq!(accepted.ssh_host_key, key);
        let stored = host_named(&pool, host).await.unwrap().ssh_host_key;
        assert_eq!(stored, Some(key));
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_new_host_takes_the_requested_provider_and_refuses_another_later(pool: sqlx::PgPool) {
        let host = "u1.your-storagebox.de";
        add_repo_for_provider(&pool, "first", host, 23, Some(HostProvider::Hetzner))
            .await
            .unwrap();

        let created = host_named(&pool, host).await.unwrap();
        assert_eq!(created.provider, HostProvider::Hetzner);
        assert_eq!(created.ssh_port, 23);

        // Naming the same provider, or none, joins the host as it is.
        add_repo_for_provider(&pool, "same", host, 23, Some(HostProvider::Hetzner))
            .await
            .unwrap();
        add_repo_for_provider(&pool, "none", host, 23, None)
            .await
            .unwrap();

        let refused =
            add_repo_for_provider(&pool, "other", host, 23, Some(HostProvider::Generic)).await;
        assert!(
            matches!(refused, Err(ApiError::BadRequest(ref m)) if m.contains("hetzner")),
            "{refused:?}"
        );
    }

    /// Has an admin set the provider of the host `repo` is on.
    async fn set_provider(
        state: &AppState,
        repo: &db::RepoRow,
        ssh_port: i32,
        provider: Option<HostProvider>,
    ) -> Result<Json<RepoHostResponse>, ApiError> {
        let host = db::repo_hosts::get_repo_host(&state.pool, repo.repo_host_id).await?;
        update_repo_host(
            State(state.clone()),
            admin(),
            Path(repo.repo_host_id),
            ApiJson(UpdateRepoHostRequest {
                ssh_host: host.ssh_host,
                ssh_port,
                provider,
            }),
        )
        .await
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn the_provider_of_an_existing_host_can_be_set(pool: sqlx::PgPool) {
        let repo = add_repo_for_provider(&pool, "r", "u4.your-storagebox.de", 23, None)
            .await
            .unwrap();
        let state = crate::test_support::build_test_state(pool, b"repo-host-provider");

        let Json(changed) = set_provider(&state, &repo, 23, Some(HostProvider::Hetzner))
            .await
            .unwrap();
        assert_eq!(changed.provider, HostProvider::Hetzner);
        let now = db::get_repo_with_passphrase(&state.pool, repo.id)
            .await
            .unwrap();
        assert!(!now.relocation_pending, "the repositories did not move");

        // Left out, it stays, and a wrong choice can be corrected.
        let Json(kept) = set_provider(&state, &repo, 23, None).await.unwrap();
        assert_eq!(kept.provider, HostProvider::Hetzner);
        let Json(back) = set_provider(&state, &repo, 23, Some(HostProvider::Generic))
            .await
            .unwrap();
        assert_eq!(back.provider, HostProvider::Generic);
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_provider_that_does_not_fit_the_host_is_refused(pool: sqlx::PgPool) {
        let name = "u5.your-storagebox.de";
        let repo = add_repo_for_provider(&pool, "two", name, 23, None)
            .await
            .unwrap();
        let state = crate::test_support::build_test_state(pool, b"repo-host-misfit");

        let port = set_provider(&state, &repo, 22, Some(HostProvider::Hetzner)).await;
        assert!(
            matches!(port, Err(ApiError::BadRequest(ref m)) if m.contains("port 23")),
            "{:?}",
            port.err()
        );

        crate::test_support::make_borg_2(&state.pool, repo.id).await;
        let borg_2 = set_provider(&state, &repo, 23, Some(HostProvider::Hetzner)).await;
        assert!(
            matches!(borg_2, Err(ApiError::BadRequest(ref m)) if m.contains("such as two")),
            "{:?}",
            borg_2.err()
        );

        let host = host_named(&state.pool, name).await.unwrap();
        assert_eq!(host.provider, HostProvider::Generic);
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn the_provider_stays_while_a_login_is_append_only(pool: sqlx::PgPool) {
        let repo = add_repo_for_provider(&pool, "r", "u6.your-storagebox.de", 23, None)
            .await
            .unwrap();
        db::append_only::upsert_login(&pool, repo.repo_host_id, "u")
            .await
            .unwrap();
        let state = crate::test_support::build_test_state(pool, b"repo-host-append-only");

        let refused = set_provider(&state, &repo, 23, Some(HostProvider::Hetzner)).await;
        assert!(
            matches!(refused, Err(ApiError::Conflict(ref m)) if m.contains("append-only")),
            "{:?}",
            refused.err()
        );
        // The rest of the host can still be saved.
        let saved = set_provider(&state, &repo, 23, Some(HostProvider::Generic)).await;
        assert!(saved.is_ok(), "{:?}", saved.err());
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_provider_refuses_a_port_it_does_not_use(pool: sqlx::PgPool) {
        let host = "u2.your-storagebox.de";
        let refused =
            add_repo_for_provider(&pool, "r", host, 22, Some(HostProvider::Hetzner)).await;

        assert!(
            matches!(refused, Err(ApiError::BadRequest(ref m)) if m.contains("port 23")),
            "{refused:?}"
        );
        assert!(
            host_named(&pool, host).await.is_none(),
            "a refused host is not created"
        );

        let checked =
            db::repo_hosts::check_repo_host_provider(&pool, host, 22, Some(HostProvider::Hetzner))
                .await;
        assert!(
            matches!(checked, Err(ApiError::BadRequest(_))),
            "{checked:?}"
        );
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn checking_a_provider_writes_nothing(pool: sqlx::PgPool) {
        let host = "u3.your-storagebox.de";

        let provider =
            db::repo_hosts::check_repo_host_provider(&pool, host, 23, Some(HostProvider::Hetzner))
                .await
                .unwrap();

        assert_eq!(provider, HostProvider::Hetzner);
        assert!(host_named(&pool, host).await.is_none());

        // An unknown host with no provider asked for is generic.
        let plain = db::repo_hosts::check_repo_host_provider(&pool, "nas.lan", 22, None)
            .await
            .unwrap();
        assert_eq!(plain, HostProvider::Generic);

        // An existing host answers with its own provider.
        add_repo_for_provider(&pool, "r", host, 23, Some(HostProvider::Hetzner))
            .await
            .unwrap();
        let existing = db::repo_hosts::check_repo_host_provider(&pool, host, 23, None)
            .await
            .unwrap();
        assert_eq!(existing, HostProvider::Hetzner);
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn checking_a_provider_refuses_one_that_differs_from_the_hosts(pool: sqlx::PgPool) {
        let host = "u7.your-storagebox.de";
        add_repo_for_provider(&pool, "r", host, 23, Some(HostProvider::Hetzner))
            .await
            .unwrap();

        let refused =
            db::repo_hosts::check_repo_host_provider(&pool, host, 23, Some(HostProvider::Generic))
                .await;

        assert!(
            matches!(refused, Err(ApiError::BadRequest(ref m)) if m.contains("hetzner")),
            "{refused:?}"
        );
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_failed_insert_leaves_no_host_pinned_to_its_provider(pool: sqlx::PgPool) {
        add_repo_for_provider(&pool, "taken", "nas.lan", 22, None)
            .await
            .unwrap();
        let host = "u4.your-storagebox.de";

        // The repository name is already in use, so the insert fails after the
        // host would have been created.
        let failed =
            add_repo_for_provider(&pool, "taken", host, 23, Some(HostProvider::Hetzner)).await;
        assert!(failed.is_err(), "{failed:?}");
        assert!(host_named(&pool, host).await.is_none(), "no orphan host");

        // So the same hostname can be added again as another provider.
        add_repo_for_provider(&pool, "fresh", host, 23, Some(HostProvider::Hetzner))
            .await
            .unwrap();
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_hosts_provider_keeps_its_port_when_the_address_is_edited(pool: sqlx::PgPool) {
        add_repo_for_provider(
            &pool,
            "r",
            "u5.your-storagebox.de",
            23,
            Some(HostProvider::Hetzner),
        )
        .await
        .unwrap();
        let host = host_named(&pool, "u5.your-storagebox.de").await.unwrap();

        let moved =
            db::repo_hosts::update_repo_host_address(&pool, host.id, "u5.your-storagebox.de", 22)
                .await;
        assert!(matches!(moved, Err(ApiError::BadRequest(_))), "{moved:?}");

        let renamed =
            db::repo_hosts::update_repo_host_address(&pool, host.id, "u6.your-storagebox.de", 23)
                .await
                .unwrap();
        assert_eq!(renamed.provider, HostProvider::Hetzner);
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn existing_hosts_are_generic(pool: sqlx::PgPool) {
        let mut tx = pool.begin().await.unwrap();
        let id = db::repo_hosts::resolve_repo_host(&mut tx, "old.lan", 22)
            .await
            .unwrap();
        tx.commit().await.unwrap();

        let host = db::repo_hosts::get_repo_host(&pool, id).await.unwrap();
        assert_eq!(host.provider, HostProvider::Generic);
    }
}
