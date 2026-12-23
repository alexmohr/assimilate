// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Scanning a host for its SSH key and pinning it, so that the server logs in
//! to it (see [`crate::ssh::host_keys`]).

use axum::{Json, extract::State};
use shared::{
    audit::AuditEvent,
    ssh_host_keys::{PinSshHostKeyRequest, ScanSshHostKeyRequest, SshHostKeyScan},
};

use super::{
    audit_trail::{self, Actor, ClientIp},
    auth::RequireAdmin,
    helpers::{self, MaxLen},
};
use crate::{
    AppState, db,
    error::{ApiError, ApiJson},
    ssh::host_keys::{self, HostKey},
};

/// Pins `host_key` for `ssh_host` and `ssh_port`, in the database and for the
/// connections made from now on, and returns the key pinned there before.
pub(crate) async fn store_pin(
    pool: &sqlx::PgPool,
    ssh_host: &str,
    ssh_port: u16,
    host_key: &HostKey,
) -> Result<Option<String>, ApiError> {
    let previous = db::ssh_host_keys::pin(pool, ssh_host, ssh_port, host_key.as_str()).await?;
    host_keys::remember(ssh_host, ssh_port, host_key.as_str());
    Ok(previous)
}

/// The host and port a request names, checked.
fn address(ssh_host: &str, ssh_port: Option<u16>) -> Result<(&str, u16), ApiError> {
    let ssh_host = ssh_host.trim();
    helpers::validate_non_empty(ssh_host, "ssh_host")?;
    helpers::validate_max_len(ssh_host, "ssh_host", MaxLen::Hostname)?;
    let ssh_port = ssh_port.unwrap_or(22);
    if ssh_port == 0 {
        return Err(ApiError::BadRequest(
            "ssh_port must be between 1 and 65535".into(),
        ));
    }
    Ok((ssh_host, ssh_port))
}

/// The key a request pins, checked, and what to answer once it is pinned.
pub(super) fn requested_pin(
    req: &PinSshHostKeyRequest,
) -> Result<(HostKey, SshHostKeyScan), ApiError> {
    let (ssh_host, ssh_port) = address(&req.ssh_host, req.ssh_port)?;
    helpers::validate_max_len(&req.host_key, "host_key", MaxLen::Text)?;
    let host_key = helpers::parse_host_key(&req.host_key, "host_key")?;
    let fingerprint = host_key.fingerprint().to_owned();
    let pinned = SshHostKeyScan {
        ssh_host: ssh_host.to_owned(),
        ssh_port,
        host_key: host_key.to_string(),
        pinned_fingerprint: Some(fingerprint.clone()),
        fingerprint,
    };
    Ok((host_key, pinned))
}

#[utoipa::path(
    post,
    path = "/api/ssh/host-keys/scan",
    tag = "SSH",
    operation_id = "scanSshHostKey",
    request_body = ScanSshHostKeyRequest,
    responses(
        (status = 200, description = "The key the host presents, and the pinned one's fingerprint",
            body = SshHostKeyScan),
        (status = 400, description = "Bad request"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden -- admin only"),
        (status = 502, description = "The host did not answer SSH"),
    )
)]
/// Connect to a host without logging in and report the SSH key it presents,
/// with its fingerprint and the fingerprint of the key pinned for it, for an
/// admin to compare before pinning. Nothing is pinned. Recorded in the audit
/// log.
///
/// # Errors
///
/// Returns [`ApiError::BadRequest`] for an invalid host or port, and
/// [`ApiError::BadGateway`] when the host does not answer SSH.
pub async fn scan_host_key(
    State(state): State<AppState>,
    RequireAdmin(admin): RequireAdmin,
    ip: ClientIp,
    ApiJson(req): ApiJson<ScanSshHostKeyRequest>,
) -> Result<Json<SshHostKeyScan>, ApiError> {
    let (ssh_host, ssh_port) = address(&req.ssh_host, req.ssh_port)?;
    let scan = host_keys::scan(ssh_host, ssh_port)
        .await
        .map_err(|e| ApiError::BadGateway(e.to_string()))?;
    audit_trail::record(
        &state.pool,
        Actor::new(&admin, ip),
        None,
        AuditEvent::ScanSshHostKey {
            ssh_host: scan.ssh_host.clone(),
            ssh_port: scan.ssh_port,
            fingerprint: scan.fingerprint.clone(),
        },
    )
    .await;
    Ok(Json(scan))
}

#[utoipa::path(
    post,
    path = "/api/ssh/host-keys",
    tag = "SSH",
    operation_id = "pinSshHostKey",
    request_body = PinSshHostKeyRequest,
    responses(
        (status = 200, description = "The key is pinned", body = SshHostKeyScan),
        (status = 400, description = "Bad request, or not an OpenSSH public key"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden -- admin only"),
    )
)]
/// Pin an SSH host key for a host and port, replacing the key pinned there
/// before. From then on the server logs in to the host only while it presents
/// this key. Recorded in the audit log with the fingerprint it replaced.
///
/// # Errors
///
/// Returns [`ApiError::BadRequest`] for an invalid host or port, or a key that
/// is not a single OpenSSH public key of a known algorithm.
pub async fn pin_host_key(
    State(state): State<AppState>,
    RequireAdmin(admin): RequireAdmin,
    ip: ClientIp,
    ApiJson(req): ApiJson<PinSshHostKeyRequest>,
) -> Result<Json<SshHostKeyScan>, ApiError> {
    let (host_key, pinned) = requested_pin(&req)?;

    let previous = store_pin(&state.pool, &pinned.ssh_host, pinned.ssh_port, &host_key).await?;
    tracing::info!(
        host = %pinned.ssh_host,
        port = pinned.ssh_port,
        fingerprint = %pinned.fingerprint,
        "SSH host key pinned"
    );

    let previous_fingerprint = previous
        .as_deref()
        .and_then(|key| host_keys::normalize(key).ok())
        .map(|(_, fingerprint)| fingerprint);
    audit_trail::record(
        &state.pool,
        Actor::new(&admin, ip),
        None,
        AuditEvent::PinSshHostKey {
            ssh_host: pinned.ssh_host.clone(),
            ssh_port: pinned.ssh_port,
            fingerprint: pinned.fingerprint.clone(),
            previous_fingerprint,
        },
    )
    .await;
    Ok(Json(pinned))
}

#[cfg(test)]
mod tests {
    use shared::ssh_host_keys::HostKeyStanding;
    use sqlx::PgPool;

    use super::*;
    use crate::{
        api::auth::AuthUser,
        ssh::host_keys::tests::key_line,
        test_support::{build_test_state, insert_auth_user, spawn_test_ssh_server},
    };

    async fn audited(pool: &PgPool, admin: &AuthUser) -> Vec<AuditEvent> {
        let (entries, _) = db::audit::list_audit_entries(
            pool,
            &db::audit::AuditEntryFilters {
                page: 1,
                per_page: 10,
                filter_user_id: Some(admin.user_id),
                filter_action: None,
                filter_target_type: None,
                filter_from: None,
                filter_to: None,
            },
        )
        .await
        .unwrap();
        entries.into_iter().map(|entry| entry.event).collect()
    }

    async fn pin(
        pool: &PgPool,
        admin: &AuthUser,
        ssh_host: &str,
        ssh_port: Option<u16>,
        host_key: String,
    ) -> Result<Json<SshHostKeyScan>, ApiError> {
        pin_host_key(
            State(build_test_state(pool.clone(), b"ssh-host-keys-test")),
            RequireAdmin(admin.clone()),
            ClientIp::default(),
            ApiJson(PinSshHostKeyRequest {
                ssh_host: ssh_host.to_owned(),
                ssh_port,
                host_key,
            }),
        )
        .await
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn pinning_a_key_stores_it_and_audits_the_one_it_replaced(pool: PgPool) {
        let admin = insert_auth_user(&pool, "pinner").await;
        let first = key_line();
        let second = key_line();

        let Json(pinned) = pin(&pool, &admin, " pin-test.lan ", Some(2222), first.clone())
            .await
            .unwrap();
        assert_eq!(pinned.ssh_host, "pin-test.lan");
        assert_eq!(pinned.standing(), HostKeyStanding::Pinned);
        let first_fingerprint = pinned.fingerprint;

        let Json(replaced) = pin(&pool, &admin, "PIN-TEST.lan", Some(2222), second.clone())
            .await
            .unwrap();
        assert_eq!(
            db::ssh_host_keys::get_pin(&pool, "pin-test.lan", 2222)
                .await
                .unwrap()
                .as_deref(),
            Some(replaced.host_key.as_str())
        );
        assert_eq!(
            host_keys::pinned("pin-test.lan", 2222),
            Some(replaced.host_key.clone())
        );

        let events = audited(&pool, &admin).await;
        assert!(
            events.iter().any(|event| matches!(
                event,
                AuditEvent::PinSshHostKey { fingerprint, previous_fingerprint: Some(previous), .. }
                    if *fingerprint == replaced.fingerprint && *previous == first_fingerprint
            )),
            "{events:?}"
        );
        assert!(
            events.iter().any(|event| matches!(
                event,
                AuditEvent::PinSshHostKey {
                    previous_fingerprint: None,
                    ssh_port: 2222,
                    ..
                }
            )),
            "{events:?}"
        );
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_key_that_is_not_an_openssh_public_key_is_refused(pool: PgPool) {
        let admin = insert_auth_user(&pool, "pinner").await;
        let result = pin(&pool, &admin, "pin-test.lan", None, "not a key".into()).await;
        assert!(matches!(result, Err(ApiError::BadRequest(_))), "{result:?}");
        let result = pin(&pool, &admin, "pin-test.lan", Some(0), key_line()).await;
        assert!(matches!(result, Err(ApiError::BadRequest(_))), "{result:?}");
        let result = pin(&pool, &admin, "  ", None, key_line()).await;
        assert!(matches!(result, Err(ApiError::BadRequest(_))), "{result:?}");
        assert_eq!(audited(&pool, &admin).await, []);
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn scanning_a_host_reports_its_key_and_is_audited(pool: PgPool) {
        let admin = insert_auth_user(&pool, "scanner").await;
        let server = spawn_test_ssh_server().await;
        let state = build_test_state(pool.clone(), b"ssh-host-keys-test");

        let Json(scan) = scan_host_key(
            State(state.clone()),
            RequireAdmin(admin.clone()),
            ClientIp::default(),
            ApiJson(ScanSshHostKeyRequest {
                ssh_host: "127.0.0.1".into(),
                ssh_port: Some(server.port),
            }),
        )
        .await
        .unwrap();
        assert_eq!(scan.standing(), HostKeyStanding::Pinned);
        let events = audited(&pool, &admin).await;
        assert!(
            matches!(
                events.as_slice(),
                [AuditEvent::ScanSshHostKey { fingerprint, .. }] if *fingerprint == scan.fingerprint
            ),
            "{events:?}"
        );
        server.shutdown().await;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let closed = listener.local_addr().unwrap().port();
        drop(listener);
        let result = scan_host_key(
            State(state),
            RequireAdmin(admin),
            ClientIp::default(),
            ApiJson(ScanSshHostKeyRequest {
                ssh_host: "127.0.0.1".into(),
                ssh_port: Some(closed),
            }),
        )
        .await;
        assert!(matches!(result, Err(ApiError::BadGateway(_))), "{result:?}");
    }
}
