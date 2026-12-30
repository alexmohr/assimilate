// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Mounting archives on agents, listing what is mounted, and unmounting.

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use shared::{
    audit::AuditEvent,
    borg::Borg1Feature,
    mounts::{ArchiveMount, IdleTimeout, MountArchiveRequest, UnmountReason},
    restore::RestoreDestination,
};

use super::{
    archives::ensure_archive_known,
    audit_trail::{self, Actor, AuditTarget, ClientIp},
    auth::{AuthUser, require_admin},
    permissions::{check_agents_visible, check_repo_permission},
    principal::{administers_repos, effective_permissions},
    read_scope::{readable_repos, visible_agents},
};
use crate::{
    AppState, borg_2, db,
    error::{ApiError, ApiJson},
    mounts::{self, NewMount},
    server_backup::guard::refuse_server_backup,
};

#[utoipa::path(
    post,
    path = "/api/repos/{repo_id}/mounts",
    tag = "Mounts",
    operation_id = "mountArchive",
    description = "Mounts an archive read-only on a Linux agent that backs up into the \
                   repository. Backups, prunes, compactions and checks of the repository wait \
                   until it is unmounted.",
    params(("repo_id" = i64, Path, description = "Repository ID")),
    request_body = MountArchiveRequest,
    responses(
        (status = 202, description = "The agent is mounting it", body = ArchiveMount),
        (status = 400, description = "Invalid mount point, idle timeout or agent"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden -- extract permission required, and admin for a \
                                      mount point or for all archives of a repository that \
                                      holds server backups"),
        (status = 404, description = "Repository, archive or agent not found"),
        (status = 409, description = "The repository is in use, or the agent not connected"),
    )
)]
/// # Errors
///
/// Returns an error if the request is invalid or not permitted, or the
/// archive cannot be mounted now.
pub async fn mount_archive(
    State(state): State<AppState>,
    auth: AuthUser,
    ip: ClientIp,
    Path(repo_id): Path<i64>,
    ApiJson(request): ApiJson<MountArchiveRequest>,
) -> Result<(StatusCode, Json<ArchiveMount>), ApiError> {
    let MountArchiveRequest {
        agent_id,
        archive_name,
        mount_point,
        idle_timeout_minutes,
    } = request;
    let repo_name = db::get_repo_name(&state.pool, repo_id).await?;
    check_repo_permission(&state.pool, &auth, repo_id, |p| p.can_extract).await?;
    check_agents_visible(&state.pool, &auth, [agent_id]).await?;
    borg_2::check_feature(&state.pool, repo_id, Borg1Feature::Mount).await?;
    let idle_timeout = idle_timeout_minutes
        .map_or_else(|| Ok(IdleTimeout::default()), IdleTimeout::try_from)
        .map_err(|e| ApiError::BadRequest(e.to_string()))?;
    let mount_point = match mount_point {
        Some(place) => {
            // Any place on the host, as root: what a restore takes an admin for.
            require_admin(&state.pool, &auth).await?;
            Some(checked_mount_point(&place)?)
        }
        None => None,
    };
    match archive_name.as_deref() {
        Some(name) => {
            refuse_server_backup(name)?;
            ensure_archive_known(&state.pool, repo_id, name).await?;
        }
        None => check_may_mount_all(&state, &auth, repo_id).await?,
    }
    let agent = db::get_agent_by_id(&state.pool, agent_id).await?;
    if !db::check_agent_repo_access(&state.pool, agent_id, repo_id).await? {
        return Err(ApiError::BadRequest(format!(
            "{} has no schedule for {repo_name}, so it cannot open the repository",
            agent.hostname
        )));
    }

    let mount = mounts::start(
        &state,
        NewMount {
            repo_id,
            repo_name,
            agent_id,
            hostname: agent.hostname,
            archive_name,
            mount_point: mount_point.clone(),
            idle_timeout,
            requested_by: auth.username.clone(),
        },
    )
    .await?;
    let event = AuditEvent::MountArchive {
        archive: mount.archive_name.clone(),
        mount_point,
        hostname: mount.hostname.clone(),
    };
    record(&state, &auth, ip, repo_id, event).await;
    Ok((StatusCode::ACCEPTED, Json(mount)))
}

/// Mounting a whole repository shows every archive in it, the server's own
/// backups included, and those hold every user's password hash.
async fn check_may_mount_all(
    state: &AppState,
    auth: &AuthUser,
    repo_id: i64,
) -> Result<(), ApiError> {
    let permissions = effective_permissions(&state.pool, auth.principal()).await?;
    if administers_repos(auth.principal(), &permissions)
        || !db::server_backup::may_hold_server_backups(&state.pool, repo_id).await?
    {
        return Ok(());
    }
    Err(ApiError::Forbidden(
        "this repository holds backups of the server itself, so only an admin can mount all of \
         its archives at once; name a single archive to mount that one"
            .to_owned(),
    ))
}

async fn record(state: &AppState, auth: &AuthUser, ip: ClientIp, repo_id: i64, event: AuditEvent) {
    let actor = Actor::new(auth, ip);
    audit_trail::record(&state.pool, actor, Some(AuditTarget::Repo(repo_id)), event).await;
}

/// `place` as an absolute path without dot components. The agent, which can
/// see the host, decides whether it may be mounted on.
fn checked_mount_point(place: &str) -> Result<String, ApiError> {
    let invalid = |why: String| ApiError::BadRequest(format!("invalid mount point: {why}"));
    let place = RestoreDestination::try_from(place).map_err(|e| invalid(e.to_string()))?;
    if place.is_original() {
        return Err(invalid("it must not be the root directory".to_owned()));
    }
    Ok(place.to_string())
}

#[utoipa::path(
    get,
    path = "/api/mounts",
    tag = "Mounts",
    operation_id = "listMounts",
    description = "Archives mounted on agents, and those that could not be in the last hour, \
                   limited to the repositories and agents the caller can see.",
    responses(
        (status = 200, description = "Mounted archives", body = Vec<ArchiveMount>),
        (status = 401, description = "Unauthorized"),
    )
)]
/// # Errors
///
/// Returns an error if the caller's permissions cannot be read.
pub async fn list_mounts(
    State(state): State<AppState>,
    auth: AuthUser,
) -> Result<Json<Vec<ArchiveMount>>, ApiError> {
    let repos = readable_repos(&state.pool, auth.principal()).await?;
    let agents = visible_agents(&state.pool, auth.principal()).await?;
    let mounts = state
        .registry
        .mounts()
        .list()
        .into_iter()
        .filter(|mount| repos.allows(mount.repo_id) && agents.allows(mount.agent_id))
        .collect();
    Ok(Json(mounts))
}

#[utoipa::path(
    delete,
    path = "/api/mounts/{id}",
    tag = "Mounts",
    operation_id = "unmountArchive",
    description = "Asks the agent to unmount an archive, even while files on it are open. A \
                   mount that failed is taken off the list.",
    params(("id" = String, Path, description = "Mount ID")),
    responses(
        (status = 202, description = "The agent was asked to unmount it"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden -- extract permission required"),
        (status = 404, description = "No such mount"),
        (status = 409, description = "The agent is not connected"),
    )
)]
/// # Errors
///
/// Returns an error if there is no such mount, it is not the caller's to
/// end, or the agent cannot be told.
pub async fn unmount_archive(
    State(state): State<AppState>,
    auth: AuthUser,
    ip: ClientIp,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    // On an agent the caller cannot see, it is as unknown as in `list_mounts`.
    let agents = visible_agents(&state.pool, auth.principal()).await?;
    let mount = state
        .registry
        .mounts()
        .get(&id)
        .filter(|mount| agents.allows(mount.agent_id))
        .ok_or_else(|| ApiError::NotFound("mount not found".to_owned()))?;
    check_repo_permission(&state.pool, &auth, mount.repo_id, |p| p.can_extract).await?;
    mounts::stop(&state, &mount).await?;
    if mount.status.is_active() {
        let event = AuditEvent::UnmountArchive {
            archive: mount.archive_name,
            hostname: mount.hostname,
            reason: UnmountReason::Requested,
        };
        record(&state, &auth, ip, mount.repo_id, event).await;
    }
    Ok(StatusCode::ACCEPTED)
}

#[cfg(test)]
mod tests;
