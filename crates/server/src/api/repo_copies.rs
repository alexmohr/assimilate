// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Copies of a repository's archives in another repository: which one, when,
//! and copying now.
//!
//! Admin only throughout, like the copies to a bucket: whoever sets one up
//! needs to be allowed to read everything in the one repository and to write
//! to the other.

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use shared::{
    borg::Borg1Feature,
    repo_copy::{RepoCopyActivity, RepoCopyResponse, UpdateRepoCopyRequest},
    time::Timestamp,
};

use super::{
    auth::RequireAdmin,
    offsite::{MAX_LAG_HOURS, changed, ensure_repo, require},
};
use crate::{
    AppState, borg_2,
    db::repo_copies::{self, RepoCopyRow, RepoCopySettings},
    error::{ApiError, ApiJson},
    offsite::repo_copy,
};

fn no_repo_copy() -> ApiError {
    ApiError::NotFound("this repository is not copied to another one".to_owned())
}

fn response(row: RepoCopyRow, activity: RepoCopyActivity, now: Timestamp) -> RepoCopyResponse {
    let since = |at: Timestamp| now.unix_secs().saturating_sub(at.unix_secs());
    let age = since(row.last_synced_at.unwrap_or(row.created_at));
    let allowed = row
        .max_lag_hours
        .map(|hours| i64::from(hours).saturating_mul(3600));
    RepoCopyResponse {
        target_repo_id: row.target_repo_id,
        target_repo_name: row.target_repo_name,
        enabled: row.enabled,
        after_backup: row.after_backup,
        cron_expression: row.cron_expression,
        max_lag_hours: row.max_lag_hours,
        activity,
        next_run_at: row.next_run_at,
        last_run_at: row.last_run_at,
        last_outcome: row.last_outcome,
        last_error: row.last_error,
        last_synced_at: row.last_synced_at,
        lag_secs: row.last_synced_at.map(since),
        behind: row.enabled && allowed.is_some_and(|allowed| age > allowed),
        copied_archives: row.copied_archives,
        target_bytes: row.target_bytes,
    }
}

async fn load(state: &AppState, repo_id: i64) -> Result<Option<RepoCopyResponse>, ApiError> {
    let activity = if state.repo_lock.is_copying(repo_id) {
        RepoCopyActivity::Running
    } else {
        RepoCopyActivity::Idle
    };
    Ok(repo_copies::get(&state.pool, repo_id)
        .await?
        .map(|row| response(row, activity, Timestamp::now())))
}

#[utoipa::path(
    get,
    path = "/api/repos/{repo_id}/repository-copy",
    tag = "Offsite copies",
    operation_id = "getRepositoryCopy",
    params(("repo_id" = i64, Path, description = "Repository ID")),
    responses(
        (status = 200, description = "The copy, or null if none is set up",
            body = Option<RepoCopyResponse>),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden -- admin only"),
        (status = 404, description = "Repository not found"),
    )
)]
/// Which repository the archives are copied to, and how far that is (admin
/// only).
///
/// # Errors
///
/// Returns [`ApiError::NotFound`] if the repository does not exist.
pub async fn get_repo_copy(
    State(state): State<AppState>,
    RequireAdmin(_admin): RequireAdmin,
    Path(repo_id): Path<i64>,
) -> Result<Json<Option<RepoCopyResponse>>, ApiError> {
    ensure_repo(&state, repo_id).await?;
    Ok(Json(load(&state, repo_id).await?))
}

#[utoipa::path(
    put,
    path = "/api/repos/{repo_id}/repository-copy",
    tag = "Offsite copies",
    operation_id = "updateRepositoryCopy",
    params(("repo_id" = i64, Path, description = "Repository ID")),
    request_body = UpdateRepoCopyRequest,
    responses(
        (status = 200, description = "The copy", body = Option<RepoCopyResponse>),
        (status = 400, description = "Invalid settings, or the repository itself as target"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden -- admin only"),
        (status = 404, description = "One of the repositories was not found"),
        (status = 409, description = "The target is itself copied to this repository"),
    )
)]
/// Copy the repository's archives to another repository, or change how (admin
/// only). Another target starts over.
///
/// # Errors
///
/// Returns [`ApiError::BadRequest`] for settings that are not valid and
/// [`ApiError::Conflict`] if the target's archives are copied here.
pub async fn update_repo_copy(
    State(state): State<AppState>,
    RequireAdmin(admin): RequireAdmin,
    Path(repo_id): Path<i64>,
    ApiJson(req): ApiJson<UpdateRepoCopyRequest>,
) -> Result<Json<Option<RepoCopyResponse>>, ApiError> {
    ensure_repo(&state, repo_id).await?;
    require(
        req.target_repo_id != repo_id,
        "a repository cannot be copied to itself",
    )?;
    require(
        req.max_lag_hours
            .is_none_or(|hours| (1..=MAX_LAG_HOURS).contains(&hours)),
        "max_lag_hours must be between 1 and 8760",
    )?;
    shared::schedule::validate_cron(&req.cron_expression).map_err(ApiError::BadRequest)?;
    ensure_repo(&state, req.target_repo_id).await?;
    for repo_id in [repo_id, req.target_repo_id] {
        borg_2::check_feature(&state.pool, repo_id, Borg1Feature::Copy).await?;
    }
    if repo_copies::leads_back(&state.pool, repo_id, req.target_repo_id).await? {
        return Err(ApiError::Conflict(
            "the target is itself copied to this repository".to_owned(),
        ));
    }
    let next_run_at = if req.enabled {
        crate::maintenance::next_cron_run(&state, &req.cron_expression).await
    } else {
        None
    };
    let settings = RepoCopySettings {
        target_repo_id: req.target_repo_id,
        enabled: req.enabled,
        after_backup: req.after_backup,
        cron_expression: &req.cron_expression,
        max_lag_hours: req.max_lag_hours,
        next_run_at,
    };
    repo_copies::save(&state.pool, repo_id, &settings).await?;
    tracing::info!(
        repo_id, target_repo_id = req.target_repo_id, by = %admin.username, "repository copy saved"
    );
    changed(&state);
    Ok(Json(load(&state, repo_id).await?))
}

#[utoipa::path(
    delete,
    path = "/api/repos/{repo_id}/repository-copy",
    tag = "Offsite copies",
    operation_id = "deleteRepositoryCopy",
    params(("repo_id" = i64, Path, description = "Repository ID")),
    responses(
        (status = 204, description = "Copying turned off"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden -- admin only"),
        (status = 404, description = "The repository is not copied"),
    )
)]
/// Stop copying the archives to another repository (admin only). What is
/// there stays there.
///
/// # Errors
///
/// Returns [`ApiError::NotFound`] if the repository is not copied.
pub async fn delete_repo_copy(
    State(state): State<AppState>,
    RequireAdmin(admin): RequireAdmin,
    Path(repo_id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    if !repo_copies::delete(&state.pool, repo_id).await? {
        return Err(no_repo_copy());
    }
    tracing::info!(repo_id, by = %admin.username, "repository copy turned off");
    changed(&state);
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    post,
    path = "/api/repos/{repo_id}/repository-copy/run",
    tag = "Offsite copies",
    operation_id = "runRepositoryCopy",
    params(("repo_id" = i64, Path, description = "Repository ID")),
    responses(
        (status = 202, description = "Copying started"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden -- admin only"),
        (status = 404, description = "The repository is not copied"),
        (status = 409, description = "The archives are being copied already"),
    )
)]
/// Copy the archives the target does not have yet, now (admin only).
///
/// # Errors
///
/// Returns [`ApiError::NotFound`] if the repository is not copied and
/// [`ApiError::Conflict`] while it is being copied.
pub async fn run_repo_copy(
    State(state): State<AppState>,
    RequireAdmin(admin): RequireAdmin,
    Path(repo_id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    repo_copies::get(&state.pool, repo_id)
        .await?
        .ok_or_else(no_repo_copy)?;
    if !repo_copy::start(&state, repo_id, admin.username) {
        return Err(ApiError::Conflict(
            "the archives are being copied already".to_owned(),
        ));
    }
    Ok(StatusCode::ACCEPTED)
}

#[cfg(test)]
mod tests;
