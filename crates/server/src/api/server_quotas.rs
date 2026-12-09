// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use serde::Deserialize;
use shared::{
    audit::{AuditEvent, QuotaLimits},
    responses::ServerQuotaResponse,
    types::QuotaAction,
};

use super::{
    audit_trail::{self, Actor, ClientIp},
    auth::RequireAdmin,
};
use crate::{
    AppState, db,
    error::{ApiError, ApiJson},
};

impl From<db::server_quota::ServerQuotaWithUsage> for ServerQuotaResponse {
    fn from(row: db::server_quota::ServerQuotaWithUsage) -> Self {
        match row.quota {
            Some(quota) => Self {
                ssh_host: row.ssh_host,
                repo_count: row.repo_count,
                total_deduplicated_size: row.total_deduplicated_size,
                configured: true,
                warn_bytes: quota.warn_bytes,
                critical_bytes: quota.critical_bytes,
                warn_action: quota.warn_action,
                critical_action: quota.critical_action,
                enabled: quota.enabled,
                updated_at: Some(quota.updated_at),
            },
            None => Self {
                ssh_host: row.ssh_host,
                repo_count: row.repo_count,
                total_deduplicated_size: row.total_deduplicated_size,
                configured: false,
                warn_bytes: None,
                critical_bytes: None,
                warn_action: QuotaAction::default(),
                critical_action: QuotaAction::default(),
                enabled: false,
                updated_at: None,
            },
        }
    }
}

/// Request payload for creating or updating a server-level quota.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct UpsertServerQuotaRequest {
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

impl From<UpsertServerQuotaRequest> for QuotaLimits {
    fn from(req: UpsertServerQuotaRequest) -> Self {
        Self {
            warn_bytes: req.warn_bytes,
            critical_bytes: req.critical_bytes,
            warn_action: req.warn_action,
            critical_action: req.critical_action,
            enabled: req.enabled,
        }
    }
}

#[utoipa::path(
    get,
    path = "/api/server-quotas",
    tag = "Quota",
    operation_id = "listServerQuotas",
    responses(
        (status = 200, description = "Server quotas", body = Vec<ServerQuotaResponse>),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden"),
    )
)]
/// List every SSH host hosting a repo, with usage and quota configuration.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn list_server_quotas(
    State(state): State<AppState>,
    RequireAdmin(_admin): RequireAdmin,
) -> Result<Json<Vec<ServerQuotaResponse>>, ApiError> {
    let rows = db::server_quota::list_server_quotas_with_usage(&state.pool)
        .await
        .map_err(ApiError::Database)?;

    Ok(Json(rows.into_iter().map(Into::into).collect()))
}

#[utoipa::path(
    put,
    path = "/api/server-quotas/{ssh_host}",
    tag = "Quota",
    operation_id = "upsertServerQuota",
    params(("ssh_host" = String, Path, description = "SSH host shared by one or more repos")),
    request_body = UpsertServerQuotaRequest,
    responses(
        (status = 200, description = "Server quota configuration", body = ServerQuotaResponse),
        (status = 400, description = "Invalid thresholds"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden"),
    )
)]
/// Create or update the quota configuration for an SSH host. Each change is
/// recorded in the audit log.
///
/// # Errors
///
/// Returns an error if:
/// - [`ApiError::BadRequest`]: a threshold is negative, or the warning
///   threshold exceeds the critical one
/// - [`ApiError::Database`]: the database query fails
/// - [`ApiError::NotFound`]: the requested resource does not exist
pub async fn upsert_server_quota(
    State(state): State<AppState>,
    RequireAdmin(admin): RequireAdmin,
    ip: ClientIp,
    Path(ssh_host): Path<String>,
    ApiJson(req): ApiJson<UpsertServerQuotaRequest>,
) -> Result<Json<ServerQuotaResponse>, ApiError> {
    let limits = QuotaLimits::from(req).validate()?;
    db::server_quota::upsert_server_quota(
        &state.pool,
        &ssh_host,
        limits.warn_bytes,
        limits.critical_bytes,
        limits.warn_action,
        limits.critical_action,
        limits.enabled,
    )
    .await
    .map_err(ApiError::Database)?;
    audit_trail::record(
        &state.pool,
        Actor::new(&admin, ip),
        None,
        AuditEvent::SetServerQuota {
            ssh_host: ssh_host.clone(),
            limits,
        },
    )
    .await;

    let total_deduplicated_size =
        db::server_quota::total_deduplicated_size_for_ssh_host(&state.pool, &ssh_host, None)
            .await
            .map_err(ApiError::Database)?;
    let repo_count = db::server_quota::repo_count_for_ssh_host(&state.pool, &ssh_host)
        .await
        .map_err(ApiError::Database)?;
    let quota = db::server_quota::get_server_quota(&state.pool, &ssh_host)
        .await
        .map_err(ApiError::Database)?
        .ok_or_else(|| ApiError::NotFound(format!("server quota for {ssh_host} not found")))?;

    let response: ServerQuotaResponse = db::server_quota::ServerQuotaWithUsage {
        ssh_host,
        repo_count,
        total_deduplicated_size,
        quota: Some(quota),
    }
    .into();

    Ok(Json(response))
}

#[utoipa::path(
    delete,
    path = "/api/server-quotas/{ssh_host}",
    tag = "Quota",
    operation_id = "deleteServerQuota",
    params(("ssh_host" = String, Path, description = "SSH host shared by one or more repos")),
    responses(
        (status = 204, description = "Server quota deleted"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden"),
        (status = 404, description = "Quota not configured"),
    )
)]
/// Remove the quota configuration for an SSH host, recording the removal in
/// the audit log.
///
/// # Errors
///
/// Returns an error if:
/// - [`ApiError::Database`]: the database query fails
/// - [`ApiError::NotFound`]: the requested resource does not exist
pub async fn delete_server_quota(
    State(state): State<AppState>,
    RequireAdmin(admin): RequireAdmin,
    ip: ClientIp,
    Path(ssh_host): Path<String>,
) -> Result<StatusCode, ApiError> {
    let deleted = db::server_quota::delete_server_quota(&state.pool, &ssh_host)
        .await
        .map_err(ApiError::Database)?;

    if !deleted {
        return Err(ApiError::NotFound(format!(
            "server quota for {ssh_host} not found"
        )));
    }
    audit_trail::record(
        &state.pool,
        Actor::new(&admin, ip),
        None,
        AuditEvent::DeleteServerQuota { ssh_host },
    )
    .await;
    Ok(StatusCode::NO_CONTENT)
}
