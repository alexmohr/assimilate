// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Whether the server's backups and its recovery kit can be relied on.

use std::collections::HashSet;

use futures_util::future::join_all;
use shared::{
    responses::{DashboardDestinationResponse, DashboardFindingResponse},
    server_backup::{
        RecoveryKitState, RecoveryKitStatusResponse, ServerBackupHealth, ServerBackupRefusal,
        ServerBackupRepoResponse, ServerBackupResponse, ServerBackupRunResponse,
    },
    time::Timestamp,
    types::{DeploymentMode, FindingKind, FindingSeverity, FindingStatus},
};

use super::{kit, quota};
use crate::{
    AppState,
    api::stats::run_deadline_after,
    db::{
        self,
        server_backup::{DestinationRow, RunRow, SettingsRow},
    },
    error::ApiError,
};

/// How many runs the status lists.
const RECENT_RUNS: i64 = 20;

/// What the settings, the runs and the kit add up to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Assessment {
    /// Whether the backups can be relied on.
    health: ServerBackupHealth,
    /// When the chosen repository that waited longest was last backed up into.
    last_success_at: Option<Timestamp>,
    /// Whether the recovery kit can be relied on.
    kit: RecoveryKitState,
}

/// Whether every chosen repository holds a backup from within the schedule's
/// interval before `now`.
fn health(
    settings: &SettingsRow,
    chosen: &[&DestinationRow],
    now: Timestamp,
    timezone: &jiff::tz::TimeZone,
) -> ServerBackupHealth {
    if chosen.iter().all(|repo| repo.last_success_at.is_none()) {
        return ServerBackupHealth::NeverBackedUp;
    }
    let current = chosen.iter().all(|repo| {
        repo.last_success_at
            .and_then(|last| run_deadline_after(&settings.cron_expression, last, timezone))
            .is_some_and(|deadline| now <= deadline)
    });
    if current {
        ServerBackupHealth::Current
    } else {
        ServerBackupHealth::Stale
    }
}

/// Compares the last exported kit with what one exported now would hold.
async fn kit_state(
    state: &AppState,
    settings: &SettingsRow,
    repo_ids: &[i64],
) -> Result<RecoveryKitState, ApiError> {
    let Some(exported) = &settings.kit_fingerprint else {
        return Ok(RecoveryKitState::Missing);
    };
    let contents = kit::contents(
        &state.pool,
        &state.encryption_key,
        &state.secret_key,
        repo_ids,
    )
    .await?;
    Ok(
        if kit::fingerprint(&contents, &state.encryption_key) == *exported {
            RecoveryKitState::Current
        } else {
            RecoveryKitState::Outdated
        },
    )
}

async fn assess_rows(
    state: &AppState,
    settings: &SettingsRow,
    destinations: &[DestinationRow],
) -> Result<Assessment, ApiError> {
    let chosen: Vec<&DestinationRow> = destinations.iter().filter(|repo| repo.selected).collect();
    let timezone = db::get_schedule_timezone(&state.pool)
        .await
        .unwrap_or(jiff::tz::TimeZone::UTC);
    let repo_ids: Vec<i64> = chosen.iter().map(|repo| repo.repo_id).collect();
    Ok(Assessment {
        health: health(settings, &chosen, Timestamp::now(), &timezone),
        last_success_at: chosen.iter().filter_map(|repo| repo.last_success_at).min(),
        kit: kit_state(state, settings, &repo_ids).await?,
    })
}

fn finding(
    id: String,
    kind: FindingKind,
    status: FindingStatus,
    reason: &str,
    occurred_at: Option<Timestamp>,
) -> DashboardFindingResponse {
    DashboardFindingResponse {
        id,
        kind,
        severity: FindingSeverity::Warning,
        status,
        hostname: None,
        schedule_id: None,
        schedule_name: None,
        repo_id: None,
        repo_name: None,
        reason: reason.to_owned(),
        occurred_at,
        deadline: None,
        destination: DashboardDestinationResponse::ServerBackup,
    }
}

/// A finding's ID with the time it is about, so that dismissing it does not
/// dismiss the next one of its kind.
fn dated(id: &str, at: Option<Timestamp>) -> String {
    at.map_or_else(|| id.to_owned(), |at| format!("{id}:{}", at.strftime("%s")))
}

/// Whether the server's backups and the kit that opens them can be relied on,
/// or `None` for the desktop app, which has no page to set them up on.
///
/// # Errors
///
/// Returns an [`ApiError`] if the settings or a repository cannot be read.
pub async fn reliability(
    state: &AppState,
) -> Result<Option<(ServerBackupHealth, RecoveryKitState)>, ApiError> {
    match state.deployment_mode {
        DeploymentMode::Server => {}
        DeploymentMode::Desktop => return Ok(None),
    }
    let settings = db::server_backup::get_settings(&state.pool).await?;
    let destinations = db::server_backup::list_destinations(&state.pool).await?;
    let assessment = assess_rows(state, &settings, &destinations).await?;
    Ok(Some((assessment.health, assessment.kit)))
}

/// What the dashboard asks an admin to look at: a server without a recent
/// backup, and backups nobody could open. The desktop app has neither: it has
/// no page to set them up on.
///
/// # Errors
///
/// Returns an [`ApiError`] if the settings or a repository cannot be read.
pub async fn findings<S: std::hash::BuildHasher + Sync>(
    state: &AppState,
    dismissed: &HashSet<String, S>,
) -> Result<Vec<DashboardFindingResponse>, ApiError> {
    match state.deployment_mode {
        DeploymentMode::Server => {}
        DeploymentMode::Desktop => return Ok(Vec::new()),
    }
    let settings = db::server_backup::get_settings(&state.pool).await?;
    let destinations = db::server_backup::list_destinations(&state.pool).await?;
    let assessment = assess_rows(state, &settings, &destinations).await?;
    let last = assessment.last_success_at;
    let backup = match assessment.health {
        ServerBackupHealth::Current => None,
        ServerBackupHealth::NeverBackedUp => Some(finding(
            "server-backup:never".to_owned(),
            FindingKind::ServerBackupMissing,
            FindingStatus::Warning,
            "The server itself has never been backed up",
            None,
        )),
        ServerBackupHealth::Stale => Some(finding(
            dated("server-backup:stale", last),
            FindingKind::ServerBackupMissing,
            FindingStatus::Overdue,
            "The server itself has not been backed up recently",
            last,
        )),
    };
    let exported = settings.kit_exported_at;
    let kit = match assessment.kit {
        // Without a backup there is nothing yet a kit could open.
        _ if last.is_none() => None,
        RecoveryKitState::Current => None,
        RecoveryKitState::Missing => Some(finding(
            "server-backup:kit-missing".to_owned(),
            FindingKind::RecoveryKitMissing,
            FindingStatus::Warning,
            "No recovery kit was exported, so the server's backups cannot be opened without it",
            None,
        )),
        RecoveryKitState::Outdated => Some(finding(
            dated("server-backup:kit-outdated", exported),
            FindingKind::RecoveryKitMissing,
            FindingStatus::Warning,
            "The recovery kit no longer fits the server backup; export a new one",
            exported,
        )),
    };
    Ok([backup, kit]
        .into_iter()
        .flatten()
        .filter(|finding| !dismissed.contains(&finding.id))
        .collect())
}

async fn repo_response(state: &AppState, row: DestinationRow) -> ServerBackupRepoResponse {
    let over_quota = if row.selected {
        quota::block(state, row.repo_id).await
    } else {
        None
    };
    ServerBackupRepoResponse {
        repo_id: row.repo_id,
        name: row.name,
        encryption: row.encryption,
        selected: row.selected,
        refused: ServerBackupRefusal::of(row.encryption),
        shared_with: row.shared_with,
        append_only: row.append_only,
        last_success_at: row.last_success_at,
        over_quota,
    }
}

fn run_response(row: RunRow) -> ServerBackupRunResponse {
    ServerBackupRunResponse {
        id: row.id,
        repo_id: row.repo_id,
        repo_name: row.repo_name,
        started_at: row.started_at,
        finished_at: row.finished_at,
        outcome: row.outcome,
        archive_name: row.archive_name,
        size_bytes: row.size_bytes,
        error: row.error,
    }
}

/// The server backup's settings, destinations and latest runs.
///
/// # Errors
///
/// Returns an [`ApiError`] if any of them cannot be read.
pub async fn response(state: &AppState) -> Result<ServerBackupResponse, ApiError> {
    // In this order, because a backup may end in between: it records each run
    // before it is over, and a repository's last success comes from its runs.
    // So whatever is read as over here also counts in what is read after it.
    let running = state.server_backup.is_running();
    let runs = db::server_backup::list_runs(&state.pool, RECENT_RUNS).await?;
    let settings = db::server_backup::get_settings(&state.pool).await?;
    let destinations = db::server_backup::list_destinations(&state.pool).await?;
    let assessment = assess_rows(state, &settings, &destinations).await?;
    Ok(ServerBackupResponse {
        enabled: settings.enabled,
        cron_expression: settings.cron_expression,
        keep_daily: settings.keep_daily,
        keep_weekly: settings.keep_weekly,
        keep_monthly: settings.keep_monthly,
        next_run_at: settings.next_run_at,
        running,
        health: assessment.health,
        recovery_kit: RecoveryKitStatusResponse {
            state: assessment.kit,
            exported_at: settings.kit_exported_at,
        },
        repos: join_all(
            destinations
                .into_iter()
                .map(|row| repo_response(state, row)),
        )
        .await,
        runs: runs.into_iter().map(run_response).collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo(last_success_at: Option<&str>) -> DestinationRow {
        DestinationRow {
            repo_id: 1,
            name: "offsite".to_owned(),
            encryption: shared::types::BorgEncryption::Repokey,
            selected: true,
            append_only: false,
            shared_with: Vec::new(),
            last_success_at: last_success_at.map(|at| at.parse().unwrap()),
        }
    }

    fn health_of(last_successes: &[Option<&str>]) -> ServerBackupHealth {
        let settings = SettingsRow {
            enabled: true,
            cron_expression: "0 3 * * *".to_owned(),
            keep_daily: 7,
            keep_weekly: 4,
            keep_monthly: 6,
            next_run_at: None,
            kit_exported_at: None,
            kit_fingerprint: None,
        };
        let repos: Vec<DestinationRow> = last_successes.iter().map(|at| repo(*at)).collect();
        health(
            &settings,
            &repos.iter().collect::<Vec<_>>(),
            "2026-12-26T12:00:00Z".parse().unwrap(),
            &jiff::tz::TimeZone::UTC,
        )
    }

    #[test]
    fn every_chosen_repository_needs_a_recent_backup() {
        let recent = Some("2026-12-26T03:01:00Z");
        let old = Some("2026-12-25T03:01:00Z");
        for (repos, expected) in [
            (&[][..], ServerBackupHealth::NeverBackedUp),
            (&[None], ServerBackupHealth::NeverBackedUp),
            (&[None, None], ServerBackupHealth::NeverBackedUp),
            (&[recent], ServerBackupHealth::Current),
            (&[recent, recent], ServerBackupHealth::Current),
            (&[old], ServerBackupHealth::Stale),
            (&[recent, old], ServerBackupHealth::Stale),
            (&[recent, None], ServerBackupHealth::Stale),
        ] {
            assert_eq!(health_of(repos), expected, "{repos:?}");
        }
    }
}
