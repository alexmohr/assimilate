// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The storage snapshot maintenance takes before it writes anything: which
//! login to ask for it, and asking for one now. Admin only.

use axum::{
    Json,
    extract::{Path, State},
};
use shared::append_only::{
    AppendOnlyStatusResponse, SetMaintenanceSnapshotRequest, SnapshotLogin, SnapshotTakenResponse,
};

use super::{Context, RequireAdmin, status};
use crate::{
    AppState,
    db::{self, append_only::SnapshotLoginRow},
    error::{ApiError, ApiJson},
    ssh::{self, host_keys},
};

/// Checks a login an admin entered. The repository's own login is refused: it
/// gives the maintenance key full access, so a snapshot command cannot be
/// forced on it.
fn checked(entered: &SnapshotLogin, ctx: &Context) -> Result<SnapshotLogin, ApiError> {
    let login = SnapshotLogin {
        ssh_host: entered.ssh_host.trim().to_owned(),
        ssh_user: entered.ssh_user.trim().to_owned(),
        ssh_port: entered.ssh_port,
    };
    let is_one_word = |text: &str| {
        !text.is_empty() && !text.contains(|c: char| c.is_whitespace() || c.is_control())
    };
    if !is_one_word(&login.ssh_host) || !is_one_word(&login.ssh_user) || login.ssh_port == 0 {
        return Err(ApiError::BadRequest(
            "the snapshot login needs a host, a port and a user".to_owned(),
        ));
    }
    if login.ssh_user == ctx.ssh_user
        && login.ssh_port == ctx.ssh_port
        && login.ssh_host.eq_ignore_ascii_case(&ctx.ssh_host)
    {
        return Err(ApiError::BadRequest(
            "the snapshot needs a login of its own: the repository's login gives the maintenance \
             key full access"
                .to_owned(),
        ));
    }
    Ok(login)
}

/// The repository's login, if it has a maintenance schedule.
async fn maintained(state: &AppState, repo_id: i64) -> Result<Context, ApiError> {
    let ctx = Context::load(state, repo_id).await?;
    db::append_only::get_maintenance(&state.pool, repo_id)
        .await?
        .ok_or_else(|| {
            ApiError::Conflict("append-only is not turned on for this repository".to_owned())
        })?;
    Ok(ctx)
}

#[utoipa::path(
    put,
    path = "/api/repos/{repo_id}/append-only/maintenance/snapshot",
    tag = "Append-only",
    operation_id = "setMaintenanceSnapshot",
    params(("repo_id" = i64, Path, description = "Repository ID")),
    request_body = SetMaintenanceSnapshotRequest,
    responses(
        (status = 200, description = "Append-only status", body = AppendOnlyStatusResponse),
        (status = 400, description = "Incomplete login, or the repository's own"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden -- admin only"),
        (status = 404, description = "Repository not found"),
        (status = 409, description = "Append-only is off, or the host key is not confirmed"),
    )
)]
/// Set the login maintenance asks for a storage snapshot before it writes
/// anything, or stop taking snapshots (admin only).
///
/// # Errors
///
/// Returns [`ApiError::BadRequest`] for a login that cannot work,
/// [`ApiError::Conflict`] if append-only is off, and
/// [`ApiError::HostKeyRefused`] if the storage's host key is not pinned: a run
/// in the background could not ask for it.
pub async fn set_maintenance_snapshot(
    State(state): State<AppState>,
    RequireAdmin(_admin): RequireAdmin,
    Path(repo_id): Path<i64>,
    ApiJson(req): ApiJson<SetMaintenanceSnapshotRequest>,
) -> Result<Json<AppendOnlyStatusResponse>, ApiError> {
    let ctx = maintained(&state, repo_id).await?;
    let login = req.login.map(|login| checked(&login, &ctx)).transpose()?;
    if let Some(login) = &login {
        host_keys::check_presents_pinned(&login.ssh_host, login.ssh_port).await?;
    }
    let row = login.map(|login| SnapshotLoginRow {
        ssh_host: login.ssh_host,
        ssh_port: i32::from(login.ssh_port),
        ssh_user: login.ssh_user,
    });
    db::append_only::set_snapshot_login(&state.pool, repo_id, row.as_ref()).await?;
    state
        .ui_broadcast
        .send(shared::protocol::ServerToUi::DataChanged);
    Ok(Json(status(&state, &ctx, None).await?))
}

#[utoipa::path(
    post,
    path = "/api/repos/{repo_id}/append-only/maintenance/snapshot",
    tag = "Append-only",
    operation_id = "takeSnapshotNow",
    params(("repo_id" = i64, Path, description = "Repository ID")),
    request_body = SnapshotLogin,
    responses(
        (status = 200, description = "The snapshot was taken", body = SnapshotTakenResponse),
        (status = 400, description = "Incomplete login, or the repository's own"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden -- admin only"),
        (status = 404, description = "Repository not found"),
        (status = 409, description = "Append-only is off, or the host key is not confirmed"),
        (status = 502, description = "No snapshot was taken"),
    )
)]
/// Take a storage snapshot now with the given login, saved or not, to see
/// whether it works (admin only).
///
/// # Errors
///
/// Returns [`ApiError::BadGateway`] with the reason if the storage did not
/// confirm the snapshot, and otherwise as [`set_maintenance_snapshot`].
pub async fn take_snapshot_now(
    State(state): State<AppState>,
    RequireAdmin(_admin): RequireAdmin,
    Path(repo_id): Path<i64>,
    ApiJson(login): ApiJson<SnapshotLogin>,
) -> Result<Json<SnapshotTakenResponse>, ApiError> {
    let ctx = maintained(&state, repo_id).await?;
    let login = checked(&login, &ctx)?;
    match ssh::snapshot::take(&login).await {
        Ok(output) => Ok(Json(SnapshotTakenResponse { output })),
        Err(e) => Err(ApiError::BadGateway(e.unless_refused()?.to_string())),
    }
}
