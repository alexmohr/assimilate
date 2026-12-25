// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! A channel's scheduled summary report: its settings, a preview, and sending
//! one right away.

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use shared::{
    audit::AuditEvent,
    notifications::NotificationChannelResponse,
    summary_report::{ReportFrequency, SummaryReportPreview, SummaryReportSettings},
};

use super::{fetch_channel, lock_channel};
use crate::{
    AppState,
    api::{
        audit_trail::{self, Actor, AuditTarget, ClientIp},
        auth::RequireAdmin,
    },
    db,
    error::{ApiError, ApiJson},
    notifications::summary_report::{self, ReportError},
};

/// Sets when a channel sends its summary report. Its own request rather than
/// a part of the channel's: saving any other section leaves the schedule, and
/// what it has already sent, alone.
///
/// # Errors
///
/// Returns an error if:
/// - [`ApiError::BadRequest`]: the channel's transport cannot carry a report
/// - [`ApiError::NotFound`]: the requested resource does not exist
pub async fn update_report(
    State(state): State<AppState>,
    RequireAdmin(admin): RequireAdmin,
    ip: ClientIp,
    Path(id): Path<i64>,
    ApiJson(settings): ApiJson<SummaryReportSettings>,
) -> Result<Json<NotificationChannelResponse>, ApiError> {
    let mut tx = state.pool.begin().await?;
    let existing = lock_channel(&mut tx, id).await?;
    let channel_type = existing.config.channel_type();
    if settings.frequency != ReportFrequency::Off && !channel_type.carries_reports() {
        return Err(ApiError::BadRequest(format!(
            "a summary report is too long for a {} channel",
            channel_type.label()
        )));
    }
    db::summary_reports::set_report_settings(&mut *tx, id, settings).await?;
    let channel = NotificationChannelResponse::try_from(fetch_channel(&mut *tx, id).await?)?;
    tx.commit().await?;
    audit_trail::record(
        &state.pool,
        Actor::new(&admin, ip),
        Some(AuditTarget::NotificationChannel(id)),
        AuditEvent::UpdateNotificationChannel {
            name: channel.name.clone(),
            channel_type,
        },
    )
    .await;
    Ok(Json(channel))
}

/// Shows a channel's summary report as it would be sent now.
///
/// # Errors
///
/// Returns an error if:
/// - [`ApiError::NotFound`]: the requested resource does not exist
/// - [`ApiError::Database`]: what goes in the report cannot be read
pub async fn preview_report(
    State(state): State<AppState>,
    _admin: RequireAdmin,
    Path(id): Path<i64>,
) -> Result<Json<SummaryReportPreview>, ApiError> {
    summary_report::preview(&state, id)
        .await
        .map_err(report_failed)?
        .map(Json)
        .ok_or_else(|| not_found(id))
}

/// Sends a channel's summary report now, without affecting the scheduled ones.
///
/// # Errors
///
/// Returns an error if:
/// - [`ApiError::NotFound`]: the requested resource does not exist
/// - [`ApiError::AdminActionFailed`]: the channel could not deliver it
/// - [`ApiError::Database`]: what goes in the report cannot be read
pub async fn send_report(
    State(state): State<AppState>,
    _admin: RequireAdmin,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    if summary_report::send_now(&state, id)
        .await
        .map_err(report_failed)?
    {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(not_found(id))
    }
}

fn not_found(id: i64) -> ApiError {
    ApiError::NotFound(format!("channel {id} not found"))
}

fn report_failed(error: ReportError) -> ApiError {
    match error {
        ReportError::Build(error) => error,
        ReportError::Delivery(error) => ApiError::AdminActionFailed(error.to_string()),
        ReportError::Schedule(error) => ApiError::Internal(error),
    }
}

#[cfg(test)]
mod tests;
