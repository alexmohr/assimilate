// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Undoing deletes on an append-only repository, admin only.
//!
//! Undoing takes two requests: the first says what would happen, the second
//! carries it out if the repository is still as the first one found it.

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use shared::{
    append_only::{UndoDeletesRequest, UndoPlanResponse, UndoRunResponse, UndoState},
    audit::AuditEvent,
    borg::Borg1Feature,
};

use super::lock_unless_busy;
use crate::{
    AppState,
    api::{
        audit_trail::{self, Actor, AuditTarget, ClientIp},
        auth::RequireAdmin,
    },
    borg_2, db,
    error::{ApiError, ApiJson},
    maintenance::undo::{self, plan::Plan},
};

/// The latest undo of the repository's deletes, for the status.
pub(super) async fn latest(
    state: &AppState,
    repo_id: i64,
) -> Result<Option<UndoRunResponse>, ApiError> {
    let run = db::undo_deletes::latest_undo_run(&state.pool, repo_id).await?;
    Ok(run.map(|run| UndoRunResponse {
        id: run.id,
        started_at: run.started_at,
        finished_at: run.finished_at,
        requested_by: run.requested_by,
        state: run.state,
        target_transaction: run.target_transaction,
        restored_archives: run.restored_archives,
        lost_archives: run.lost_archives,
        detail: run.detail,
        files_set_aside: run.files_kept_until.is_some() && run.state != UndoState::Running,
    }))
}

async fn plan_for(state: &AppState, repo_id: i64) -> Result<Plan, ApiError> {
    borg_2::check_feature(&state.pool, repo_id, Borg1Feature::UndoDelete).await?;
    if !db::append_only::is_repo_append_only(&state.pool, repo_id).await? {
        return Err(ApiError::Conflict(
            "append-only is not turned on for this repository".to_owned(),
        ));
    }
    undo::ensure_none_unfinished(state, repo_id).await?;
    undo::plan::plan(state, repo_id).await
}

fn announce_change(state: &AppState) {
    state
        .ui_broadcast
        .send(shared::protocol::ServerToUi::DataChanged);
}

#[utoipa::path(
    post,
    path = "/api/repos/{repo_id}/append-only/undo-deletes/plan",
    tag = "Append-only",
    operation_id = "planUndoDeletes",
    params(("repo_id" = i64, Path, description = "Repository ID")),
    responses(
        (status = 200, description = "What undoing the deletes would do", body = UndoPlanResponse),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden -- admin only"),
        (status = 404, description = "Repository not found"),
        (status = 409, description = "Append-only is off, the repository is busy, nothing is \
            missing from it, or the deletes cannot be undone; the error says which"),
        (status = 502, description = "The repository's files cannot be reached over SFTP"),
    )
)]
/// Say what undoing the repository's deletes would do (admin only). Changes
/// nothing in the repository.
///
/// # Errors
///
/// Returns [`ApiError::Conflict`] with the reason if the deletes cannot be
/// undone.
pub async fn plan_undo_deletes(
    State(state): State<AppState>,
    RequireAdmin(_admin): RequireAdmin,
    Path(repo_id): Path<i64>,
) -> Result<Json<UndoPlanResponse>, ApiError> {
    let _not_during_maintenance = lock_unless_busy(&state, repo_id).await?;
    let plan = plan_for(&state, repo_id).await?;
    announce_change(&state);
    Ok(Json(plan.response()))
}

#[utoipa::path(
    post,
    path = "/api/repos/{repo_id}/append-only/undo-deletes",
    tag = "Append-only",
    operation_id = "undoDeletes",
    params(("repo_id" = i64, Path, description = "Repository ID")),
    request_body = UndoDeletesRequest,
    responses(
        (status = 202, description = "The undo has started"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden -- admin only"),
        (status = 404, description = "Repository not found"),
        (status = 409, description = "The repository is busy, changed since the plan was made, or \
            the deletes cannot be undone; the error says which"),
        (status = 502, description = "The repository's files cannot be reached over SFTP"),
    )
)]
/// Undo the repository's deletes as planned (admin only). It runs in the
/// background; the append-only status says how it ended.
///
/// # Errors
///
/// Returns [`ApiError::Conflict`] with the reason if the deletes cannot be
/// undone, or not in the way that was confirmed.
pub async fn undo_deletes(
    State(state): State<AppState>,
    RequireAdmin(admin): RequireAdmin,
    ip: ClientIp,
    Path(repo_id): Path<i64>,
    ApiJson(confirmed): ApiJson<UndoDeletesRequest>,
) -> Result<StatusCode, ApiError> {
    let lock = lock_unless_busy(&state, repo_id).await?;
    let plan = plan_for(&state, repo_id).await?;
    let planned = UndoDeletesRequest {
        target_transaction: plan.target.transaction,
        last_transaction: plan.last_transaction,
    };
    if planned != confirmed {
        return Err(ApiError::Conflict(
            "the repository has changed since this was looked at; look at what would happen again"
                .to_owned(),
        ));
    }
    // Recorded first: backups are about to be lost, which must not happen
    // without a trace of who decided it.
    audit_trail::try_record(
        &state.pool,
        Actor::new(&admin, ip),
        Some(AuditTarget::Repo(repo_id)),
        AuditEvent::UndoDeletes {
            target_transaction: plan.target.transaction,
            last_transaction: plan.last_transaction,
            restored: plan.restored.clone(),
            lost: plan.lost.clone(),
        },
    )
    .await?;
    undo::start(&state, lock, repo_id, plan, &admin.username).await?;
    announce_change(&state);
    Ok(StatusCode::ACCEPTED)
}

#[utoipa::path(
    post,
    path = "/api/repos/{repo_id}/append-only/undo-deletes/put-back",
    tag = "Append-only",
    operation_id = "putBackUndoneDeletes",
    params(("repo_id" = i64, Path, description = "Repository ID")),
    responses(
        (status = 202, description = "The repository is being put back"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden -- admin only"),
        (status = 409, description = "No files are set aside, or the repository is busy"),
    )
)]
/// Put the repository back as it was before its deletes were undone (admin
/// only). It runs in the background; the append-only status says how it
/// ended. Refused there once something was written since.
///
/// # Errors
///
/// Returns [`ApiError::Conflict`] if no files are set aside.
pub async fn put_back_undone_deletes(
    State(state): State<AppState>,
    RequireAdmin(admin): RequireAdmin,
    ip: ClientIp,
    Path(repo_id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    let lock = lock_unless_busy(&state, repo_id).await?;
    let run = undo::with_files(&state, repo_id).await?;
    audit_trail::try_record(
        &state.pool,
        Actor::new(&admin, ip),
        Some(AuditTarget::Repo(repo_id)),
        AuditEvent::PutBackUndoneDeletes {},
    )
    .await?;
    undo::start_putting_back(&state, lock, repo_id, run, &admin.username).await?;
    announce_change(&state);
    Ok(StatusCode::ACCEPTED)
}

#[utoipa::path(
    delete,
    path = "/api/repos/{repo_id}/append-only/undo-deletes/files",
    tag = "Append-only",
    operation_id = "removeUndoneDeletes",
    params(("repo_id" = i64, Path, description = "Repository ID")),
    responses(
        (status = 204, description = "The files are gone"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden -- admin only"),
        (status = 409, description = "No files are set aside, or the repository is busy"),
        (status = 502, description = "The repository's files cannot be reached over SFTP"),
    )
)]
/// Remove the files an undo set aside now instead of after 30 days (admin
/// only). The undo cannot be undone after that.
///
/// # Errors
///
/// Returns [`ApiError::Conflict`] if no files are set aside.
pub async fn remove_undone_deletes(
    State(state): State<AppState>,
    RequireAdmin(admin): RequireAdmin,
    ip: ClientIp,
    Path(repo_id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    let _lock = lock_unless_busy(&state, repo_id).await?;
    let run = undo::with_files(&state, repo_id).await?;
    audit_trail::try_record(
        &state.pool,
        Actor::new(&admin, ip),
        Some(AuditTarget::Repo(repo_id)),
        AuditEvent::RemoveUndoneDeletes {},
    )
    .await?;
    undo::remove_files(&state, repo_id, run.id).await?;
    announce_change(&state);
    Ok(StatusCode::NO_CONTENT)
}
