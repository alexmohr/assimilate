// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The protection score of each host, and the finding a low one makes.

use axum::{Json, extract::State};
use shared::{
    protection::{HostProtection, ProtectionFix, RuleOutcome},
    responses::{DashboardDestinationResponse, DashboardFindingResponse},
    time::Timestamp,
    types::{FindingKind, FindingSeverity, FindingStatus},
};

use super::{
    auth::AuthUser,
    permissions::administers_every_repo,
    read_scope::{ReadScope, readable_repos, visible_agents},
    restore_tests::visible_targets,
    stats::finding_reason,
};
use crate::{
    AppState,
    db::{self, restore_tests::TargetTests},
    error::ApiError,
    protection::{Escrow, Facts, Viewer, assess},
    server_backup::status,
};

/// Below this score a host needs attention.
const LOW_SCORE: u32 = 50;

/// The protection of every host `auth` may see, worked out from the schedules
/// and repositories they may see and from nothing else. `tests` are the
/// restore tests they may see.
pub(super) async fn visible_protection(
    state: &AppState,
    auth: &AuthUser,
    tests: &[TargetTests],
    now: Timestamp,
) -> Result<Vec<HostProtection>, ApiError> {
    let pool = &state.pool;
    let (hosts, targets, checks, timezone) = tokio::try_join!(
        db::protection::hosts(pool),
        db::protection::targets(pool),
        db::repo_checks::list(pool),
        db::get_schedule_timezone(pool),
    )?;
    let (repos, agents, sees_databases) = tokio::try_join!(
        readable_repos(pool, auth.principal()),
        visible_agents(pool, auth.principal()),
        administers_every_repo(pool, auth),
    )?;
    let escrow = escrow(state, sees_databases).await?;
    let targets: Vec<_> = targets
        .into_iter()
        .filter(|t| repos.allows(t.repo_id))
        .collect();
    let facts = Facts {
        targets: &targets,
        tests,
        checks: &checks,
        escrow,
        viewer: Viewer {
            sees_every_repo: repos == ReadScope::All,
            sees_databases,
        },
        now,
        timezone: &timezone,
    };
    Ok(hosts
        .iter()
        .filter(|host| agents.allows(host.agent_id))
        .map(|host| assess(host, &facts))
        .collect())
}

/// What the user may know about how the server is backed up, which like its page
/// is for admins only.
async fn escrow(state: &AppState, admin: bool) -> Result<Escrow, ApiError> {
    if !admin {
        return Ok(Escrow::Hidden);
    }
    let reliability = status::reliability(state).await?;
    Ok(reliability.map_or(Escrow::Unavailable, |(health, kit)| {
        Escrow::ServerBackup(health, kit)
    }))
}

#[utoipa::path(
    get,
    path = "/api/protection",
    tag = "Statistics",
    operation_id = "listHostProtection",
    description = "The protection score of every host, with the rules behind it. A user who may \
                   not see every repository gets a score that only speaks for those they see.",
    responses(
        (status = 200, description = "The hosts by name", body = Vec<HostProtection>),
        (status = 401, description = "Unauthorized"),
    )
)]
/// # Errors
///
/// Returns [`ApiError::Database`] if a database query fails.
pub async fn list_host_protection(
    State(state): State<AppState>,
    auth: AuthUser,
) -> Result<Json<Vec<HostProtection>>, ApiError> {
    let tests = visible_targets(&state, &auth).await?;
    visible_protection(&state, &auth, &tests, Timestamp::now())
        .await
        .map(Json)
}

/// The finding for a host with a low score. One without a schedule has a
/// finding that says so already. The missing rules are part of its id, so that
/// dismissing it does not hide the next thing that goes missing.
pub(super) fn low_score_finding(host: &HostProtection) -> Option<DashboardFindingResponse> {
    let score = host.score.filter(|score| *score < LOW_SCORE)?;
    let missing: Vec<_> = host
        .rules
        .iter()
        .filter(|result| result.outcome == RuleOutcome::Missing)
        .collect();
    if missing
        .iter()
        .any(|result| result.fix == Some(ProtectionFix::NewSchedule))
    {
        return None;
    }
    let rules: Vec<String> = missing.iter().map(|r| r.rule.to_string()).collect();
    let details: Vec<&str> = missing.iter().map(|r| r.detail.as_str()).collect();
    let reason = format!("Protection score {score}: {}", details.join("; "));
    Some(DashboardFindingResponse {
        id: format!("agent:{}:protection:{}", host.agent_id, rules.join(",")),
        kind: FindingKind::LowProtectionScore,
        severity: FindingSeverity::Info,
        status: FindingStatus::Warning,
        hostname: Some(host.hostname.clone()),
        schedule_id: None,
        schedule_name: None,
        repo_id: None,
        repo_name: None,
        reason: finding_reason(Some(&reason), "Low protection score"),
        occurred_at: None,
        deadline: None,
        destination: DashboardDestinationResponse::Host {
            hostname: host.hostname.clone(),
        },
    })
}

#[cfg(test)]
mod tests;
