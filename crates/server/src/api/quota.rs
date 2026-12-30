// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use axum::{
    Json,
    extract::{Path, State},
};
use serde::Deserialize;
use shared::{
    audit::{AuditEvent, InvalidQuotaLimits, QuotaLimits},
    borg::Borg1Feature,
    responses::RepoQuotaResponse,
    types::QuotaAction,
};

use super::{
    audit_trail::{self, Actor, AuditTarget, ClientIp},
    auth::{AuthUser, RequireAdmin},
};
use crate::{
    AppState, borg_2, db,
    error::{ApiError, ApiJson},
};

impl From<db::quota::RepoQuota> for RepoQuotaResponse {
    fn from(q: db::quota::RepoQuota) -> Self {
        Self {
            repo_id: q.repo_id,
            warn_bytes: q.warn_bytes,
            critical_bytes: q.critical_bytes,
            warn_action: q.warn_action,
            critical_action: q.critical_action,
            enabled: q.enabled,
            updated_at: q.updated_at,
        }
    }
}

/// Request payload for creating or updating a repository quota.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct UpsertQuotaRequest {
    /// Warning threshold in bytes.
    pub warn_bytes: Option<i64>,
    /// Critical threshold in bytes.
    pub critical_bytes: Option<i64>,
    /// Action to take when warning threshold is reached.
    #[serde(default)]
    pub warn_action: QuotaAction,
    /// Action to take when critical threshold is reached.
    #[serde(default)]
    pub critical_action: QuotaAction,
    /// Whether the quota is enabled.
    pub enabled: bool,
}

impl From<UpsertQuotaRequest> for QuotaLimits {
    fn from(req: UpsertQuotaRequest) -> Self {
        Self {
            warn_bytes: req.warn_bytes,
            critical_bytes: req.critical_bytes,
            warn_action: req.warn_action,
            critical_action: req.critical_action,
            enabled: req.enabled,
        }
    }
}

impl From<InvalidQuotaLimits> for ApiError {
    fn from(error: InvalidQuotaLimits) -> Self {
        Self::BadRequest(error.to_string())
    }
}

/// Reading a quota's configuration is for those who read every repository: an
/// admin and a holder of **View All Repos**.
async fn require_operator_or_admin(state: &AppState, auth: &AuthUser) -> Result<(), ApiError> {
    let effective =
        crate::api::principal::effective_permissions(&state.pool, auth.principal()).await?;
    if crate::api::principal::reads_every_repo(auth.principal(), &effective) {
        return Ok(());
    }

    Err(ApiError::Forbidden("operator access required".to_owned()))
}

#[utoipa::path(
    get,
    path = "/api/repos/{id}/quota",
    tag = "Quota",
    operation_id = "getRepoQuota",
    params(("id" = i64, Path, description = "Repository ID")),
    responses(
        (status = 200, description = "Quota configuration", body = RepoQuotaResponse),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden"),
        (status = 404, description = "Quota not configured"),
    )
)]
/// Get a repository quota configuration.
///
/// # Errors
///
/// Returns [`ApiError::NotFound`] if the requested resource does not exist.
pub async fn get_quota(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(repo_id): Path<i64>,
) -> Result<Json<RepoQuotaResponse>, ApiError> {
    require_operator_or_admin(&state, &auth).await?;

    let quota: RepoQuotaResponse = db::quota::get_quota(&state.pool, repo_id)
        .await?
        .ok_or_else(|| ApiError::NotFound(format!("quota for repo {repo_id} not found")))?
        .into();

    Ok(Json(quota))
}

#[utoipa::path(
    put,
    path = "/api/repos/{id}/quota",
    tag = "Quota",
    operation_id = "upsertRepoQuota",
    params(("id" = i64, Path, description = "Repository ID")),
    request_body = UpsertQuotaRequest,
    responses(
        (status = 200, description = "Quota configuration", body = RepoQuotaResponse),
        (status = 400, description = "Invalid thresholds"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden"),
    )
)]
/// Create or update a repository quota configuration.
///
/// A quota's critical action can block a repository's backups or disable its
/// schedules, so only an admin may change one, and each change is recorded in
/// the audit log.
///
/// # Errors
///
/// Returns [`ApiError::Forbidden`] if the caller is not an admin,
/// [`ApiError::BadRequest`] if a threshold is negative or the warning threshold
/// exceeds the critical one, or an error if the underlying operation fails.
pub async fn upsert_quota(
    State(state): State<AppState>,
    RequireAdmin(admin): RequireAdmin,
    ip: ClientIp,
    Path(repo_id): Path<i64>,
    ApiJson(req): ApiJson<UpsertQuotaRequest>,
) -> Result<Json<RepoQuotaResponse>, ApiError> {
    borg_2::check_feature(&state.pool, repo_id, Borg1Feature::Quota).await?;
    let limits = QuotaLimits::from(req).validate()?;
    let quota: RepoQuotaResponse = db::quota::upsert_quota(
        &state.pool,
        repo_id,
        limits.warn_bytes,
        limits.critical_bytes,
        limits.warn_action,
        limits.critical_action,
        limits.enabled,
    )
    .await?
    .into();

    audit_trail::record(
        &state.pool,
        Actor::new(&admin, ip),
        Some(AuditTarget::Repo(repo_id)),
        AuditEvent::SetRepoQuota { limits },
    )
    .await;

    Ok(Json(quota))
}
