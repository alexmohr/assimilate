// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use serde::{Deserialize, Serialize};
use shared::{
    audit::AuditEvent,
    protocol::TunnelStatus,
    ssh_host_keys::{PinSshHostKeyRequest, SshHostKeyScan},
};

use super::{
    audit_trail::{self, Actor, AuditTarget, ClientIp},
    auth::RequireAdmin,
    helpers::{self, DomainQuery, MaxLen},
};
use crate::{
    AppState,
    db::{self, NewSshTunnel, SshTunnel, UpdateSshTunnel},
    error::{ApiError, ApiJson},
    ssh::host_keys,
};

/// Request payload for creating a new SSH tunnel.
#[derive(Debug, Deserialize)]
pub struct CreateTunnelRequest {
    /// ID of the agent to associate with the tunnel.
    pub agent_id: i64,
    /// SSH hostname or IP address.
    pub ssh_host: String,
    /// SSH user (defaults to "borg").
    #[serde(default = "super::helpers::default_ssh_user")]
    pub ssh_user: String,
    /// SSH port (defaults to 22).
    pub ssh_port: Option<i32>,
    /// Local tunnel port to forward.
    pub tunnel_port: i32,
    /// Whether the tunnel is enabled on creation.
    pub enabled: Option<bool>,
}

/// Request payload for updating an SSH tunnel configuration.
#[derive(Debug, Deserialize)]
pub struct UpdateTunnelRequest {
    /// New SSH hostname or IP.
    pub ssh_host: Option<String>,
    /// New SSH user.
    pub ssh_user: Option<String>,
    /// New SSH port.
    pub ssh_port: Option<i32>,
    /// New local tunnel port.
    pub tunnel_port: Option<i32>,
    /// Whether the tunnel should be enabled.
    pub enabled: Option<bool>,
}

/// SSH tunnel information with current connection status.
#[derive(Debug, Serialize)]
pub struct TunnelResponse {
    /// Tunnel configuration.
    #[serde(flatten)]
    pub tunnel: SshTunnel,
    /// Current tunnel connection status.
    pub status: TunnelStatus,
}

fn validate_port(port: i32, field: &str) -> Result<(), ApiError> {
    if port <= 0 || port > 65535 {
        return Err(ApiError::BadRequest(format!(
            "{field} must be between 1 and 65535"
        )));
    }
    Ok(())
}

fn validate_non_empty(value: &str, field: &str) -> Result<(), ApiError> {
    if value.trim().is_empty() {
        return Err(ApiError::BadRequest(format!("{field} must not be empty")));
    }
    Ok(())
}

/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn list_tunnels(
    State(state): State<AppState>,
    _admin: RequireAdmin,
) -> Result<Json<Vec<TunnelResponse>>, ApiError> {
    let tunnels = db::list_all_tunnels(&state.pool).await?;
    let statuses = state.tunnel_manager.all_statuses().await;
    let responses = tunnels
        .into_iter()
        .map(|tunnel| {
            let status = statuses
                .iter()
                .find(|(id, _)| *id == tunnel.id)
                .map_or(TunnelStatus::Disconnected, |(_, s)| s.clone());
            TunnelResponse { tunnel, status }
        })
        .collect();
    Ok(Json(responses))
}

/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn get_tunnel(
    State(state): State<AppState>,
    _admin: RequireAdmin,
    Path(id): Path<i64>,
) -> Result<Json<TunnelResponse>, ApiError> {
    let tunnel = db::get_tunnel_by_id(&state.pool, id).await?;
    let status = state
        .tunnel_manager
        .tunnel_status(id)
        .await
        .unwrap_or(TunnelStatus::Disconnected);
    Ok(Json(TunnelResponse { tunnel, status }))
}

/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn get_agent_tunnel(
    State(state): State<AppState>,
    _admin: RequireAdmin,
    Path(hostname): Path<String>,
    Query(query): Query<DomainQuery>,
) -> Result<Json<TunnelResponse>, ApiError> {
    let agent = db::get_agent_by_hostname(&state.pool, &hostname, query.domain.as_deref()).await?;
    let tunnel = db::get_tunnel_by_agent_id(&state.pool, agent.id).await?;
    let status = state
        .tunnel_manager
        .tunnel_status(tunnel.id)
        .await
        .unwrap_or(TunnelStatus::Disconnected);
    Ok(Json(TunnelResponse { tunnel, status }))
}

/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn create_tunnel(
    State(state): State<AppState>,
    _admin: RequireAdmin,
    ApiJson(req): ApiJson<CreateTunnelRequest>,
) -> Result<(StatusCode, Json<SshTunnel>), ApiError> {
    validate_non_empty(&req.ssh_host, "ssh_host")?;
    helpers::validate_max_len(&req.ssh_host, "ssh_host", MaxLen::Hostname)?;
    helpers::validate_max_len(&req.ssh_user, "ssh_user", MaxLen::Name)?;
    let ssh_port = req.ssh_port.unwrap_or(22);
    validate_port(ssh_port, "ssh_port")?;
    validate_port(req.tunnel_port, "tunnel_port")?;

    let tunnel = db::insert_tunnel(
        &state.pool,
        &NewSshTunnel {
            agent_id: req.agent_id,
            ssh_host: req.ssh_host,
            ssh_user: req.ssh_user,
            ssh_port: req.ssh_port,
            tunnel_port: req.tunnel_port,
            enabled: req.enabled,
            ssh_host_key: None,
        },
    )
    .await?;

    if tunnel.enabled {
        state.tunnel_manager.start_tunnel(tunnel.id).await;
    }

    Ok((StatusCode::CREATED, Json(tunnel)))
}

/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn update_tunnel(
    State(state): State<AppState>,
    _admin: RequireAdmin,
    Path(id): Path<i64>,
    ApiJson(req): ApiJson<UpdateTunnelRequest>,
) -> Result<Json<SshTunnel>, ApiError> {
    if let Some(ref host) = req.ssh_host {
        validate_non_empty(host, "ssh_host")?;
    }
    helpers::validate_opt_max_len(req.ssh_host.as_deref(), "ssh_host", MaxLen::Hostname)?;
    helpers::validate_opt_max_len(req.ssh_user.as_deref(), "ssh_user", MaxLen::Name)?;
    if let Some(port) = req.ssh_port {
        validate_port(port, "ssh_port")?;
    }
    if let Some(port) = req.tunnel_port {
        validate_port(port, "tunnel_port")?;
    }

    let tunnel = db::reconfigure_tunnel(
        &state.pool,
        id,
        &UpdateSshTunnel {
            ssh_host: req.ssh_host,
            ssh_user: req.ssh_user,
            ssh_port: req.ssh_port,
            tunnel_port: req.tunnel_port,
            enabled: req.enabled,
            ssh_host_key: None,
        },
    )
    .await?;

    restart_tunnel(&state, id, tunnel.enabled).await;

    Ok(Json(tunnel))
}

/// Stops the tunnel, and starts it again as it is configured now if it is
/// `enabled`.
async fn restart_tunnel(state: &AppState, id: i64, enabled: bool) {
    state.tunnel_manager.stop_tunnel(id).await;
    if enabled {
        state.tunnel_manager.start_tunnel(id).await;
    }
}

/// Connect to the tunnel's SSH host without logging in and report the key it
/// presents, with its fingerprint and the fingerprint of the key pinned for
/// the tunnel, for an admin to compare before accepting it. Nothing is
/// pinned. Recorded in the audit log.
///
/// # Errors
///
/// Returns [`ApiError::NotFound`] if the tunnel does not exist, and
/// [`ApiError::BadGateway`] when its host does not answer SSH.
pub async fn scan_tunnel_host_key(
    State(state): State<AppState>,
    RequireAdmin(admin): RequireAdmin,
    ip: ClientIp,
    Path(id): Path<i64>,
) -> Result<Json<SshHostKeyScan>, ApiError> {
    let tunnel = db::get_tunnel_by_id(&state.pool, id).await?;
    let ssh_port = super::repo_hosts::validate_port(tunnel.ssh_port)?;
    let scan = host_keys::scan_against(&tunnel.ssh_host, ssh_port, tunnel.ssh_host_key.as_deref())
        .await
        .map_err(|e| ApiError::BadGateway(e.to_string()))?;
    audit_trail::record(
        &state.pool,
        Actor::new(&admin, ip),
        Some(AuditTarget::Agent(tunnel.agent_id)),
        AuditEvent::ScanSshHostKey {
            ssh_host: scan.ssh_host.clone(),
            ssh_port: scan.ssh_port,
            fingerprint: scan.fingerprint.clone(),
        },
    )
    .await;
    Ok(Json(scan))
}

/// Pin the key an admin confirmed for the tunnel, replacing the one pinned
/// before, and reconnect the tunnel if it is enabled. The request names the
/// address the key was scanned at, so that a key is never pinned for an
/// address the tunnel was pointed at since. Recorded in the audit log with
/// the fingerprint it replaced.
///
/// # Errors
///
/// Returns [`ApiError::BadRequest`] for an invalid host, port or key,
/// [`ApiError::NotFound`] if the tunnel does not exist, and
/// [`ApiError::Conflict`] if it dials another address by now.
pub async fn accept_tunnel_host_key(
    State(state): State<AppState>,
    RequireAdmin(admin): RequireAdmin,
    ip: ClientIp,
    Path(id): Path<i64>,
    ApiJson(req): ApiJson<PinSshHostKeyRequest>,
) -> Result<Json<SshHostKeyScan>, ApiError> {
    let (host_key, pinned) = super::ssh_host_keys::requested_pin(&req)?;

    let previous = db::accept_tunnel_host_key(
        &state.pool,
        id,
        &pinned.ssh_host,
        pinned.ssh_port,
        host_key.as_str(),
    )
    .await?;
    tracing::info!(
        tunnel_id = id,
        fingerprint = %pinned.fingerprint,
        "tunnel SSH host key accepted"
    );
    audit_trail::record(
        &state.pool,
        Actor::new(&admin, ip),
        Some(AuditTarget::Agent(previous.agent_id)),
        AuditEvent::PinSshHostKey {
            ssh_host: pinned.ssh_host.clone(),
            ssh_port: pinned.ssh_port,
            fingerprint: pinned.fingerprint.clone(),
            previous_fingerprint: previous
                .ssh_host_key
                .as_deref()
                .and_then(host_keys::fingerprint_of),
        },
    )
    .await;
    restart_tunnel(&state, id, previous.enabled).await;

    Ok(Json(pinned))
}

/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn delete_tunnel(
    State(state): State<AppState>,
    _admin: RequireAdmin,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    state.tunnel_manager.stop_tunnel(id).await;
    db::delete_tunnel(&state.pool, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn enable_tunnel(
    State(state): State<AppState>,
    _admin: RequireAdmin,
    Path(id): Path<i64>,
) -> Result<Json<SshTunnel>, ApiError> {
    let tunnel = db::update_tunnel(
        &state.pool,
        id,
        &UpdateSshTunnel {
            ssh_host: None,
            ssh_user: None,
            ssh_port: None,
            tunnel_port: None,
            enabled: Some(true),
            ssh_host_key: None,
        },
    )
    .await?;
    state.tunnel_manager.start_tunnel(id).await;
    Ok(Json(tunnel))
}

/// # Errors
///
/// Returns [`ApiError::BadRequest`] if the request is invalid.
pub async fn reconnect_tunnel(
    State(state): State<AppState>,
    _admin: RequireAdmin,
    Path(id): Path<i64>,
) -> Result<Json<TunnelResponse>, ApiError> {
    let tunnel = db::get_tunnel_by_id(&state.pool, id).await?;
    if !tunnel.enabled {
        return Err(ApiError::BadRequest(
            "cannot reconnect a disabled tunnel".to_string(),
        ));
    }
    state.tunnel_manager.stop_tunnel(id).await;
    state.tunnel_manager.start_tunnel(id).await;
    let status = state
        .tunnel_manager
        .tunnel_status(id)
        .await
        .unwrap_or(TunnelStatus::Disconnected);
    Ok(Json(TunnelResponse { tunnel, status }))
}

/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn disable_tunnel(
    State(state): State<AppState>,
    _admin: RequireAdmin,
    Path(id): Path<i64>,
) -> Result<Json<SshTunnel>, ApiError> {
    state.tunnel_manager.stop_tunnel(id).await;
    let tunnel = db::update_tunnel(
        &state.pool,
        id,
        &UpdateSshTunnel {
            ssh_host: None,
            ssh_user: None,
            ssh_port: None,
            tunnel_port: None,
            enabled: Some(false),
            ssh_host_key: None,
        },
    )
    .await?;
    Ok(Json(tunnel))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use shared::ssh_host_keys::HostKeyStanding;
    use sqlx::PgPool;

    use super::*;
    use crate::{
        ssh::host_keys::tests::key_line,
        test_support::{
            TEST_CLIENT_IP, TestSshKeyDir, assert_audited, audit_events, build_test_state,
            insert_auth_user, spawn_test_ssh_server,
        },
    };

    /// A tunnel to the local host on `ssh_port`, pinned to `ssh_host_key`.
    async fn insert_tunnel(
        pool: &PgPool,
        ssh_port: u16,
        enabled: bool,
        ssh_host_key: Option<String>,
    ) -> SshTunnel {
        let agent = db::insert_agent(pool, "tunnel-key-host", None, "hash", None, None)
            .await
            .unwrap();
        db::insert_tunnel(
            pool,
            &NewSshTunnel {
                agent_id: agent.id,
                ssh_host: "127.0.0.1".to_owned(),
                ssh_user: "borg".to_owned(),
                ssh_port: Some(i32::from(ssh_port)),
                tunnel_port: 18_080,
                enabled: Some(enabled),
                ssh_host_key,
            },
        )
        .await
        .unwrap()
    }

    async fn admin(pool: &PgPool) -> RequireAdmin {
        RequireAdmin(insert_auth_user(pool, "tunnel-admin").await)
    }

    async fn stored_key(pool: &PgPool, id: i64) -> Option<String> {
        db::get_tunnel_by_id(pool, id).await.unwrap().ssh_host_key
    }

    async fn accept(
        state: &AppState,
        admin: &RequireAdmin,
        id: i64,
        ssh_port: u16,
        host_key: &str,
    ) -> Result<Json<SshHostKeyScan>, ApiError> {
        accept_tunnel_host_key(
            State(state.clone()),
            RequireAdmin(admin.0.clone()),
            TEST_CLIENT_IP,
            Path(id),
            ApiJson(PinSshHostKeyRequest {
                ssh_host: "127.0.0.1".to_owned(),
                ssh_port: Some(ssh_port),
                host_key: host_key.to_owned(),
            }),
        )
        .await
    }

    async fn wait_for(state: &AppState, id: i64, wanted: impl Fn(&TunnelStatus) -> bool) {
        tokio::time::timeout(Duration::from_secs(10), async {
            while !state
                .tunnel_manager
                .tunnel_status(id)
                .await
                .is_some_and(|status| wanted(&status))
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the tunnel should reach the wanted status");
    }

    /// A reinstalled host: its tunnel fails on the old key, the scan shows
    /// both keys and pins nothing, and accepting the scanned key reconnects.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn accepting_the_scanned_key_brings_a_refused_tunnel_back(pool: PgPool) {
        let _key_dir = TestSshKeyDir::setup().await;
        let server = spawn_test_ssh_server().await;
        let old_key = key_line();
        let tunnel = insert_tunnel(&pool, server.port, true, Some(old_key.clone())).await;
        let target = Some(AuditTarget::Agent(tunnel.agent_id));
        let state = build_test_state(pool.clone(), b"tunnel-host-key-test");
        let admin = admin(&pool).await;

        state.tunnel_manager.start_tunnel(tunnel.id).await;
        wait_for(&state, tunnel.id, |status| {
            matches!(status, TunnelStatus::Error { .. })
        })
        .await;

        let Json(scan) = scan_tunnel_host_key(
            State(state.clone()),
            RequireAdmin(admin.0.clone()),
            TEST_CLIENT_IP,
            Path(tunnel.id),
        )
        .await
        .unwrap();
        assert_eq!(scan.standing(), HostKeyStanding::Changed);
        assert_eq!(scan.pinned_fingerprint, host_keys::fingerprint_of(&old_key));
        assert_eq!(stored_key(&pool, tunnel.id).await, Some(old_key));
        assert_audited(&pool, "scan_ssh_host_key", target).await;

        let Json(accepted) = accept(&state, &admin, tunnel.id, server.port, &scan.host_key)
            .await
            .unwrap();
        assert_eq!(accepted.standing(), HostKeyStanding::Pinned);
        assert_eq!(accepted.fingerprint, scan.fingerprint);
        assert_eq!(
            stored_key(&pool, tunnel.id).await,
            Some(scan.host_key.clone())
        );
        let entry = assert_audited(&pool, "pin_ssh_host_key", target).await;
        assert_eq!(
            entry.event,
            AuditEvent::PinSshHostKey {
                ssh_host: "127.0.0.1".to_owned(),
                ssh_port: server.port,
                fingerprint: scan.fingerprint,
                previous_fingerprint: scan.pinned_fingerprint,
            }
        );
        wait_for(&state, tunnel.id, |status| {
            matches!(status, TunnelStatus::Connected)
        })
        .await;

        state.tunnel_manager.stop_tunnel(tunnel.id).await;
        server.shutdown().await;
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_key_is_not_accepted_for_an_address_the_tunnel_left(pool: PgPool) {
        let pinned = key_line();
        let tunnel = insert_tunnel(&pool, 2222, false, Some(pinned.clone())).await;
        let state = build_test_state(pool.clone(), b"tunnel-host-key-test");
        let admin = admin(&pool).await;

        let moved = accept(&state, &admin, tunnel.id, 22, &key_line()).await;
        assert!(
            matches!(&moved, Err(ApiError::Conflict(m)) if m.contains("127.0.0.1:2222")),
            "{moved:?}"
        );
        let garbage = accept(&state, &admin, tunnel.id, 2222, "not a key").await;
        assert!(
            matches!(garbage, Err(ApiError::BadRequest(_))),
            "{garbage:?}"
        );
        let missing = accept(&state, &admin, i64::MAX, 2222, &key_line()).await;
        assert!(matches!(missing, Err(ApiError::NotFound(_))), "{missing:?}");

        assert_eq!(stored_key(&pool, tunnel.id).await, Some(pinned));
        assert_eq!(audit_events(&pool).await, []);
    }

    /// Accepting a key for a disabled tunnel leaves it disabled.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_disabled_tunnel_stays_down_when_its_key_is_accepted(pool: PgPool) {
        let tunnel = insert_tunnel(&pool, 2222, false, None).await;
        let state = build_test_state(pool.clone(), b"tunnel-host-key-test");
        let key = key_line();

        let Json(accepted) = accept(&state, &admin(&pool).await, tunnel.id, 2222, &key)
            .await
            .unwrap();

        assert_eq!(accepted.host_key, key);
        assert_eq!(stored_key(&pool, tunnel.id).await, Some(key));
        assert!(
            state
                .tunnel_manager
                .tunnel_status(tunnel.id)
                .await
                .is_none()
        );
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_host_that_does_not_answer_cannot_be_scanned(pool: PgPool) {
        let closed = {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            listener.local_addr().unwrap().port()
        };
        let tunnel = insert_tunnel(&pool, closed, false, None).await;
        let state = build_test_state(pool.clone(), b"tunnel-host-key-test");

        let result = scan_tunnel_host_key(
            State(state),
            admin(&pool).await,
            TEST_CLIENT_IP,
            Path(tunnel.id),
        )
        .await;

        assert!(matches!(result, Err(ApiError::BadGateway(_))), "{result:?}");
    }

    /// Saving another address forgets the pinned key; saving anything else,
    /// or the same address again as the form does, keeps it.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn only_a_new_address_forgets_the_pinned_key(pool: PgPool) {
        let key = key_line();
        let tunnel = insert_tunnel(&pool, 2222, false, Some(key.clone())).await;
        let state = build_test_state(pool.clone(), b"tunnel-host-key-test");
        let admin = admin(&pool).await;
        let update = async |ssh_host: &str, ssh_port: i32, tunnel_port: i32| {
            let Json(updated) = update_tunnel(
                State(state.clone()),
                RequireAdmin(admin.0.clone()),
                Path(tunnel.id),
                ApiJson(UpdateTunnelRequest {
                    ssh_host: Some(ssh_host.to_owned()),
                    ssh_user: None,
                    ssh_port: Some(ssh_port),
                    tunnel_port: Some(tunnel_port),
                    enabled: None,
                }),
            )
            .await
            .unwrap();
            updated.ssh_host_key
        };

        assert_eq!(update("127.0.0.1", 2222, 18_081).await, Some(key));
        assert_eq!(update("127.0.0.2", 2222, 18_081).await, None);
    }
}
