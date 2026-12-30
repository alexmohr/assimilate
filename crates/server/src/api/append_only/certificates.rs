// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Append-only logins whose agents get a certificate for each job, instead of
//! the host restricting their key: switching a login over and back, checking
//! it, and replacing the certificate authority.

use axum::{
    Json,
    extract::{Path, State},
};
use futures_util::future::join_all;
use shared::{
    append_only::{AppendOnlySetupFailure, AppendOnlyStatusResponse, SetCertificatesRequest},
    responses::RepoRef,
    ssh::SshCertificateAuthorityResponse,
    types::SystemEventType,
};

use super::{Access, ApiJson, Context, changed, check_login, lock_repo_login, setup_failure};
use crate::{
    AppState,
    api::auth::RequireAdmin,
    db,
    error::ApiError,
    ssh::{
        self,
        append_only::SetupError,
        authorized_keys,
        certificates::{Authority, CertificateError},
        host_certificates,
    },
};

/// What a change on the host made of it: nothing, or why it failed.
type Outcome = Result<Option<AppendOnlySetupFailure>, ApiError>;

/// `error` as the outcome of a request, unless the host's key is the reason.
fn failed(ctx: &Context, error: SetupError) -> Outcome {
    let error = error.unless_refused()?;
    tracing::warn!(repo_id = ctx.repo_id, error = %error, "certificate setup failed");
    Ok(Some(setup_failure(&error)))
}

/// Whether the login of `ctx` takes certificates.
pub(super) async fn are_on(state: &AppState, ctx: &Context) -> Result<bool, ApiError> {
    Ok(
        db::append_only::get_login(&state.pool, ctx.repo_host_id, &ctx.ssh_user)
            .await?
            .is_some_and(|login| login.certificates),
    )
}

async fn record(state: &AppState, ctx: &Context, on: bool) -> Result<(), ApiError> {
    db::append_only::set_certificates(&state.pool, ctx.repo_host_id, &ctx.ssh_user, on).await
}

async fn authority(state: &AppState) -> Result<Authority, CertificateError> {
    Authority::load(&state.pool, &state.encryption_key).await
}

#[utoipa::path(
    put,
    path = "/api/repos/{repo_id}/append-only/certificates",
    tag = "Append-only",
    operation_id = "setAppendOnlyCertificates",
    params(("repo_id" = i64, Path, description = "Repository ID")),
    request_body = SetCertificatesRequest,
    responses(
        (status = 200, description = "Append-only status, with the failure if it did not work",
            body = AppendOnlyStatusResponse),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden -- admin only"),
        (status = 404, description = "Repository not found"),
        (status = 409, description = "Append-only is not on for this repository"),
    )
)]
/// Give agents a certificate for each job on the repository's append-only
/// login, or go back to the restricted key (admin only).
///
/// Every repository that logs in the same way switches with it. The host has
/// to accept a certificate before the agents' key is taken out of its
/// `authorized_keys`.
///
/// # Errors
///
/// Returns [`ApiError::Conflict`] if append-only is off.
pub async fn set_certificates(
    State(state): State<AppState>,
    RequireAdmin(_admin): RequireAdmin,
    Path(repo_id): Path<i64>,
    ApiJson(req): ApiJson<SetCertificatesRequest>,
) -> Result<Json<AppendOnlyStatusResponse>, ApiError> {
    let _login = lock_repo_login(&state, repo_id).await?;
    let ctx = Context::load(&state, repo_id).await?;
    super::require_append_only(&state, &ctx).await?;
    let outcome = if req.enabled {
        apply(&state, &ctx, Access::ServerKey).await
    } else {
        give_back_key(&state, &ctx).await
    };
    changed(&state).await;
    Ok(Json(super::status(&state, &ctx, outcome?).await?))
}

/// Has the login's host accept certificates and nothing else from the agents.
/// Safe to run again, which is what Reapply does.
pub(super) async fn apply(state: &AppState, ctx: &Context, access: Access<'_>) -> Outcome {
    let was_on = are_on(state, ctx).await?;
    let ca = authority(state).await?;
    if let Err(e) = host_certificates::offer(ctx.login(), &ctx.repo_paths(), &ca, access).await {
        return failed(ctx, e);
    }
    // From here on the relay offers certificates, and the host takes both, so
    // no job that logs in meanwhile is refused.
    record(state, ctx, true).await?;
    if let Err(e) = host_certificates::retire_backup_key(ctx.login(), &ca).await {
        if !was_on {
            record(state, ctx, false).await?;
            if let Err(e) = host_certificates::retire_ca(ctx.login()).await {
                tracing::warn!(repo_id = ctx.repo_id, error = %e, "{CA_LEFT}");
            }
        }
        return failed(ctx, e);
    }
    db::append_only::upsert_login(&state.pool, ctx.repo_host_id, &ctx.ssh_user).await?;
    check_login(state, ctx).await?;
    if authority(state).await?.public_key() != ca.public_key() {
        return Ok(Some(AppendOnlySetupFailure {
            needs_password: false,
            message: "the certificate authority was replaced meanwhile; select Reapply".to_owned(),
        }));
    }
    tracing::info!(repo_id = ctx.repo_id, host = %ctx.ssh_host, "agents log in with certificates");
    Ok(None)
}

const CA_LEFT: &str = "the host restricts the agents' key again, but the line that trusts the \
                       certificate authority could not be taken out of authorized_keys; remove \
                       the line that ends in assimilate-ca by hand";

/// Goes back to the restricted key, for every repository on the login.
async fn give_back_key(state: &AppState, ctx: &Context) -> Outcome {
    let paths = ctx.repo_paths();
    if let Err(e) = ssh::append_only::enable(ctx.login(), &paths, Access::ServerKey).await {
        return failed(ctx, e);
    }
    record(state, ctx, false).await?;
    let removed = host_certificates::retire_ca(ctx.login()).await;
    check_login(state, ctx).await?;
    tracing::info!(repo_id = ctx.repo_id, host = %ctx.ssh_host, "agents log in with the key");
    Ok(removed.err().map(|e| AppendOnlySetupFailure {
        needs_password: false,
        message: format!("{CA_LEFT} ({e})"),
    }))
}

/// Checks the login of a repository that takes certificates, and tells the
/// admins if the host lets the agents in another way. Does nothing for any
/// other repository.
pub async fn watch(state: &AppState, repo_id: i64) {
    if let Err(e) = watch_steps(state, repo_id).await {
        tracing::warn!(repo_id, error = %e, "could not check a login that takes certificates");
    }
}

async fn watch_steps(state: &AppState, repo_id: i64) -> Result<(), ApiError> {
    if !db::append_only::repo_uses_certificates(&state.pool, repo_id).await? {
        return Ok(());
    }
    let ctx = Context::load(state, repo_id).await?;
    let found = check_login(state, &ctx).await?;
    let Some(error) = found.error else {
        return Ok(());
    };
    tracing::warn!(repo_id, host = %ctx.ssh_host, error = %error, "certificate check failed");
    if found.maintenance_key_ok && !found.restriction_in_place {
        db::insert_system_event_unless_outstanding(
            &state.pool,
            SystemEventType::SecurityViolation,
            None,
            Some(repo_id),
            &format!("{}@{}: {error}", ctx.ssh_user, ctx.ssh_host),
        )
        .await?;
    }
    state
        .ui_broadcast
        .send(shared::protocol::ServerToUi::DataChanged);
    Ok(())
}

#[utoipa::path(
    get,
    path = "/api/system/ssh-certificate-authority",
    tag = "System",
    operation_id = "getSshCertificateAuthority",
    responses(
        (status = 200, description = "The certificate authority",
            body = SshCertificateAuthorityResponse),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden -- admin only"),
    )
)]
/// The certificate authority hosts trust, if the server has one yet (admin
/// only).
///
/// # Errors
///
/// Returns [`ApiError::Internal`] if its key cannot be decrypted.
pub async fn ssh_certificate_authority(
    State(state): State<AppState>,
    _admin: RequireAdmin,
) -> Result<Json<SshCertificateAuthorityResponse>, ApiError> {
    let ca = Authority::existing(&state.pool, &state.encryption_key).await?;
    Ok(Json(SshCertificateAuthorityResponse {
        authorized_keys_line: ca.map(|ca| authorized_keys::ca_line(ca.public_key())),
        failed_repos: Vec::new(),
    }))
}

#[utoipa::path(
    post,
    path = "/api/system/ssh-certificate-authority/regenerate",
    tag = "System",
    operation_id = "regenerateSshCertificateAuthority",
    responses(
        (status = 200, description = "The new certificate authority, and the repositories whose \
            host does not trust it yet", body = SshCertificateAuthorityResponse),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden -- admin only"),
    )
)]
/// Replace the certificate authority and have every host that takes
/// certificates trust the new one instead (admin only).
///
/// Each host trusts both until the server signs with the new one, so no job
/// is refused meanwhile. A host that cannot be reached keeps the old line and
/// is named in the answer.
///
/// # Errors
///
/// Returns [`ApiError::Database`] or [`ApiError::Internal`] if the new key
/// cannot be stored; the old one then stays in use.
pub async fn regenerate_ssh_certificate_authority(
    State(state): State<AppState>,
    _admin: RequireAdmin,
) -> Result<Json<SshCertificateAuthorityResponse>, ApiError> {
    /// Held while the authority is replaced, so that two requests do not take
    /// each other's out of the hosts.
    static REPLACING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _replacing = REPLACING.lock().await;

    let (state, ca) = (&state, &Authority::generate()?);
    // A host that fails here is tried again below, and named if it fails then.
    join_all(
        certificate_logins(state)
            .await?
            .iter()
            .map(|ctx| async move {
                let _login = ssh::lock_login(&ctx.ssh_host, &ctx.ssh_user).await;
                offer(ctx, ca)
                    .await
                    .inspect_err(|e| not_switched(ctx, e))
                    .ok();
            }),
    )
    .await;
    ca.store(&state.pool, &state.encryption_key).await?;
    tracing::info!("SSH certificate authority replaced");

    // Listed again: a login may have been switched to certificates of the old
    // authority until now.
    let logins = certificate_logins(state).await?;
    let failed = join_all(logins.iter().map(|ctx| async move {
        let _login = ssh::lock_login(&ctx.ssh_host, &ctx.ssh_user).await;
        let switched = async {
            offer(ctx, ca).await?;
            host_certificates::retire_backup_key(ctx.login(), ca).await
        }
        .await
        .inspect_err(|e| not_switched(ctx, e));
        check_login(state, ctx).await?;
        Ok(switched.is_err().then_some(ctx))
    }))
    .await
    .into_iter()
    .collect::<Result<Vec<_>, ApiError>>()?;

    let mut failed_repos: Vec<RepoRef> = failed
        .into_iter()
        .flatten()
        .flat_map(|ctx| &ctx.repos)
        .map(|repo| RepoRef {
            id: repo.id,
            name: repo.name.clone(),
        })
        .collect();
    failed_repos.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(Json(SshCertificateAuthorityResponse {
        authorized_keys_line: Some(authorized_keys::ca_line(ca.public_key())),
        failed_repos,
    }))
}

async fn offer(ctx: &Context, ca: &Authority) -> Result<(), SetupError> {
    host_certificates::offer(ctx.login(), &ctx.repo_paths(), ca, Access::ServerKey).await
}

fn not_switched(ctx: &Context, error: &SetupError) {
    tracing::warn!(
        host = %ctx.ssh_host,
        user = %ctx.ssh_user,
        error = %error,
        "the host was not switched to the new certificate authority"
    );
}

/// Every login that takes certificates.
async fn certificate_logins(state: &AppState) -> Result<Vec<Context>, ApiError> {
    let mut logins = Vec::new();
    for login in db::append_only::list_certificate_logins(&state.pool).await? {
        let repos =
            db::append_only::list_login_repos(&state.pool, login.repo_host_id, &login.ssh_user)
                .await?;
        if let Some(repo) = repos.first() {
            logins.push(Context::load(state, repo.id).await?);
        }
    }
    Ok(logins)
}
