// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use axum::{
    Json,
    extract::{Path, Query, State},
};
use serde::Deserialize;
use shared::responses::{
    DeleteFailedReportsResponse, FailedReportCountResponse, ReportListResponse, ReportResponse,
    RunEventResponse, RunStats,
};

use super::{
    auth::{AuthUser, RequireAdmin},
    helpers::{self, DomainQuery},
    read_scope::{get_visible_agent, readable_repos, require_readable_repo, require_visible_agent},
};
use crate::{AppState, db, error::ApiError};

#[cfg(test)]
mod tests {
    use shared::time::Timestamp;

    use super::*;

    fn make_row(status: shared::types::ReportStatus) -> db::ReportRow {
        db::ReportRow {
            id: 1,
            agent_id: 1,
            repo_id: 1,
            repo_name: "test-repo".to_owned(),
            schedule_id: Some(1),
            schedule_name: None,
            started_at: Timestamp::now(),
            finished_at: Timestamp::now(),
            status,
            original_size: 0,
            compressed_size: 0,
            deduplicated_size: 0,
            files_processed: 0,
            duration_secs: 0,
            error_message: None,
            warnings: vec![],
            borg_version: None,
            archive_name: None,
            borg_command: None,
            run_id: None,
            canary_passed: None,
            failed_command_source: None,
        }
    }

    #[test]
    fn row_to_report_response_passes_a_finished_status_through() {
        let row = make_row(shared::types::ReportStatus::Success);
        let resp = row_to_report_response(row, Some("myhost".to_owned()));
        assert_eq!(resp.status, shared::types::ReportStatus::Success);

        let row = make_row(shared::types::ReportStatus::Failed);
        let resp = row_to_report_response(row, Some("myhost".to_owned()));
        assert_eq!(resp.status, shared::types::ReportStatus::Failed);
    }

    // `BackupStatus` (a finished run's outcome) has no variant for these -
    // a report row still in flight must reach the client as such, not get
    // silently reported as a success it hasn't had yet. `ReportStatus` does.
    #[test]
    fn row_to_report_response_passes_an_in_flight_status_through() {
        let row = make_row(shared::types::ReportStatus::Pending);
        let resp = row_to_report_response(row, Some("myhost".to_owned()));
        assert_eq!(resp.status, shared::types::ReportStatus::Pending);

        let row = make_row(shared::types::ReportStatus::Started);
        let resp = row_to_report_response(row, Some("myhost".to_owned()));
        assert_eq!(resp.status, shared::types::ReportStatus::Started);

        let row = make_row(shared::types::ReportStatus::Cancelled);
        let resp = row_to_report_response(row, Some("myhost".to_owned()));
        assert_eq!(resp.status, shared::types::ReportStatus::Cancelled);
    }

    #[test]
    fn row_to_report_response_hostname_is_set() {
        let row = make_row(shared::types::ReportStatus::Success);
        let resp = row_to_report_response(row, Some("webserver-01".to_owned()));
        assert_eq!(resp.hostname, Some("webserver-01".to_owned()));
    }
}

pub(crate) fn row_to_report_response(
    row: db::ReportRow,
    hostname: Option<String>,
) -> ReportResponse {
    ReportResponse {
        id: row.id,
        agent_id: row.agent_id,
        repo_id: row.repo_id,
        schedule_id: row.schedule_id,
        started_at: row.started_at,
        finished_at: row.finished_at,
        status: row.status,
        stats: RunStats {
            original_size: row.original_size,
            compressed_size: row.compressed_size,
            deduplicated_size: row.deduplicated_size,
            files_processed: row.files_processed,
            duration_secs: row.duration_secs,
        },
        error_message: row.error_message,
        warnings: row.warnings,
        borg_version: row.borg_version,
        archive_name: row.archive_name,
        borg_command: row.borg_command,
        hostname,
        repo_name: Some(row.repo_name),
        schedule_name: row.schedule_name,
        run_id: row.run_id,
        canary_passed: row.canary_passed,
        failed_command_source: row.failed_command_source,
    }
}

/// Query parameters for listing backup reports.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct ListReportsQuery {
    /// Filter by target repository name.
    pub target: Option<String>,
    /// Maximum number of reports to return.
    pub limit: Option<i64>,
    /// Number of reports to skip, for paging past `limit`.
    pub offset: Option<i64>,
    /// Domain, required if the hostname is shared by multiple agents.
    pub domain: Option<String>,
}

#[utoipa::path(
    get,
    path = "/api/agents/{hostname}/reports",
    tag = "Reports",
    operation_id = "listReports",
    params(
        ("hostname" = String, Path, description = "Agent hostname"),
        ("target" = Option<String>, Query, description = "Filter by target repo name"),
        ("limit" = Option<i64>, Query, description = "Max entries to return"),
        ("offset" = Option<i64>, Query, description = "Number of reports to skip"),
        ("domain" = Option<String>, Query, description = "Required if the hostname is ambiguous"),
    ),
    responses(
        (status = 200, description = "Paged reports, with total count", body = ReportListResponse),
        (status = 401, description = "Unauthorized"),
        (status = 404, description = "Agent not found"),
        (status = 409, description = "Hostname is ambiguous; specify a domain"),
    )
)]
/// List backup reports for an agent, newest first.
///
/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn list_reports(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(hostname): Path<String>,
    Query(query): Query<ListReportsQuery>,
) -> Result<Json<ReportListResponse>, ApiError> {
    let agent = get_visible_agent(&state.pool, &auth, &hostname, query.domain.as_deref()).await?;
    let repo_ids = readable_repos(&state.pool, auth.principal())
        .await?
        .sql_ids();
    let limit = query.limit.unwrap_or(50);
    let offset = query.offset.unwrap_or(0);
    helpers::validate_pagination(limit, offset)?;
    let (rows, total) = tokio::try_join!(
        db::list_reports_for_agent(
            &state.pool,
            agent.id,
            query.target.as_deref(),
            limit,
            offset,
            repo_ids.as_deref(),
        ),
        db::count_reports_for_agent(
            &state.pool,
            agent.id,
            query.target.as_deref(),
            repo_ids.as_deref(),
        ),
    )?;
    let reports: Vec<ReportResponse> = rows
        .into_iter()
        .map(|r| row_to_report_response(r, Some(hostname.clone())))
        .collect();
    Ok(Json(ReportListResponse { reports, total }))
}

fn row_to_run_event_response(row: db::run_events::RunEventRow) -> RunEventResponse {
    RunEventResponse {
        id: row.id,
        run_id: row.run_id,
        target: row.target,
        event_type: row.event_type,
        message: row.message,
        occurred_at: row.occurred_at,
    }
}

/// Query parameters for listing a run's power-management timeline.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct ListRunEventsQuery {
    /// The target pairing's agent ID -- `run_id` alone spans every target of
    /// a multi-target schedule, so this plus `repo_id` narrows to one.
    pub agent_id: i64,
    /// The target pairing's repository ID.
    pub repo_id: i64,
}

#[utoipa::path(
    get,
    path = "/api/runs/{run_id}/events",
    tag = "Reports",
    operation_id = "listRunEvents",
    params(
        ("run_id" = String, Path, description = "Run ID, shared across one fan-out"),
        ("agent_id" = i64, Query, description = "The target pairing's agent ID"),
        ("repo_id" = i64, Query, description = "The target pairing's repository ID"),
    ),
    responses(
        (status = 200, description = "The run's power timeline", body = Vec<RunEventResponse>),
        (status = 401, description = "Unauthorized"),
        (status = 404, description = "Agent or repository not found"),
    )
)]
/// List a run's power-management timeline (reachability checks, wakes,
/// agent start/stop, shutdowns) for one target pairing, in chronological
/// order.
///
/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn list_run_events(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(run_id): Path<String>,
    Query(query): Query<ListRunEventsQuery>,
) -> Result<Json<Vec<RunEventResponse>>, ApiError> {
    require_readable_repo(&state.pool, &auth, query.repo_id).await?;
    let agent = db::get_agent_by_id(&state.pool, query.agent_id).await?;
    require_visible_agent(&state.pool, &auth, &agent).await?;
    let events =
        db::run_events::list_run_events(&state.pool, &run_id, query.agent_id, query.repo_id)
            .await?
            .into_iter()
            .map(row_to_run_event_response)
            .collect();
    Ok(Json(events))
}

#[utoipa::path(
    delete,
    path = "/api/agents/{hostname}/reports/failed",
    tag = "Reports",
    operation_id = "deleteFailedReports",
    params(
        ("hostname" = String, Path, description = "Agent hostname"),
        ("domain" = Option<String>, Query, description = "Required if the hostname is ambiguous"),
    ),
    responses(
        (status = 200, description = "Failed reports deleted", body = DeleteFailedReportsResponse),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden"),
        (status = 404, description = "Agent not found"),
        (status = 409, description = "Hostname is ambiguous; specify a domain"),
    )
)]
/// Delete all failed backup reports for an agent.
///
/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn delete_failed_reports(
    State(state): State<AppState>,
    RequireAdmin(_admin): RequireAdmin,
    Path(hostname): Path<String>,
    Query(query): Query<DomainQuery>,
) -> Result<Json<DeleteFailedReportsResponse>, ApiError> {
    let agent = db::get_agent_by_hostname(&state.pool, &hostname, query.domain.as_deref()).await?;
    let deleted = db::delete_failed_backup_reports_for_agent(&state.pool, agent.id).await?;
    Ok(Json(DeleteFailedReportsResponse { deleted }))
}

#[utoipa::path(
    get,
    path = "/api/agents/{hostname}/reports/failed/count",
    tag = "Reports",
    operation_id = "countFailedReports",
    params(
        ("hostname" = String, Path, description = "Agent hostname"),
        ("domain" = Option<String>, Query, description = "Required if the hostname is ambiguous"),
    ),
    responses(
        (status = 200, description = "Failed report count", body = FailedReportCountResponse),
        (status = 401, description = "Unauthorized"),
        (status = 404, description = "Agent not found"),
        (status = 409, description = "Hostname is ambiguous; specify a domain"),
    )
)]
/// Count an agent's failed backup reports, unbounded by the report list's own
/// pagination window - the true number a "clean up failed backups"
/// confirmation is about to delete.
///
/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn count_failed_reports(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(hostname): Path<String>,
    Query(query): Query<DomainQuery>,
) -> Result<Json<FailedReportCountResponse>, ApiError> {
    let agent = get_visible_agent(&state.pool, &auth, &hostname, query.domain.as_deref()).await?;
    let repo_ids = readable_repos(&state.pool, auth.principal())
        .await?
        .sql_ids();
    let count =
        db::count_failed_backup_reports_for_agent(&state.pool, agent.id, repo_ids.as_deref())
            .await?;
    Ok(Json(FailedReportCountResponse { count }))
}
