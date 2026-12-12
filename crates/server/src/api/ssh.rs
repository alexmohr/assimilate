// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use axum::{Json, extract::State};
use shared::provider::HostProvider;
use sqlx::PgPool;

use super::{auth::RequireAdmin, helpers};
use crate::{
    AppState, db,
    error::{ApiError, ApiJson},
    ssh::{
        self, DeployKeyRequest, DeployKeyResponse, ListDirRequest, ListDirResponse, MkdirRequest,
        MkdirResponse, TestConnectionRequest, TestConnectionResponse,
    },
};

#[utoipa::path(
    post,
    path = "/api/ssh/test-connection",
    tag = "SSH",
    operation_id = "testSshConnection",
    request_body = TestConnectionRequest,
    responses(
        (status = 200, description = "Connection test result", body = TestConnectionResponse),
        (status = 400, description = "Bad request"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden -- admin only"),
        (status = 409, description = "The host's SSH key is not pinned, or changed; the body's \
            `host_key` is the key it presents"),
    )
)]
/// Test SSH connectivity and check if borg is installed.
///
/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn test_connection(
    State(state): State<AppState>,
    RequireAdmin(_admin): RequireAdmin,
    ApiJson(mut req): ApiJson<TestConnectionRequest>,
) -> Result<Json<TestConnectionResponse>, ApiError> {
    helpers::validate_non_empty(&req.ssh_host, "ssh_host")?;
    helpers::validate_non_empty(&req.ssh_user, "ssh_user")?;

    req.provider = Some(probe_provider(&state.pool, &req.ssh_host, req.provider).await?);
    Ok(Json(ssh::test_connection(&req).await?))
}

/// The provider whose borg the probe asks for: the one named, else the one
/// the host is registered with, else generic. A host that does not exist yet
/// is not created by testing it.
async fn probe_provider(
    pool: &PgPool,
    ssh_host: &str,
    requested: Option<HostProvider>,
) -> Result<HostProvider, ApiError> {
    if let Some(requested) = requested {
        return Ok(requested);
    }
    Ok(db::repo_hosts::find_repo_host_by_name(pool, ssh_host)
        .await?
        .map_or_else(HostProvider::default, |host| host.provider))
}

#[utoipa::path(
    post,
    path = "/api/ssh/deploy-key",
    tag = "SSH",
    operation_id = "deploySshKey",
    request_body = DeployKeyRequest,
    responses(
        (status = 200, description = "Deploy result", body = DeployKeyResponse),
        (status = 400, description = "Bad request"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden -- admin only"),
        (status = 409, description = "The host's SSH key is not pinned, or changed; the body's \
            `host_key` is the key it presents"),
    )
)]
/// Deploy the server's SSH public key, the one the agents borrow, to a
/// repository host.
///
/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn deploy_key(
    RequireAdmin(_admin): RequireAdmin,
    ApiJson(req): ApiJson<DeployKeyRequest>,
) -> Result<Json<DeployKeyResponse>, ApiError> {
    helpers::validate_non_empty(&req.ssh_host, "ssh_host")?;
    helpers::validate_non_empty(&req.ssh_user, "ssh_user")?;
    helpers::validate_non_empty(&req.password, "password")?;

    Ok(Json(ssh::deploy_key(&req).await?))
}

#[utoipa::path(
    post,
    path = "/api/ssh/deploy-admin-key",
    tag = "SSH",
    operation_id = "deployAdminSshKey",
    request_body = DeployKeyRequest,
    responses(
        (status = 200, description = "Deploy result", body = DeployKeyResponse),
        (status = 400, description = "Bad request"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden -- admin only"),
        (status = 409, description = "The agent host's SSH key is not pinned, or changed; the \
            body's `host_key` is the key it presents"),
    )
)]
/// Deploy the server's admin SSH key to an agent host. The server logs in to
/// agent hosts with it (deploying, starting and stopping the agent, shutting
/// the host down, reverse tunnels); unlike the key the agents borrow, it is
/// never in the SSH agent the relay offers them.
///
/// # Errors
///
/// Returns an error if the request is invalid.
pub async fn deploy_admin_key(
    RequireAdmin(_admin): RequireAdmin,
    ApiJson(req): ApiJson<DeployKeyRequest>,
) -> Result<Json<DeployKeyResponse>, ApiError> {
    helpers::validate_non_empty(&req.ssh_host, "ssh_host")?;
    helpers::validate_non_empty(&req.ssh_user, "ssh_user")?;
    helpers::validate_non_empty(&req.password, "password")?;

    Ok(Json(ssh::deploy_admin_key(&req).await?))
}

#[utoipa::path(
    post,
    path = "/api/ssh/list-dir",
    tag = "SSH",
    operation_id = "listSshDir",
    request_body = ListDirRequest,
    responses(
        (status = 200, description = "Directory listing", body = ListDirResponse),
        (status = 400, description = "Bad request"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden -- admin only"),
        (status = 409, description = "The host's SSH key is not pinned, or changed; the body's \
            `host_key` is the key it presents"),
    )
)]
/// List directory contents on a remote host via SSH.
///
/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn list_dir(
    RequireAdmin(_admin): RequireAdmin,
    ApiJson(req): ApiJson<ListDirRequest>,
) -> Result<Json<ListDirResponse>, ApiError> {
    helpers::validate_non_empty(&req.ssh_host, "ssh_host")?;
    helpers::validate_non_empty(&req.ssh_user, "ssh_user")?;

    Ok(Json(ssh::list_dir(&req).await?))
}

#[utoipa::path(
    post,
    path = "/api/ssh/mkdir",
    tag = "SSH",
    operation_id = "mkdirSsh",
    request_body = MkdirRequest,
    responses(
        (status = 200, description = "Mkdir result", body = MkdirResponse),
        (status = 400, description = "Bad request"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden -- admin only"),
        (status = 409, description = "The host's SSH key is not pinned, or changed; the body's \
            `host_key` is the key it presents"),
    )
)]
/// Create a directory on a remote host via SSH.
///
/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn mkdir(
    RequireAdmin(_admin): RequireAdmin,
    ApiJson(req): ApiJson<MkdirRequest>,
) -> Result<Json<MkdirResponse>, ApiError> {
    helpers::validate_non_empty(&req.ssh_host, "ssh_host")?;
    helpers::validate_non_empty(&req.ssh_user, "ssh_user")?;
    helpers::validate_non_empty(&req.path, "path")?;

    Ok(Json(ssh::mkdir(&req).await?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        api::auth::AuthUser,
        ssh::{
            append_only_tests::{Fixture, HostOptions},
            authorized_keys::{self, Restriction},
            keys,
        },
    };

    fn as_admin() -> RequireAdmin {
        RequireAdmin(AuthUser {
            user_id: 1,
            username: "admin".to_owned(),
            session_id: None,
            token: None,
        })
    }

    fn admin_key_request(
        ssh_host: &str,
        ssh_user: &str,
        port: u16,
        password: &str,
    ) -> DeployKeyRequest {
        DeployKeyRequest {
            ssh_host: ssh_host.to_owned(),
            ssh_user: ssh_user.to_owned(),
            ssh_port: Some(port),
            password: password.to_owned(),
            use_sftp: true,
        }
    }

    #[tokio::test]
    async fn deploying_the_admin_key_installs_it_on_the_agent_host() {
        let host = Fixture::start(HostOptions {
            server_key_authorized: false,
            ..HostOptions::default()
        })
        .await;

        let Json(response) = host
            .scoped(deploy_admin_key(
                as_admin(),
                ApiJson(admin_key_request("127.0.0.1", "borg", host.port, "s3cret")),
            ))
            .await
            .unwrap();

        assert!(response.success, "{:?}", response.error);
        assert!(!response.already_deployed);
        let admin = host.scoped(keys::ensure_admin_key()).await.unwrap();
        assert_eq!(
            authorized_keys::restriction_of(&host.authorized_keys(), admin.public_key()),
            Restriction::Unrestricted
        );
    }

    #[tokio::test]
    async fn deploying_the_admin_key_needs_a_host_a_user_and_a_password() {
        for (ssh_host, ssh_user, password) in
            [("", "borg", "pw"), ("h", "", "pw"), ("h", "borg", "")]
        {
            let result = deploy_admin_key(
                as_admin(),
                ApiJson(admin_key_request(ssh_host, ssh_user, 22, password)),
            )
            .await;

            assert!(
                matches!(&result, Err(ApiError::BadRequest(_))),
                "{ssh_host:?} {ssh_user:?}: {:?}",
                result.err()
            );
        }
    }

    #[tokio::test]
    async fn deploying_to_a_host_whose_key_is_not_pinned_is_refused_before_the_password_is_sent() {
        let host = Fixture::start(HostOptions {
            server_key_authorized: false,
            ..HostOptions::default()
        })
        .await;
        crate::ssh::host_keys::forget("127.0.0.1", host.port);

        let result = host
            .scoped(deploy_key(
                as_admin(),
                ApiJson(admin_key_request("127.0.0.1", "borg", host.port, "s3cret")),
            ))
            .await;

        assert!(matches!(
            result,
            Err(ApiError::HostKeyRefused(scan))
                if scan.ssh_port == host.port && scan.pinned_fingerprint.is_none()
        ));
        assert_eq!(host.authorized_keys(), "");
    }

    fn mkdir_request(port: u16, path: &str) -> MkdirRequest {
        MkdirRequest {
            ssh_host: "127.0.0.1".to_owned(),
            ssh_user: "borg".to_owned(),
            ssh_port: Some(port),
            path: path.to_owned(),
        }
    }

    #[tokio::test]
    async fn a_folder_is_made_once_and_making_it_again_is_reported() {
        let host = Fixture::start(HostOptions::default()).await;
        let make = || {
            host.scoped(mkdir(
                as_admin(),
                ApiJson(mkdir_request(host.port, "/srv/borg/new")),
            ))
        };

        let Json(made) = make().await.unwrap();
        assert!(made.success);
        assert_eq!(made.path, "/srv/borg/new");
        assert_eq!(made.error, None);

        let Json(again) = make().await.unwrap();
        assert!(!again.success);
        assert_eq!(again.path, "/srv/borg/new");
        let error = again.error.expect("the second attempt says why it failed");
        assert!(error.contains("failed to create directory"), "{error}");

        // Nothing is made on a host whose key is not pinned.
        crate::ssh::host_keys::forget("127.0.0.1", host.port);
        let refused = make().await;
        assert!(
            matches!(refused, Err(ApiError::HostKeyRefused(scan)) if scan.ssh_port == host.port)
        );
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn testing_an_unreachable_host_reports_it_without_registering_it(pool: sqlx::PgPool) {
        let state = crate::test_support::build_test_state(pool.clone(), b"ssh-probe-test-key");

        let Json(result) = test_connection(
            State(state),
            RequireAdmin(AuthUser {
                user_id: 1,
                username: "admin".to_owned(),
                session_id: None,
                token: None,
            }),
            ApiJson(TestConnectionRequest {
                ssh_host: "127.0.0.1".to_owned(),
                ssh_user: "borg".to_owned(),
                ssh_port: Some(1),
                provider: Some(HostProvider::RsyncNet),
            }),
        )
        .await
        .unwrap();

        assert!(!result.ssh_ok);
        assert!(
            db::repo_hosts::find_repo_host_by_name(&pool, "127.0.0.1")
                .await
                .unwrap()
                .is_none()
        );
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn the_probe_uses_the_named_provider_else_the_hosts_else_generic(pool: sqlx::PgPool) {
        let mut tx = pool.begin().await.unwrap();
        db::repo_hosts::resolve_repo_host_for_provider(
            &mut tx,
            "ab1.rsync.net",
            22,
            Some(HostProvider::RsyncNet),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();

        // The host's own provider, when none is named.
        assert_eq!(
            probe_provider(&pool, "ab1.rsync.net", None).await.unwrap(),
            HostProvider::RsyncNet
        );
        // A named provider wins, as for a host that is not registered yet.
        assert_eq!(
            probe_provider(&pool, "new.example", Some(HostProvider::Hetzner))
                .await
                .unwrap(),
            HostProvider::Hetzner
        );
        // An unknown host is generic, and testing it does not register it.
        assert_eq!(
            probe_provider(&pool, "unknown.example", None)
                .await
                .unwrap(),
            HostProvider::Generic
        );
        assert!(
            db::repo_hosts::find_repo_host_by_name(&pool, "unknown.example")
                .await
                .unwrap()
                .is_none()
        );
    }
}
