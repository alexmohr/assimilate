// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Offsite copies of a repository to S3-compatible storage: where to, when,
//! and running one now.
//!
//! Admin only throughout: whoever sets one up decides where every backup in
//! the repository is sent.

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use shared::{
    borg::Borg1Feature,
    offsite::{OffsiteCopyResponse, RunOffsiteCopyRequest, UpdateOffsiteCopyRequest},
    protocol::RepoOpKind,
    time::Timestamp,
};

use super::auth::RequireAdmin;
use crate::{
    AppState, borg_2,
    db::{
        self,
        offsite::{OffsiteCopyRow, OffsiteCopySettings},
    },
    error::{ApiError, ApiJson},
    notifications::net,
    offsite::{self, LostData},
    private_endpoints::PrivateEndpoints,
};

/// The longest a copy may be behind before an alert: a year.
pub(super) const MAX_LAG_HOURS: i32 = 8760;

fn no_offsite_copy() -> ApiError {
    ApiError::NotFound("this repository has no offsite copy".to_owned())
}

pub(super) async fn ensure_repo(state: &AppState, repo_id: i64) -> Result<(), ApiError> {
    if db::repo_exists(&state.pool, repo_id).await? {
        Ok(())
    } else {
        Err(ApiError::NotFound(format!("repo {repo_id} not found")))
    }
}

fn response(row: OffsiteCopyRow, now: Timestamp) -> OffsiteCopyResponse {
    let since = |at: Timestamp| now.unix_secs().saturating_sub(at.unix_secs());
    let behind = row.enabled
        && row.max_lag_hours.is_some_and(|hours| {
            since(row.last_synced_at.unwrap_or(row.created_at))
                > i64::from(hours).saturating_mul(3600)
        });
    OffsiteCopyResponse {
        enabled: row.enabled,
        endpoint: row.endpoint,
        region: row.region,
        bucket: row.bucket,
        prefix: row.prefix,
        access_key_id: row.access_key_id,
        cron_expression: row.cron_expression,
        after_maintenance: row.after_maintenance,
        max_lag_hours: row.max_lag_hours,
        next_run_at: row.next_run_at,
        last_run_at: row.last_run_at,
        last_outcome: row.last_outcome,
        last_error: row.last_error,
        last_synced_at: row.last_synced_at,
        lag_secs: row.last_synced_at.map(since),
        behind,
        synced_bytes: row.synced_bytes,
        synced_files: row.synced_files,
        uploaded_bytes: row.uploaded_bytes,
    }
}

async fn load(state: &AppState, repo_id: i64) -> Result<Option<OffsiteCopyResponse>, ApiError> {
    Ok(db::offsite::get(&state.pool, repo_id)
        .await?
        .map(|row| response(row, Timestamp::now())))
}

/// Fails with `message` unless `valid`.
pub(super) fn require(valid: bool, message: &str) -> Result<(), ApiError> {
    valid
        .then_some(())
        .ok_or_else(|| ApiError::BadRequest(message.to_owned()))
}

/// Checks everything but the endpoint, which takes a lookup.
fn validate(req: &UpdateOffsiteCopyRequest) -> Result<(), ApiError> {
    let within = |text: &str, length: std::ops::RangeInclusive<usize>, extra: &str| {
        length.contains(&text.len())
            && text
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || extra.contains(c))
    };
    let printable = |text: &str| !text.is_empty() && text.chars().all(|c| c.is_ascii_graphic());
    require(
        within(&req.region, 1..=64, "-"),
        "region may only contain letters, digits and '-'",
    )?;
    require(
        within(&req.bucket, 3..=63, ".-") && !req.bucket.starts_with(['.', '-']),
        "bucket must be 3 to 63 letters, digits, '.' and '-'",
    )?;
    let is_folder = |part: &str| !part.is_empty() && !part.chars().all(|c| c == '.');
    require(
        within(&req.prefix, 1..=200, "._-/") && req.prefix.split('/').all(is_folder),
        "prefix must be a folder such as 'borg/web': letters, digits, '.', '_', '-' and '/'",
    )?;
    require(
        printable(&req.access_key_id),
        "access_key_id must not be empty or contain spaces",
    )?;
    require(
        req.secret_access_key.as_deref().is_none_or(printable),
        "secret_access_key must not be empty or contain spaces",
    )?;
    require(
        req.max_lag_hours
            .is_none_or(|hours| (1..=MAX_LAG_HOURS).contains(&hours)),
        "max_lag_hours must be between 1 and 8760",
    )?;
    shared::schedule::validate_cron(&req.cron_expression).map_err(ApiError::BadRequest)
}

/// The endpoint without a trailing slash, checked like every other URL an
/// admin has the server send requests to, except that the operator can allow
/// one on a private network.
async fn validated_endpoint(
    endpoint: &str,
    private_endpoints: PrivateEndpoints,
) -> Result<String, ApiError> {
    let (url, _) = net::validate_endpoint_url(endpoint, private_endpoints)
        .await
        .map_err(|e| ApiError::BadRequest(format!("endpoint: {e}")))?;
    let origin = url.origin().ascii_serialization();
    require(
        url.as_str().trim_end_matches('/') == origin,
        "endpoint must be only a scheme, a host and an optional port; the bucket has its own field",
    )?;
    Ok(origin)
}

#[utoipa::path(
    get,
    path = "/api/repos/{repo_id}/offsite-copy",
    tag = "Offsite copies",
    operation_id = "getOffsiteCopy",
    params(("repo_id" = i64, Path, description = "Repository ID")),
    responses(
        (status = 200, description = "The offsite copy, or null if none is set up",
            body = Option<OffsiteCopyResponse>),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden -- admin only"),
        (status = 404, description = "Repository not found"),
    )
)]
/// The repository's offsite copy: settings, last sync, lag and size (admin
/// only). The secret access key is never returned.
///
/// # Errors
///
/// Returns [`ApiError::NotFound`] if the repository does not exist.
pub async fn get_offsite_copy(
    State(state): State<AppState>,
    RequireAdmin(_admin): RequireAdmin,
    Path(repo_id): Path<i64>,
) -> Result<Json<Option<OffsiteCopyResponse>>, ApiError> {
    ensure_repo(&state, repo_id).await?;
    Ok(Json(load(&state, repo_id).await?))
}

#[utoipa::path(
    put,
    path = "/api/repos/{repo_id}/offsite-copy",
    tag = "Offsite copies",
    operation_id = "updateOffsiteCopy",
    params(("repo_id" = i64, Path, description = "Repository ID")),
    request_body = UpdateOffsiteCopyRequest,
    responses(
        (status = 200, description = "The offsite copy", body = Option<OffsiteCopyResponse>),
        (status = 400, description = "Invalid settings, or an endpoint that is not allowed"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden -- admin only"),
        (status = 404, description = "Repository not found"),
        (status = 409, description = "Another repository is copied to the same folder"),
    )
)]
/// Set up the repository's offsite copy or change it (admin only). Without a
/// `secret_access_key` the stored one is kept, unless the endpoint changes: a
/// secret is only used with the server it was entered for.
///
/// # Errors
///
/// Returns [`ApiError::BadRequest`] for settings that are not valid and
/// [`ApiError::Conflict`] if another repository uses the folder.
pub async fn update_offsite_copy(
    State(state): State<AppState>,
    RequireAdmin(admin): RequireAdmin,
    Path(repo_id): Path<i64>,
    ApiJson(req): ApiJson<UpdateOffsiteCopyRequest>,
) -> Result<Json<Option<OffsiteCopyResponse>>, ApiError> {
    ensure_repo(&state, repo_id).await?;
    borg_2::check_feature(&state.pool, repo_id, Borg1Feature::OffsiteCopy).await?;
    validate(&req)?;
    let endpoint = validated_endpoint(&req.endpoint, state.private_endpoints).await?;
    let secret_access_key_encrypted = match &req.secret_access_key {
        Some(secret) => shared::crypto::encrypt_passphrase(secret, &state.encryption_key)?,
        None => db::offsite::get(&state.pool, repo_id)
            .await?
            .filter(|row| row.endpoint == endpoint)
            .map(|row| row.secret_access_key_encrypted)
            .ok_or_else(|| {
                ApiError::BadRequest("secret_access_key is required for a new endpoint".to_owned())
            })?,
    };
    let next_run_at = if req.enabled {
        crate::maintenance::next_cron_run(&state, &req.cron_expression).await
    } else {
        None
    };
    db::offsite::save(
        &state.pool,
        repo_id,
        &OffsiteCopySettings {
            enabled: req.enabled,
            endpoint: &endpoint,
            region: &req.region,
            bucket: &req.bucket,
            prefix: &req.prefix,
            access_key_id: &req.access_key_id,
            secret_access_key_encrypted: &secret_access_key_encrypted,
            cron_expression: &req.cron_expression,
            after_maintenance: req.after_maintenance,
            max_lag_hours: req.max_lag_hours,
            next_run_at,
        },
    )
    .await?;
    tracing::info!(repo_id, by = %admin.username, %endpoint, bucket = %req.bucket, "offsite copy saved");
    changed(&state);
    Ok(Json(load(&state, repo_id).await?))
}

pub(super) fn changed(state: &AppState) {
    state
        .ui_broadcast
        .send(shared::protocol::ServerToUi::DataChanged);
}

#[utoipa::path(
    delete,
    path = "/api/repos/{repo_id}/offsite-copy",
    tag = "Offsite copies",
    operation_id = "deleteOffsiteCopy",
    params(("repo_id" = i64, Path, description = "Repository ID")),
    responses(
        (status = 204, description = "Offsite copy turned off"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden -- admin only"),
        (status = 404, description = "The repository has no offsite copy"),
    )
)]
/// Turn the offsite copy off and forget its credentials (admin only). What is
/// in the bucket stays there.
///
/// # Errors
///
/// Returns [`ApiError::NotFound`] if the repository has no offsite copy.
pub async fn delete_offsite_copy(
    State(state): State<AppState>,
    RequireAdmin(admin): RequireAdmin,
    Path(repo_id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    if !db::offsite::delete(&state.pool, repo_id).await? {
        return Err(no_offsite_copy());
    }
    tracing::info!(repo_id, by = %admin.username, "offsite copy turned off");
    changed(&state);
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    post,
    path = "/api/repos/{repo_id}/offsite-copy/run",
    tag = "Offsite copies",
    operation_id = "runOffsiteCopy",
    params(("repo_id" = i64, Path, description = "Repository ID")),
    request_body = RunOffsiteCopyRequest,
    responses(
        (status = 202, description = "Copy started"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden -- admin only"),
        (status = 404, description = "The repository has no offsite copy"),
        (status = 409, description = "A copy is already running"),
    )
)]
/// Copy the repository now (admin only). It runs in the background, behind
/// any other operation on the repository.
///
/// # Errors
///
/// Returns [`ApiError::NotFound`] if the repository has no offsite copy and
/// [`ApiError::Conflict`] while one is running.
pub async fn run_offsite_copy(
    State(state): State<AppState>,
    RequireAdmin(admin): RequireAdmin,
    Path(repo_id): Path<i64>,
    ApiJson(req): ApiJson<RunOffsiteCopyRequest>,
) -> Result<StatusCode, ApiError> {
    if db::offsite::get(&state.pool, repo_id).await?.is_none() {
        return Err(no_offsite_copy());
    }
    let running = state.repo_op_tracker.get(repo_id).await;
    if running.is_some_and(|op| op.kind == RepoOpKind::OffsiteCopy) {
        return Err(ApiError::Conflict(
            "an offsite copy of this repository is already running".to_owned(),
        ));
    }
    let lost_data = if req.accept_changes {
        LostData::Accept
    } else {
        LostData::Refuse
    };
    offsite::start(&state, repo_id, admin.username, lost_data);
    Ok(StatusCode::ACCEPTED)
}

#[cfg(test)]
pub(super) mod tests;
