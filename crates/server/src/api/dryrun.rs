// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use std::time::Duration;

use axum::{
    Json,
    extract::{Path, State},
};
use serde::{Deserialize, Serialize};
use shared::{protocol::ServerToAgent, types::RepoId};
use tokio::sync::oneshot;
use uuid::Uuid;

use super::{auth::AuthUser, permissions::check_repo_permission};
use crate::{
    AppState, borg_2,
    borg_failure::BorgFailure,
    db,
    error::{ApiError, ApiJson},
    repo_jobs,
};

/// Request payload for a backup dry-run.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct DryRunRequest {
    /// Schedule ID whose configuration should be used for the dry-run.
    pub schedule_id: i64,
}

/// A file entry in a dry-run result.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct DryRunFileEntry {
    /// Relative file path.
    pub path: String,
    /// File size in bytes.
    pub size: i64,
}

/// Result of a backup dry-run (preview of files to be backed up).
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct DryRunResponse {
    /// Files that would be included in the backup.
    pub files: Vec<DryRunFileEntry>,
    /// Total size of all matched files in bytes.
    pub total_size: i64,
}

#[utoipa::path(
    post,
    path = "/api/repos/{repo_id}/dry-run",
    tag = "Repos",
    operation_id = "dryRun",
    params(("repo_id" = i64, Path, description = "Repository ID")),
    request_body = DryRunRequest,
    responses(
        (status = 200, description = "Dry-run result", body = DryRunResponse),
        (status = 401, description = "Unauthorized"),
        (status = 404, description = "Not found"),
        (status = 500, description = "Agent operation failed"),
        (status = 502, description = "borg could not work with the repository"),
        (status = 503, description = "Agent offline or timed out"),
    )
)]
/// Preview what a backup schedule would include without creating an archive.
///
/// # Errors
///
/// Returns an error if:
/// - [`ApiError::NotFound`]: the requested resource does not exist
/// - [`ApiError::ServiceUnavailable`]: a required dependency (e.g. the target agent) is unavailable
/// - [`ApiError::BadGateway`]: borg failed for a known cause
/// - [`ApiError::Internal`]: an internal error occurs
pub async fn dry_run(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(repo_id): Path<i64>,
    ApiJson(req): ApiJson<DryRunRequest>,
) -> Result<Json<DryRunResponse>, ApiError> {
    check_repo_permission(&state.pool, &auth, repo_id, |p| p.can_view).await?;

    let schedule = db::get_schedule_by_id(&state.pool, req.schedule_id).await?;

    if schedule.repo_id != Some(repo_id) {
        return Err(ApiError::NotFound(format!(
            "schedule {} not found for repo {repo_id}",
            req.schedule_id
        )));
    }

    let targets = db::get_schedule_targets_for_run(&state.pool, req.schedule_id).await?;

    let Some(target) = targets.first() else {
        return Err(ApiError::NotFound(format!(
            "no targets for schedule {}",
            req.schedule_id
        )));
    };

    if !state.registry.is_connected(target.agent_id).await {
        return Err(ApiError::ServiceUnavailable("agent is offline".to_owned()));
    }

    borg_2::check_agent(&state, target.agent_id, &target.hostname, repo_id).await?;

    let request_id = Uuid::new_v4().to_string();
    let (tx, rx) = oneshot::channel();

    state
        .pending_dryruns
        .insert(request_id.clone(), target.agent_id, tx)
        .await;

    let msg = ServerToAgent::DryRun {
        request_id: request_id.clone(),
        repo_id: RepoId(repo_id),
        schedule_id: req.schedule_id,
    };

    if repo_jobs::send(&state.pool, &state.registry, target.agent_id, msg)
        .await
        .is_err()
    {
        state.pending_dryruns.remove(&request_id).await;
        return Err(ApiError::ServiceUnavailable("agent is offline".to_owned()));
    }

    match tokio::time::timeout(Duration::from_secs(30), rx).await {
        Ok(Ok((_files, _total_size, Some(error)))) => Err(BorgFailure::from_stderr(&error)
            .map_or_else(
                || ApiError::Internal(format!("dry-run failed: {error}")),
                |cause| cause.into_error(&error),
            )),
        Ok(Ok((files, total_size, None))) => Ok(Json(DryRunResponse {
            files: files
                .into_iter()
                .map(|f| DryRunFileEntry {
                    path: f.path,
                    size: f.size,
                })
                .collect(),
            total_size,
        })),
        Ok(Err(_)) => Err(ApiError::Internal(
            "dry-run response channel closed unexpectedly".to_owned(),
        )),
        Err(_) => {
            state.pending_dryruns.remove(&request_id).await;
            Err(ApiError::ServiceUnavailable(
                "dry-run timed out after 30 seconds".to_owned(),
            ))
        }
    }
}
