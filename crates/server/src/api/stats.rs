// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use std::collections::HashSet;

use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use serde::Deserialize;
use shared::{
    responses::{
        CalendarDayResponse, CalendarEventResponse, DashboardAgentLinkResponse,
        DashboardDestinationResponse, DashboardFindingResponse, DashboardOperationResponse,
        DashboardOverviewResponse, DashboardProtectionCoverageResponse,
        DashboardRepositoryCapacityResponse, DashboardSummaryCountersResponse,
        DashboardSummaryResponse, DashboardUpcomingScheduleResponse, HealthResponse,
        StorageRepoEntryResponse, StorageTrendByRepoEntryResponse, StorageTrendEntryResponse,
        TrendEntryResponse,
    },
    restore_test::RestoreTestState,
    time::{Date, Timestamp},
    types::{AcknowledgedFilter, FindingKind, FindingSeverity, FindingStatus, ReportStatus},
};

use super::{
    auth::{AuthUser, RequireAdmin},
    helpers::{Days, PageLimit},
    permissions::{administers_every_repo, check_repo_permission},
    principal,
    read_scope::{
        readable_repos, require_readable_repo, visible_agent_hostnames, visible_agents,
        visible_schedules,
    },
};
use crate::{AppState, borg_failure, db, error::ApiError};

/// Computes `(part / total) * 100.0` without using `as` casts.
///
/// Uses integer division scaled by 10000 to maintain precision for display percentages.
fn percentage_of(part: i64, total: i64) -> f64 {
    if total == 0 {
        return 0.0;
    }
    let scaled = part.saturating_mul(10_000).checked_div(total).unwrap_or(0);
    f64::from(i32::try_from(scaled).unwrap_or(10_000)) / 100.0
}

/// Upper bound, in characters, for a finding reason sourced from an
/// agent-supplied message.
///
/// Borg failure output can run to kilobytes of stderr, and a finding renders as
/// a single dashboard row, so an uncapped message lets one finding stretch the
/// Needs Attention panel without limit. The untruncated text stays available on
/// the activity record the finding links to.
const MAX_FINDING_REASON_CHARS: usize = 200;

/// Normalizes a message into a bounded, single-line
/// finding reason, falling back to `fallback` when no usable message exists.
pub(super) fn finding_reason(message: Option<&str>, fallback: &str) -> String {
    let message = message
        .unwrap_or_default()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if message.is_empty() {
        return fallback.to_owned();
    }
    let mut chars = message.chars();
    let short: String = chars.by_ref().take(MAX_FINDING_REASON_CHARS).collect();
    if chars.next().is_some() {
        format!("{short}...")
    } else {
        short
    }
}

/// Query parameters for filtering the activity feed.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct ActivityQuery {
    /// Maximum number of entries to return, across the whole result set
    /// (1 to 1000).
    #[schema(value_type = Option<i64>)]
    pub limit: Option<PageLimit>,
    /// Return entries from the last N days (1 to 3650).
    #[schema(value_type = Option<i64>)]
    pub days: Option<Days>,
    /// Maximum number of runs to return *per schedule*, instead of entries
    /// across the whole result set. A run is every report sharing a `run_id`
    /// (one per target of a multi-agent schedule), so all of a run's reports
    /// are returned together. Only applies when `days` is also set; a plain
    /// `limit` would let one frequently-running schedule's reports crowd out
    /// every row belonging to a less-frequent one in the ranked window.
    /// 1 to 1000.
    #[schema(value_type = Option<i64>)]
    pub limit_per_schedule: Option<PageLimit>,
    /// Filter by activity category.
    pub category: Option<String>,
    /// Filter by repository ID.
    pub repo_id: Option<i64>,
    /// Filter by agent hostname.
    pub hostname: Option<String>,
    /// Filter by schedule ID.
    pub schedule_id: Option<i64>,
    /// Filter by run ID.
    pub run_id: Option<String>,
    /// Which acknowledgment state to return. Defaults to every entry; the
    /// Activity Log asks for `unacknowledged` so a reviewed problem drops out
    /// of the feed.
    #[serde(default)]
    pub acknowledged: AcknowledgedFilter,
    /// Return only this one report, whatever its acknowledgment; every other
    /// filter is ignored. A link to one run uses it to open a run that is
    /// not on the feed's first page.
    pub report_id: Option<i64>,
}

/// Health status of a repository's storage quota.
#[derive(Debug, Clone, Copy, PartialEq, Eq, strum_macros::IntoStaticStr)]
#[strum(serialize_all = "lowercase")]
pub enum DashboardQuotaStatus {
    /// No quota is configured for this repository.
    Unconfigured,
    /// Usage is below the warning threshold.
    Healthy,
    /// Usage is at or above the warning threshold.
    Warning,
    /// Usage is at or above the critical threshold.
    Critical,
}

impl DashboardQuotaStatus {
    fn as_str(self) -> &'static str {
        (&self).into()
    }
}

#[utoipa::path(
    get,
    path = "/api/stats/dashboard-overview",
    tag = "Statistics",
    operation_id = "getDashboardOverview",
    responses(
        (status = 200, description = "Dashboard overview", body = DashboardOverviewResponse),
        (status = 401, description = "Unauthorized"),
    )
)]
/// Get actionable dashboard state.
///
/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn dashboard_overview(
    State(state): State<AppState>,
    auth: AuthUser,
) -> Result<Json<DashboardOverviewResponse>, ApiError> {
    let restore_tests = super::restore_tests::visible_targets(&state, &auth).await?;
    let checks = db::dashboard::check_targets(&state.pool).await?;
    let (targets, hosts, upcoming, repositories, dismissed, repos, agents) = tokio::try_join!(
        db::dashboard::targets(&state.pool),
        db::dashboard::eligible_hosts(&state.pool),
        db::dashboard::upcoming_schedules(&state.pool),
        db::dashboard::repositories(&state.pool),
        db::dashboard::dismissed_finding_ids(&state.pool, auth.user_id),
        readable_repos(&state.pool, auth.principal()),
        visible_agents(&state.pool, auth.principal()),
    )?;
    let visible =
        |t: &db::dashboard::TargetRow| repos.allows(t.repo_id) && agents.allows(t.agent_id);
    let targets: Vec<_> = targets.into_iter().filter(visible).collect();
    // Check and verify schedules are due and wait for their agents like any
    // other, but protect nothing.
    let scheduled: Vec<_> = targets
        .iter()
        .cloned()
        .chain(checks.into_iter().filter(visible))
        .collect();
    let hosts: Vec<_> = hosts
        .into_iter()
        .filter(|h| agents.allows(h.agent_id))
        .collect();
    let upcoming: Vec<_> = upcoming
        .into_iter()
        .filter(|u| repos.allows(u.repo_id))
        .collect();
    let sees_detail = administers_every_repo(&state.pool, &auth).await?;
    // A quota is for whoever reads every repository, as in the repository
    // list. Anyone else is shown the repository as if it had none.
    let sees_quotas = principal::reads_every_repo(
        auth.principal(),
        &principal::effective_permissions(&state.pool, auth.principal()).await?,
    );
    let repositories: Vec<_> = repositories
        .into_iter()
        .filter(|r| repos.allows(r.repo_id))
        .map(|r| db::dashboard::RepositoryRow {
            quota_enabled: r.quota_enabled.filter(|_| sees_quotas),
            warn_bytes: r.warn_bytes.filter(|_| sees_quotas),
            critical_bytes: r.critical_bytes.filter(|_| sees_quotas),
            import_error: r
                .import_error
                .map(|error| borg_failure::for_reader(error, sees_detail)),
            ..r
        })
        .collect();
    let connected: HashSet<i64> = state
        .registry
        .connected_agents()
        .await
        .into_iter()
        .collect();
    let timezone = db::get_schedule_timezone(&state.pool).await?;
    let now = Timestamp::now();
    let due_soon = now.checked_add(shared::time::hours(2)).unwrap_or(now);

    let hosts_protection =
        super::protection::visible_protection(&state, &auth, &restore_tests, now).await?;
    let mut findings = dashboard_findings(
        &scheduled,
        &restore_tests,
        &hosts,
        &repositories,
        &connected,
        now,
        due_soon,
        &timezone,
        &dismissed,
    );
    findings.extend(
        hosts_protection
            .iter()
            .filter_map(super::protection::low_score_finding)
            .filter(|finding| !dismissed.contains(&finding.id)),
    );
    if sees_detail {
        findings.extend(crate::server_backup::status::findings(&state, &dismissed).await?);
    }
    findings.sort_by_key(|finding| severity_rank(finding.severity));
    let running_operations = dashboard_running_operations(&targets);
    let protection = dashboard_protection_coverage(&targets, &hosts);
    let upcoming_schedules = dashboard_upcoming_schedules(upcoming, &scheduled, &connected);

    let total_storage_bytes = repositories.iter().map(|repo| repo.deduplicated_size).sum();
    let repository_capacity = repositories.iter().map(repository_capacity).collect();

    Ok(Json(DashboardOverviewResponse {
        summary: DashboardSummaryCountersResponse {
            protected_hosts: protection.protected_hosts,
            eligible_hosts: protection.eligible_hosts,
            needs_attention: findings.len(),
            running_operations: running_operations.len(),
            total_storage_bytes,
        },
        findings,
        protection,
        running_operations,
        upcoming_schedules,
        repository_capacity,
    }))
}

#[allow(
    clippy::too_many_arguments,
    reason = "grouping these into a struct would obscure the call site more than it would clarify \
              it; all params are single-use scalars/refs from the caller's own locals"
)]
fn dashboard_findings(
    targets: &[db::dashboard::TargetRow],
    tests: &[db::restore_tests::TargetTests],
    hosts: &[db::dashboard::EligibleAgentRow],
    repositories: &[db::dashboard::RepositoryRow],
    connected: &HashSet<i64>,
    now: Timestamp,
    due_soon: Timestamp,
    timezone: &jiff::tz::TimeZone,
    dismissed: &HashSet<String>,
) -> Vec<DashboardFindingResponse> {
    let mut findings = targets
        .iter()
        .filter(|target| target.schedule_enabled)
        .filter_map(|target| target_finding(target, connected, now, due_soon, timezone))
        .collect::<Vec<_>>();
    findings.extend(
        tests
            .iter()
            .filter_map(|tests| restore_test_finding(tests, now)),
    );

    findings.extend(
        hosts
            .iter()
            .filter(|host| host.enabled_assignment_count.unwrap_or(0) == 0)
            .map(|host| DashboardFindingResponse {
                id: format!("agent:{}:unassigned", host.agent_id),
                kind: FindingKind::HostUnassigned,
                severity: FindingSeverity::Warning,
                status: FindingStatus::Warning,
                hostname: Some(host.hostname.clone()),
                schedule_id: None,
                schedule_name: None,
                repo_id: None,
                repo_name: None,
                reason: "No enabled backup schedule is assigned".to_owned(),
                occurred_at: None,
                deadline: None,
                destination: DashboardDestinationResponse::Host {
                    hostname: host.hostname.clone(),
                },
            }),
    );

    for repo in repositories {
        if repo.enabled_schedule_count.unwrap_or(0) == 0 {
            findings.push(repository_finding(
                repo,
                FindingKind::RepositoryUnscheduled,
                FindingSeverity::Warning,
                FindingStatus::Warning,
                "No enabled backup schedule uses this repository",
            ));
        }
        match repository_quota_status(repo) {
            DashboardQuotaStatus::Critical => findings.push(repository_finding(
                repo,
                FindingKind::RepositoryQuotaCritical,
                FindingSeverity::Critical,
                FindingStatus::Failed,
                "Repository storage is at or above its critical quota",
            )),
            DashboardQuotaStatus::Warning => findings.push(repository_finding(
                repo,
                FindingKind::RepositoryQuotaWarning,
                FindingSeverity::Warning,
                FindingStatus::Warning,
                "Repository storage is at or above its warning quota",
            )),
            DashboardQuotaStatus::Unconfigured | DashboardQuotaStatus::Healthy => {}
        }
        if repo.import_error.is_some() {
            findings.push(repository_finding(
                repo,
                FindingKind::RepositoryImportFailed,
                FindingSeverity::Critical,
                FindingStatus::Failed,
                &finding_reason(repo.import_error.as_deref(), "Repository import failed"),
            ));
        }
    }
    findings.sort_by_key(|finding| severity_rank(finding.severity));
    findings.retain(|finding| !dismissed.contains(&finding.id));
    findings
}

fn dashboard_running_operations(
    targets: &[db::dashboard::TargetRow],
) -> Vec<DashboardOperationResponse> {
    targets
        .iter()
        .filter_map(|target| {
            let (Some(report_id), Some(started_at), Some(true)) = (
                target.latest_report_id,
                target.latest_started_at,
                target.latest_started,
            ) else {
                return None;
            };
            Some(DashboardOperationResponse {
                report_id,
                status: FindingStatus::Running,
                hostname: target.hostname.clone(),
                agent_id: target.agent_id,
                schedule_id: target.schedule_id,
                schedule_name: target.schedule_name.clone().unwrap_or_default(),
                repo_id: target.repo_id,
                repo_name: target.repo_name.clone(),
                started_at,
                destination: DashboardDestinationResponse::Activity { report_id },
            })
        })
        .collect::<Vec<_>>()
}

fn dashboard_protection_coverage(
    targets: &[db::dashboard::TargetRow],
    hosts: &[db::dashboard::EligibleAgentRow],
) -> DashboardProtectionCoverageResponse {
    let protected_hosts = hosts
        .iter()
        .filter(|host| host.successful_enabled_assignment_count.unwrap_or(0) > 0)
        .count();
    let protected_hosts = i64::try_from(protected_hosts).unwrap_or(i64::MAX);
    let eligible_hosts = i64::try_from(hosts.len()).unwrap_or(i64::MAX);
    let protected_agent_links = hosts
        .iter()
        .filter(|host| host.successful_enabled_assignment_count.unwrap_or(0) > 0)
        .map(agent_link)
        .collect();
    let unassigned_agents = hosts
        .iter()
        .filter(|host| host.enabled_assignment_count.unwrap_or(0) == 0)
        .map(agent_link)
        .collect();
    let disabled_only_agents = hosts
        .iter()
        .filter(|host| {
            host.enabled_assignment_count.unwrap_or(0) == 0
                && host.disabled_assignment_count.unwrap_or(0) > 0
        })
        .map(agent_link)
        .collect();
    let never_succeeded_targets = targets
        .iter()
        .filter(|target| target.schedule_enabled && target.last_success_at.is_none())
        .count();
    let never_succeeded_targets = i64::try_from(never_succeeded_targets).unwrap_or(i64::MAX);
    let never_succeeded_agent_ids = targets
        .iter()
        .filter(|target| target.schedule_enabled && target.last_success_at.is_none())
        .map(|target| target.agent_id)
        .collect::<HashSet<_>>();
    let never_succeeded_agents = hosts
        .iter()
        .filter(|host| never_succeeded_agent_ids.contains(&host.agent_id))
        .map(agent_link)
        .collect();

    DashboardProtectionCoverageResponse {
        protected_hosts,
        eligible_hosts,
        protected_agent_links,
        unassigned_agents,
        never_succeeded_targets,
        never_succeeded_agents,
        disabled_only_agents,
    }
}

fn dashboard_upcoming_schedules(
    upcoming: Vec<db::dashboard::UpcomingScheduleRow>,
    targets: &[db::dashboard::TargetRow],
    connected: &HashSet<i64>,
) -> Vec<DashboardUpcomingScheduleResponse> {
    upcoming
        .into_iter()
        .map(|schedule| {
            let offline_target_count = targets
                .iter()
                .filter(|target| target.schedule_id == schedule.schedule_id)
                .filter(|target| !connected.contains(&target.agent_id))
                .count();
            DashboardUpcomingScheduleResponse {
                schedule_id: schedule.schedule_id,
                schedule_name: schedule.schedule_name.unwrap_or_default(),
                repo_id: schedule.repo_id,
                repo_name: schedule.repo_name,
                next_run_at: schedule.next_run_at.unwrap_or_default(),
                target_count: schedule.target_count.unwrap_or(0),
                offline_target_count,
            }
        })
        .collect()
}

/// How long after a scheduled run may pass before the target counts as
/// overdue - enough slack that a run merely starting late is not a finding.
const RUN_GRACE: shared::time::SignedDuration = shared::time::minutes(30);

/// When the run following `after` stops being merely late and leaves the
/// target overdue, per `cron_expression`.
///
/// The single definition of "overdue", shared by the dashboard's Needs
/// Attention finding, the health endpoint and the `/metrics` overdue gauge, so
/// they cannot end up disagreeing about whether the same target is late.
///
/// Returns `None` for a cron expression that will not parse, which keeps a
/// malformed schedule from being reported as overdue forever.
pub(crate) fn run_deadline_after(
    cron_expression: &str,
    after: Timestamp,
    timezone: &jiff::tz::TimeZone,
) -> Option<Timestamp> {
    shared::schedule::calculate_next_run(cron_expression, after, timezone)
        .ok()
        .and_then(|expected| expected.checked_add(RUN_GRACE))
}

/// Whether an acknowledgment on the target's latest report still speaks for
/// the schedule's own overdue state.
///
/// Reviewing a run settles what was known when that run finished; it does not
/// sign off on the target's future. So the overdue and never-succeeded
/// findings are muted only until the run that should have followed the
/// reviewed one comes and goes without a report - after that the target is
/// overdue on a new cycle and says so again.
///
/// The bound matters because nothing clears `latest_acknowledged` but a fresh
/// report: unbounded, a host that went silent right after an acknowledged
/// failure would drop off the Needs Attention panel permanently, which is the
/// one outcome the panel exists to prevent. A target with no reviewed report
/// to date from is therefore not covered either - the findings show.
fn acknowledgment_covers_schedule(
    target: &db::dashboard::TargetRow,
    now: Timestamp,
    timezone: &jiff::tz::TimeZone,
) -> bool {
    if target.latest_acknowledged != Some(true) {
        return false;
    }
    target
        .latest_finished_at
        .and_then(|reviewed| run_deadline_after(&target.cron_expression, reviewed, timezone))
        .is_some_and(|covered_until| now <= covered_until)
}

/// When `target` went overdue, if it has: its latest success is older than
/// its schedule allows, and nobody has just reviewed a failure that explains
/// it. The dashboard and the summary reports share this rule.
pub(crate) fn overdue_since(
    target: &db::dashboard::TargetRow,
    now: Timestamp,
    timezone: &jiff::tz::TimeZone,
) -> Option<Timestamp> {
    target
        .last_success_at
        .and_then(|success| run_deadline_after(&target.cron_expression, success, timezone))
        .filter(|deadline| now > *deadline)
        .filter(|_| !acknowledgment_covers_schedule(target, now, timezone))
}

/// Whether `target`'s schedule has run without the target ever succeeding,
/// and nobody has just reviewed why.
pub(crate) fn never_succeeded(
    target: &db::dashboard::TargetRow,
    now: Timestamp,
    timezone: &jiff::tz::TimeZone,
) -> bool {
    target.last_success_at.is_none()
        && target.schedule_last_run_at.is_some()
        && !acknowledgment_covers_schedule(target, now, timezone)
}

fn target_finding(
    target: &db::dashboard::TargetRow,
    connected: &HashSet<i64>,
    now: Timestamp,
    due_soon: Timestamp,
    timezone: &jiff::tz::TimeZone,
) -> Option<DashboardFindingResponse> {
    if target.latest_started == Some(true) {
        return None;
    }

    // Only a warning or failed run can carry an acknowledgment, so this is
    // true exactly when someone has already reviewed this target's latest
    // problem. The findings that describe that report - the failure and the
    // warning - stay muted until the next run files a fresh report.
    let latest_acknowledged = target.latest_acknowledged == Some(true);

    let overdue_since = overdue_since(target, now, timezone);

    let (kind, severity, status, reason, occurred_at, deadline, destination) =
        if target.latest_failed == Some(true) && !latest_acknowledged {
            (
                FindingKind::BackupFailed,
                FindingSeverity::Critical,
                FindingStatus::Failed,
                finding_reason(target.latest_message.as_deref(), "Latest backup failed"),
                target.latest_finished_at,
                None,
                DashboardDestinationResponse::Activity {
                    report_id: target.latest_report_id?,
                },
            )
        } else if overdue_since.is_some() {
            (
                FindingKind::ScheduleTargetOverdue,
                FindingSeverity::Critical,
                FindingStatus::Overdue,
                "No successful backup completed in the expected cron window".to_owned(),
                target.last_success_at,
                overdue_since,
                DashboardDestinationResponse::Schedule {
                    schedule_id: target.schedule_id,
                },
            )
        } else if target.latest_warning == Some(true) && !latest_acknowledged {
            (
                FindingKind::BackupWarning,
                FindingSeverity::Warning,
                FindingStatus::Warning,
                finding_reason(
                    target.latest_message.as_deref(),
                    "Latest backup completed with warnings",
                ),
                target.latest_finished_at,
                None,
                DashboardDestinationResponse::Activity {
                    report_id: target.latest_report_id?,
                },
            )
        } else if never_succeeded(target, now, timezone) {
            (
                FindingKind::ScheduleTargetNeverSucceeded,
                FindingSeverity::Critical,
                FindingStatus::NeverSucceeded,
                "This enabled schedule target has run but never succeeded".to_owned(),
                target.latest_finished_at,
                target.next_run_at,
                DashboardDestinationResponse::Schedule {
                    schedule_id: target.schedule_id,
                },
            )
        } else if target
            .next_run_at
            .is_some_and(|deadline| deadline >= now && deadline <= due_soon)
            && !connected.contains(&target.agent_id)
        {
            (
                FindingKind::HostOfflineDueSoon,
                FindingSeverity::Warning,
                FindingStatus::OfflineDueSoon,
                "Agent is offline and this schedule is due within two hours".to_owned(),
                None,
                target.next_run_at,
                DashboardDestinationResponse::Host {
                    hostname: target.hostname.clone(),
                },
            )
        } else {
            return None;
        };

    Some(DashboardFindingResponse {
        id: format!("target:{}:{}:{kind}", target.schedule_id, target.agent_id),
        kind,
        severity,
        status,
        hostname: Some(target.hostname.clone()),
        schedule_id: Some(target.schedule_id),
        schedule_name: target.schedule_name.clone(),
        repo_id: Some(target.repo_id),
        repo_name: Some(target.repo_name.clone()),
        reason,
        occurred_at,
        deadline,
        destination,
    })
}

/// A failed or stale restore test of a schedule that runs.
fn restore_test_finding(
    tests: &db::restore_tests::TargetTests,
    now: Timestamp,
) -> Option<DashboardFindingResponse> {
    if !tests.schedule_enabled {
        return None;
    }
    let (kind, severity, status, reason, occurred_at) =
        match crate::restore_tests::state_of(tests, now) {
            RestoreTestState::Failed => (
                FindingKind::RestoreTestFailed,
                FindingSeverity::Critical,
                FindingStatus::Failed,
                finding_reason(
                    tests.last_error.as_deref(),
                    "The latest restore test did not get every file back",
                ),
                tests.last_finished_at,
            ),
            RestoreTestState::Stale => (
                FindingKind::RestoreTestStale,
                FindingSeverity::Warning,
                FindingStatus::Overdue,
                finding_reason(
                    tests.last_error.as_deref(),
                    "No restore test has passed for more than two intervals",
                ),
                tests.verified_at,
            ),
            RestoreTestState::Verified | RestoreTestState::Pending => return None,
        };
    Some(DashboardFindingResponse {
        id: format!(
            "restore-test:{}:{}:{}:{kind}",
            tests.schedule_id, tests.agent_id, tests.repo_id
        ),
        kind,
        severity,
        status,
        hostname: Some(tests.hostname.clone()),
        schedule_id: Some(tests.schedule_id),
        schedule_name: Some(tests.schedule_name.clone()),
        repo_id: Some(tests.repo_id),
        repo_name: Some(tests.repo_name.clone()),
        reason,
        occurred_at,
        deadline: None,
        destination: DashboardDestinationResponse::Schedule {
            schedule_id: tests.schedule_id,
        },
    })
}

fn agent_link(host: &db::dashboard::EligibleAgentRow) -> DashboardAgentLinkResponse {
    DashboardAgentLinkResponse {
        agent_id: host.agent_id,
        hostname: host.hostname.clone(),
    }
}

fn repository_finding(
    repo: &db::dashboard::RepositoryRow,
    kind: FindingKind,
    severity: FindingSeverity,
    status: FindingStatus,
    reason: &str,
) -> DashboardFindingResponse {
    DashboardFindingResponse {
        id: format!("repository:{}:{}", repo.repo_id, kind),
        kind,
        severity,
        status,
        hostname: None,
        schedule_id: None,
        schedule_name: None,
        repo_id: Some(repo.repo_id),
        repo_name: Some(repo.repo_name.clone()),
        reason: reason.to_owned(),
        occurred_at: repo.last_synced_at,
        deadline: None,
        destination: DashboardDestinationResponse::Repository {
            repo_id: repo.repo_id,
        },
    }
}

fn severity_rank(severity: FindingSeverity) -> u8 {
    match severity {
        FindingSeverity::Critical => 0,
        FindingSeverity::Warning => 1,
        FindingSeverity::Info => 2,
    }
}

/// Where `repo` stands against its own quota.
pub(crate) fn repository_quota_status(repo: &db::dashboard::RepositoryRow) -> DashboardQuotaStatus {
    if repo.quota_enabled != Some(true) {
        return DashboardQuotaStatus::Unconfigured;
    }
    if repo
        .critical_bytes
        .is_some_and(|limit| repo.deduplicated_size >= limit)
    {
        return DashboardQuotaStatus::Critical;
    }
    if repo
        .warn_bytes
        .is_some_and(|limit| repo.deduplicated_size >= limit)
    {
        return DashboardQuotaStatus::Warning;
    }
    DashboardQuotaStatus::Healthy
}

fn repository_capacity(repo: &db::dashboard::RepositoryRow) -> DashboardRepositoryCapacityResponse {
    let quota_bytes = repo.critical_bytes.or(repo.warn_bytes);
    let quota_utilization_percent = quota_bytes
        .filter(|limit| *limit > 0)
        .map(|limit| percentage_of(repo.deduplicated_size, limit));
    DashboardRepositoryCapacityResponse {
        repo_id: repo.repo_id,
        repo_name: repo.repo_name.clone(),
        deduplicated_size: repo.deduplicated_size,
        quota_bytes,
        quota_utilization_percent,
        quota_status: repository_quota_status(repo).as_str().to_owned(),
        storage_change_bytes: None,
        threshold_estimate: None,
    }
}

#[utoipa::path(
    get,
    path = "/api/stats/summary",
    tag = "Statistics",
    operation_id = "getDashboardSummary",
    responses(
        (status = 200, description = "Dashboard summary", body = DashboardSummaryResponse),
        (status = 401, description = "Unauthorized"),
    )
)]
/// Get dashboard summary statistics.
///
/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn summary(
    State(state): State<AppState>,
    auth: AuthUser,
) -> Result<Json<DashboardSummaryResponse>, ApiError> {
    let repo_ids = readable_repos(&state.pool, auth.principal())
        .await?
        .sql_ids();
    let agents = visible_agents(&state.pool, auth.principal()).await?;
    let agent_ids = agents.sql_ids();
    let row =
        db::get_dashboard_summary(&state.pool, repo_ids.as_deref(), agent_ids.as_deref()).await?;
    let breakdown = db::get_storage_breakdown(&state.pool, repo_ids.as_deref()).await?;
    let online_agents = state
        .registry
        .connected_agents()
        .await
        .into_iter()
        .filter(|id| agents.allows(*id))
        .count();

    let total_storage = row.total_storage_bytes;
    let storage_by_repo = breakdown
        .into_iter()
        .map(|b| {
            let percentage = if total_storage > 0 {
                percentage_of(b.deduplicated_size, total_storage)
            } else {
                0.0
            };
            StorageRepoEntryResponse {
                name: b.name,
                compressed_size: b.compressed_size,
                deduplicated_size: b.deduplicated_size,
                percentage,
            }
        })
        .collect();

    Ok(Json(DashboardSummaryResponse {
        online_agents,
        total_agents: row.total_agents,
        total_repos: row.total_repos,
        last_backup_at: row.last_backup_at,
        next_backup_at: row.next_backup_at,
        last_backup_schedule_id: row.last_backup_schedule_id,
        last_backup_repo_id: row.last_backup_repo_id,
        last_backup_archive_name: row.last_backup_archive_name,
        next_backup_schedule_id: row.next_backup_schedule_id,
        active_schedules: row.active_schedules,
        total_schedules: row.total_schedules,
        total_storage_bytes: row.total_storage_bytes,
        success_30d: row.success_30d,
        failed_30d: row.failed_30d,
        total_30d: row.total_30d,
        storage_by_repo,
        last_failure_at: row.last_failure_at,
        last_warning_at: row.last_warning_at,
        last_failure_schedule_id: row.last_failure_schedule_id,
        last_warning_schedule_id: row.last_warning_schedule_id,
        last_failure_message: row.last_failure_message,
        last_warning_message: row.last_warning_message,
        last_failure_repo_id: row.last_failure_repo_id,
        last_warning_repo_id: row.last_warning_repo_id,
        last_failure_repo_name: row.last_failure_repo_name,
        last_warning_repo_name: row.last_warning_repo_name,
        last_failure_schedule_name: row.last_failure_schedule_name,
        last_warning_schedule_name: row.last_warning_schedule_name,
    }))
}

#[utoipa::path(
    get,
    path = "/api/stats/storage",
    tag = "Statistics",
    operation_id = "getStorageStats",
    responses(
        (status = 200, description = "Storage stats", body = Vec<crate::db::StorageStatRow>),
        (status = 401, description = "Unauthorized"),
    )
)]
/// Get per-repo storage statistics.
///
/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn storage(
    State(state): State<AppState>,
    auth: AuthUser,
) -> Result<Json<Vec<db::StorageStatRow>>, ApiError> {
    let repo_ids = readable_repos(&state.pool, auth.principal())
        .await?
        .sql_ids();
    let rows = db::get_storage_stats(&state.pool, repo_ids.as_deref()).await?;
    Ok(Json(rows))
}

#[utoipa::path(
    get,
    path = "/api/stats/schedule-counts",
    tag = "Statistics",
    operation_id = "getScheduleCountsByAgent",
    responses(
        (
            status = 200,
            description = "Schedule counts by agent",
            body = Vec<crate::db::ScheduleCountByAgent>,
        ),
        (status = 401, description = "Unauthorized"),
    )
)]
/// Get schedule counts per agent.
///
/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn schedule_counts(
    State(state): State<AppState>,
    auth: AuthUser,
) -> Result<Json<Vec<db::ScheduleCountByAgent>>, ApiError> {
    let agents = visible_agents(&state.pool, auth.principal()).await?;
    let counts = db::get_schedule_counts_by_agent(&state.pool)
        .await?
        .into_iter()
        .filter(|count| agents.allows(count.agent_id))
        .collect();
    Ok(Json(counts))
}

#[utoipa::path(
    get,
    path = "/api/stats/storage-breakdown",
    tag = "Statistics",
    operation_id = "getStorageBreakdown",
    responses(
        (status = 200, description = "Storage breakdown", body = Vec<StorageRepoEntryResponse>),
        (status = 401, description = "Unauthorized"),
    )
)]
/// Get per-repo storage breakdown (sourced from borg info).
///
/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn storage_breakdown(
    State(state): State<AppState>,
    auth: AuthUser,
) -> Result<Json<Vec<StorageRepoEntryResponse>>, ApiError> {
    let repo_ids = readable_repos(&state.pool, auth.principal())
        .await?
        .sql_ids();
    let breakdown = db::get_storage_breakdown(&state.pool, repo_ids.as_deref()).await?;

    let total: i64 = breakdown.iter().map(|b| b.deduplicated_size).sum();
    let entries = breakdown
        .into_iter()
        .map(|b| {
            let percentage = if total > 0 {
                percentage_of(b.deduplicated_size, total)
            } else {
                0.0
            };
            StorageRepoEntryResponse {
                name: b.name,
                compressed_size: b.compressed_size,
                deduplicated_size: b.deduplicated_size,
                percentage,
            }
        })
        .collect();

    Ok(Json(entries))
}

#[utoipa::path(
    get,
    path = "/api/stats/activity",
    tag = "Statistics",
    operation_id = "getActivity",
    params(
        ("limit" = Option<i64>, Query,
            description = "Max entries, across the whole result set (1 to 1000)"),
        ("days" = Option<i64>, Query, description = "Return entries from last N days (1 to 3650)"),
        ("limit_per_schedule" = Option<i64>, Query,
            description = "Max runs (with all their reports) per schedule (1 to 1000); needs days"),
        ("repo_id" = Option<i64>, Query, description = "Filter by repository ID"),
        ("hostname" = Option<String>, Query, description = "Filter by agent hostname"),
        ("schedule_id" = Option<i64>, Query, description = "Filter by schedule ID"),
        ("run_id" = Option<String>, Query, description = "Filter by run ID"),
    ),
    responses(
        (status = 200, description = "Activity feed", body = Vec<crate::db::ActivityRow>),
        (status = 400, description = "A limit or days value is out of range"),
        (status = 401, description = "Unauthorized"),
    )
)]
/// Get backup activity feed.
///
/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn activity(
    State(state): State<AppState>,
    auth: AuthUser,
    Query(query): Query<ActivityQuery>,
) -> Result<Json<Vec<db::ActivityRow>>, ApiError> {
    let repo_ids = readable_repos(&state.pool, auth.principal())
        .await?
        .sql_ids();
    if let Some(id) = query.report_id {
        // One run by id, whatever its acknowledgment: the other filters are
        // ignored, so a link to an old or acknowledged run still opens.
        let filters = db::ActivityFeedFilters {
            report_id: Some(id),
            repo_ids: repo_ids.as_deref(),
            ..db::ActivityFeedFilters::default()
        };
        return Ok(Json(db::get_activity_feed(&state.pool, 1, filters).await?));
    }
    let filters = db::ActivityFeedFilters {
        repo_id: query.repo_id,
        hostname: query.hostname.as_deref(),
        schedule_id: query.schedule_id,
        run_id: query.run_id.as_deref(),
        acknowledged: query.acknowledged,
        report_id: None,
        repo_ids: repo_ids.as_deref(),
    };
    let rows = if let Some(days) = query.days {
        let per_schedule = query.limit_per_schedule.map(PageLimit::get);
        db::get_activity_feed_days(&state.pool, days.get(), per_schedule, filters).await?
    } else {
        let limit = query.limit.map_or(20, PageLimit::get);
        db::get_activity_feed(&state.pool, limit, filters).await?
    };
    Ok(Json(rows))
}

#[utoipa::path(
    post,
    path = "/api/stats/activity/{id}/acknowledge",
    tag = "Statistics",
    operation_id = "acknowledgeActivityEntry",
    params(("id" = i64, Path, description = "Backup report ID")),
    responses(
        (status = 204, description = "Acknowledged"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden"),
        (status = 404, description = "Not found"),
        (status = 422, description = "Report is not a warning or failed run"),
    )
)]
/// Acknowledge a backup run's warning or failure in the activity feed. Shared
/// across every user, like the report itself.
///
/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn acknowledge_activity_entry(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    let repo_id = db::get_ackable_backup_report_repo_id(&state.pool, id).await?;
    check_repo_permission(&state.pool, &auth, repo_id, |p| p.can_modify_schedules).await?;
    db::set_backup_report_acknowledged(&state.pool, id, true).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    delete,
    path = "/api/stats/activity/{id}/acknowledge",
    tag = "Statistics",
    operation_id = "unacknowledgeActivityEntry",
    params(("id" = i64, Path, description = "Backup report ID")),
    responses(
        (status = 204, description = "Unacknowledged"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden"),
        (status = 404, description = "Not found"),
    )
)]
/// Clear a previously acknowledged backup run.
///
/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn unacknowledge_activity_entry(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    let repo_id = db::get_backup_report_repo_id(&state.pool, id).await?;
    check_repo_permission(&state.pool, &auth, repo_id, |p| p.can_modify_schedules).await?;
    db::set_backup_report_acknowledged(&state.pool, id, false).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Counts of acknowledgeable entries, used both for what a bulk acknowledge
/// just muted and for what is still outstanding.
#[derive(Debug, Clone, Copy, serde::Serialize, utoipa::ToSchema)]
pub struct AcknowledgementCountsResponse {
    /// Warning/failed backup reports.
    pub backup_reports: i64,
    /// Warning/failed system events.
    pub system_events: i64,
}

/// Upper bound on a bulk acknowledge's `days` window, in days. Roughly a
/// century - far past any retention policy, and small enough that
/// `make_interval` cannot overflow on a nonsense value.
const MAX_ACKNOWLEDGE_WINDOW_DAYS: i64 = 36_500;

/// Which slice of the activity feed a bulk acknowledge -- and the count that
/// gates its button -- applies to.
///
/// Empty means "everything outstanding", what the Activity Log's own
/// Acknowledge all asks for. The dashboard's Backup stats panel shows one
/// repository over one window, so it passes the same selectors here and clears
/// exactly the failures it was counting rather than every failure on the
/// server.
#[derive(Debug, Default, Deserialize, utoipa::ToSchema)]
pub struct BulkAcknowledgeQuery {
    /// Only backup reports for this repository.
    pub repo_id: Option<i64>,
    /// Only backup reports started within the last N days.
    pub days: Option<i64>,
}

impl BulkAcknowledgeQuery {
    /// Whether the caller asked for everything, rather than one slice of the
    /// feed.
    ///
    /// System events belong to no repository and to no backup window, so a
    /// filtered request leaves them alone: a "clear what this panel shows"
    /// button must not silently retire a failed repository sync nobody has
    /// looked at.
    const fn is_unfiltered(&self) -> bool {
        self.repo_id.is_none() && self.days.is_none()
    }

    /// The database-side filter, with `days` clamped into a range
    /// `make_interval` can represent. A negative window matches nothing, which
    /// is the safe direction for a nonsense value: it acknowledges less than
    /// asked, never more.
    fn filters(&self) -> db::BulkAcknowledgeFilters {
        db::BulkAcknowledgeFilters {
            repo_id: self.repo_id,
            days: self
                .days
                .map(|days| i32::try_from(days.clamp(0, MAX_ACKNOWLEDGE_WINDOW_DAYS)).unwrap_or(0)),
        }
    }
}

/// How far a bulk acknowledge reaches for one caller: the repositories whose
/// outstanding reports they may acknowledge, and whether they may acknowledge
/// the (repository-less) system events.
struct AcknowledgeScope {
    repos: Vec<i64>,
    system_events: bool,
}

/// Resolves that reach once, so the "what is outstanding" and "acknowledge it
/// all" endpoints can never disagree about what the caller is allowed to
/// touch.
///
/// Mirrors `check_repo_permission(.., |p| p.can_modify_schedules)` exactly:
/// `can_delete_repo` (what `RequireAdmin` checks; for a restricted token only
/// with every repository permission, see `principal::administers_repos`)
/// clears everything, otherwise a repo needs a `can_modify_schedules` grant,
/// the user's own or a group's.
/// `can_view_all_repos` deliberately does not widen this - it only ever
/// synthesises a view-only permission, which fails that check.
///
/// Reading the user's permissions in one query keeps this to a bounded number
/// of round trips rather than one per candidate repository. The caller's
/// permissions and the candidate list do not depend on each other, so they are
/// fetched concurrently; only a non-admin needs the third query, and it cannot
/// start until `can_delete_repo` has ruled out the bypass. Both bulk endpoints
/// call this, and `/activity/outstanding` runs on every Activity Log load.
async fn acknowledge_scope(
    pool: &sqlx::PgPool,
    auth: &AuthUser,
) -> Result<AcknowledgeScope, ApiError> {
    let (effective, candidates) = tokio::try_join!(
        crate::api::principal::effective_permissions(pool, auth.principal()),
        db::repos_with_unacknowledged_reports(pool),
    )?;

    if crate::api::principal::administers_repos(auth.principal(), &effective) {
        return Ok(AcknowledgeScope {
            repos: candidates,
            system_events: true,
        });
    }

    let granted: HashSet<i64> =
        crate::api::principal::effective_repo_permissions(pool, auth.principal())
            .await?
            .into_iter()
            .filter(|permission| permission.can_modify_schedules)
            .map(|permission| permission.repo_id)
            .collect();

    Ok(AcknowledgeScope {
        repos: candidates
            .into_iter()
            .filter(|repo_id| granted.contains(repo_id))
            .collect(),
        system_events: false,
    })
}

#[utoipa::path(
    get,
    path = "/api/stats/activity/outstanding",
    tag = "Statistics",
    operation_id = "getOutstandingAcknowledgements",
    params(
        ("repo_id" = Option<i64>, Query, description = "Only count reports for this repository"),
        ("days" = Option<i64>, Query, description = "Only count reports from the last N days"),
    ),
    responses(
        (status = 200, description = "Counts still awaiting acknowledgement",
            body = AcknowledgementCountsResponse),
        (status = 401, description = "Unauthorized"),
    )
)]
/// How much this caller could still acknowledge, regardless of any filter the
/// Activity Log happens to be showing.
///
/// The feed itself is paged and filtered, so counting what is on screen would
/// hide the "Acknowledge all" button precisely when a narrow filter is
/// hiding the problems it exists to clear. This reports the same set that
/// endpoint would act on, including the `repo_id`/`days` narrowing a caller
/// asks for here - a panel scoped to one repository and window gates its
/// button on what a bulk acknowledge would clear *for that panel*.
///
/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn outstanding_acknowledgements(
    State(state): State<AppState>,
    auth: AuthUser,
    Query(query): Query<BulkAcknowledgeQuery>,
) -> Result<Json<AcknowledgementCountsResponse>, ApiError> {
    let scope = acknowledge_scope(&state.pool, &auth).await?;
    let include_system_events = scope.system_events && query.is_unfiltered();
    // Two independent counts, and this runs on every Activity Log load, so
    // they go together rather than one after the other. A caller who cannot
    // acknowledge system events issues no query for them at all.
    let (backup_reports, system_events) = tokio::try_join!(
        db::count_unacknowledged_reports_in_repos(&state.pool, &scope.repos, query.filters()),
        async {
            if include_system_events {
                db::count_unacknowledged_system_events(&state.pool).await
            } else {
                Ok(0)
            }
        },
    )?;

    Ok(Json(AcknowledgementCountsResponse {
        backup_reports,
        system_events,
    }))
}

#[utoipa::path(
    post,
    path = "/api/stats/activity/acknowledge-all",
    tag = "Statistics",
    params(
        ("repo_id" = Option<i64>, Query,
            description = "Only acknowledge reports for this repository"),
        ("days" = Option<i64>, Query,
            description = "Only acknowledge reports from the last N days"),
    ),
    responses(
        (status = 200, description = "Counts of what was acknowledged",
            body = AcknowledgementCountsResponse),
        (status = 401, description = "Unauthorized"),
    )
)]
/// Acknowledge every outstanding warning or failure at once, or just the ones
/// in the repository and window the caller names.
///
/// Backup reports are acknowledged only for repositories the caller may
/// already acknowledge one-by-one, so this can never mute more than the
/// per-entry endpoint would. System events are not repo-scoped, so only an
/// admin acknowledges those, and only on an unfiltered call; for anyone else
/// they are left untouched rather than failing the whole call.
///
/// Both writes share one transaction, so a call the client sees fail leaves
/// nothing half-acknowledged.
///
/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn acknowledge_all_activity(
    State(state): State<AppState>,
    auth: AuthUser,
    Query(query): Query<BulkAcknowledgeQuery>,
) -> Result<Json<AcknowledgementCountsResponse>, ApiError> {
    let scope = acknowledge_scope(&state.pool, &auth).await?;
    let include_system_events = scope.system_events && query.is_unfiltered();
    let (backup_reports, system_events) = db::acknowledge_all_outstanding(
        &state.pool,
        &scope.repos,
        include_system_events,
        query.filters(),
    )
    .await?;

    Ok(Json(AcknowledgementCountsResponse {
        backup_reports: i64::try_from(backup_reports).unwrap_or(i64::MAX),
        system_events: i64::try_from(system_events).unwrap_or(i64::MAX),
    }))
}

#[utoipa::path(
    post,
    path = "/api/stats/system-events/{id}/acknowledge",
    tag = "Statistics",
    operation_id = "acknowledgeSystemEvent",
    params(("id" = i64, Path, description = "System event ID")),
    responses(
        (status = 204, description = "Acknowledged"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden -- admin only"),
        (status = 404, description = "Not found"),
        (status = 422, description = "Event type reports nothing to review"),
    )
)]
/// Acknowledge a system event that reports a problem - a failed periodic
/// repository sync, an auto-disabled schedule, a locked account.
///
/// System events are global rather than repository-scoped, so unlike a backup
/// report there is no per-repo permission to check against; acknowledging one
/// is admin-only.
///
/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn acknowledge_system_event(
    State(state): State<AppState>,
    RequireAdmin(_admin): RequireAdmin,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    db::get_acknowledgeable_system_event_type(&state.pool, id).await?;
    db::set_system_event_acknowledged(&state.pool, id, true).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    delete,
    path = "/api/stats/system-events/{id}/acknowledge",
    tag = "Statistics",
    operation_id = "unacknowledgeSystemEvent",
    params(("id" = i64, Path, description = "System event ID")),
    responses(
        (status = 204, description = "Unacknowledged"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden -- admin only"),
        (status = 404, description = "Not found"),
        (status = 422, description = "Event type reports nothing to review"),
    )
)]
/// Clear a previously acknowledged system event.
///
/// Validates the event type the same way [`acknowledge_system_event`] does, so
/// the two directions of the same toggle answer identically: an informational
/// event that can never carry an acknowledgement is rejected rather than
/// silently reported as cleared.
///
/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn unacknowledge_system_event(
    State(state): State<AppState>,
    RequireAdmin(_admin): RequireAdmin,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    db::get_acknowledgeable_system_event_type(&state.pool, id).await?;
    db::set_system_event_acknowledged(&state.pool, id, false).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    get,
    path = "/api/stats/system-events",
    tag = "Statistics",
    operation_id = "getSystemEvents",
    params(("limit" = Option<i64>, Query, description = "Max entries to return (1 to 1000)")),
    responses(
        (status = 200, description = "System events", body = Vec<crate::db::SystemEventRow>),
        (status = 400, description = "The limit is out of range"),
        (status = 401, description = "Unauthorized"),
    )
)]
/// Get system event log.
///
/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn system_events(
    State(state): State<AppState>,
    auth: AuthUser,
    Query(query): Query<ActivityQuery>,
) -> Result<Json<Vec<db::SystemEventRow>>, ApiError> {
    let limit = query.limit.map_or(50, PageLimit::get);
    let hostnames = visible_agent_hostnames(&state.pool, auth.principal()).await?;
    let repo_ids = readable_repos(&state.pool, auth.principal())
        .await?
        .sql_ids();
    let scope = db::SystemEventScope {
        hostnames: hostnames.as_deref(),
        repo_ids: repo_ids.as_deref(),
    };
    let mut rows = db::get_system_events(&state.pool, limit, query.acknowledged, scope).await?;
    if !administers_every_repo(&state.pool, &auth).await? {
        for row in &mut rows {
            row.message = borg_failure::event_without_detail(
                row.event_type,
                std::mem::take(&mut row.message),
            );
        }
    }
    Ok(Json(rows))
}

/// Query parameters for the backup health summary.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct HealthQuery {
    /// Restrict the summary to a single schedule's targets.
    pub schedule_id: Option<i64>,
}

#[utoipa::path(
    get,
    path = "/api/stats/health",
    tag = "Statistics",
    operation_id = "getHealthSummary",
    params(
        ("schedule_id" = Option<i64>, Query, description = "Restrict to one schedule"),
    ),
    responses(
        (status = 200, description = "Health summary",
            body = Vec<shared::responses::HealthSummaryResponse>),
        (status = 401, description = "Unauthorized"),
    )
)]
/// Get backup health summary for all schedules, or for one schedule when
/// `schedule_id` is given.
///
/// A page that only shows one schedule's hosts pays for the whole
/// installation's health otherwise: the underlying query does two per-target
/// lookups into `backup_reports`, and the cron expression behind `is_overdue`
/// is parsed once per row.
///
/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn health(
    State(state): State<AppState>,
    auth: AuthUser,
    Query(query): Query<HealthQuery>,
) -> Result<Json<Vec<HealthResponse>>, ApiError> {
    let repos = readable_repos(&state.pool, auth.principal()).await?;
    let schedules = visible_schedules(&state.pool, auth.principal()).await?;
    let rows = db::get_health_summary(&state.pool, query.schedule_id).await?;
    let tz = db::get_schedule_timezone(&state.pool).await?;
    let response = rows
        .into_iter()
        .filter(|row| repos.allows(row.repo_id) && schedules.allows(row.schedule_id))
        .map(|row| health_response(row, &tz))
        .collect();
    Ok(Json(response))
}

/// Turns one health-summary row into its API shape. A target whose last run
/// is still in flight is never overdue: that run is the one that is late.
fn health_response(row: db::HealthRow, tz: &jiff::tz::TimeZone) -> HealthResponse {
    let overdue = !row.last_status.is_some_and(ReportStatus::is_in_flight)
        && is_overdue(row.last_backup_at, row.cron_expression.as_deref(), tz);
    HealthResponse {
        repo_id: row.repo_id,
        schedule_id: row.schedule_id,
        hostname: row.hostname,
        target_name: row.target_name,
        last_status: row.last_status.and_then(ReportStatus::outcome),
        last_backup_at: row.last_backup_at,
        last_backup_status: row.last_backup_status.and_then(ReportStatus::outcome),
        last_success_at: row.last_success_at,
        is_overdue: overdue,
        last_error_message: row.last_error_message,
        cron_expression: row.cron_expression,
        schedule_enabled: row.schedule_enabled,
        consecutive_missed_backups: row.consecutive_missed_backups,
        missed_backup_threshold: row.missed_backup_threshold,
    }
}

fn is_overdue(
    last_backup_at: Option<Timestamp>,
    cron_expression: Option<&str>,
    tz: &jiff::tz::TimeZone,
) -> bool {
    let Some(last) = last_backup_at else {
        return false;
    };
    let Some(cron_expr) = cron_expression else {
        return false;
    };
    run_deadline_after(cron_expr, last, tz).is_some_and(|deadline| Timestamp::now() > deadline)
}

/// Query parameters for backup trends.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct TrendsQuery {
    /// Filter by repository ID.
    pub repo_id: Option<i64>,
    /// Number of days (1 to 3650; the UI offers 14, 30, 90 and 365).
    #[schema(value_type = Option<i64>)]
    pub days: Option<Days>,
}

#[utoipa::path(
    get,
    path = "/api/stats/trends",
    tag = "Statistics",
    operation_id = "getBackupTrends",
    params(
        ("repo_id" = Option<i64>, Query, description = "Filter by repository ID"),
        ("days" = Option<i64>, Query, description = "Number of days (1 to 3650, default 30)"),
    ),
    responses(
        (status = 200, description = "Backup trends", body = Vec<TrendEntryResponse>),
        (status = 400, description = "days is out of range"),
        (status = 401, description = "Unauthorized"),
    )
)]
/// Get backup size trends over time.
///
/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn trends(
    State(state): State<AppState>,
    auth: AuthUser,
    Query(query): Query<TrendsQuery>,
) -> Result<Json<Vec<TrendEntryResponse>>, ApiError> {
    let days = query.days.map_or(30, Days::get);
    let repo_ids = trend_scope(&state, &auth, query.repo_id).await?;
    let rows = db::get_backup_trends(&state.pool, query.repo_id, days, repo_ids.as_deref()).await?;
    let entries = rows
        .into_iter()
        .map(|row| {
            let dedup_ratio = if row.original_size > 0 {
                let scaled = row
                    .deduplicated_size
                    .saturating_mul(10_000)
                    .checked_div(row.original_size)
                    .unwrap_or(0);
                f64::from(i32::try_from(scaled).unwrap_or(10_000)) / 100.0
            } else {
                0.0
            };
            TrendEntryResponse {
                date: row.date.to_string(),
                original_size: row.original_size,
                compressed_size: row.compressed_size,
                deduplicated_size: row.deduplicated_size,
                dedup_ratio,
                file_count: row.file_count,
                duration_seconds: row.duration_seconds,
            }
        })
        .collect();
    Ok(Json(entries))
}

#[utoipa::path(
    get,
    path = "/api/stats/storage-trends",
    tag = "Statistics",
    operation_id = "getStorageTrends",
    params(
        ("repo_id" = Option<i64>, Query, description = "Filter by repository ID"),
        ("days" = Option<i64>, Query, description = "Number of days (1 to 3650, default 30)"),
    ),
    responses(
        (status = 200, description = "Storage trends", body = Vec<StorageTrendEntryResponse>),
        (status = 400, description = "days is out of range"),
        (status = 401, description = "Unauthorized"),
    )
)]
/// Get total repository disk usage over time.
///
/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn storage_trends(
    State(state): State<AppState>,
    auth: AuthUser,
    Query(query): Query<TrendsQuery>,
) -> Result<Json<Vec<StorageTrendEntryResponse>>, ApiError> {
    let days = query.days.map_or(30, Days::get);
    let repo_ids = trend_scope(&state, &auth, query.repo_id).await?;
    let rows =
        db::get_storage_trends(&state.pool, query.repo_id, days, repo_ids.as_deref()).await?;
    let entries = rows
        .into_iter()
        .map(|row| StorageTrendEntryResponse {
            date: row.date.to_string(),
            original_size: row.original_size,
            compressed_size: row.compressed_size,
            deduplicated_size: row.deduplicated_size,
        })
        .collect();
    Ok(Json(entries))
}

#[utoipa::path(
    get,
    path = "/api/stats/storage-trends/by-repo",
    tag = "Statistics",
    operation_id = "getStorageTrendsByRepo",
    params(
        ("days" = Option<i64>, Query, description = "Number of days (1 to 3650, default 30)"),
    ),
    responses(
        (status = 200, description = "Per-repo storage trends",
            body = Vec<StorageTrendByRepoEntryResponse>),
        (status = 400, description = "days is out of range"),
        (status = 401, description = "Unauthorized"),
    )
)]
/// Get per-repo storage usage over time for stacked view.
///
/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn storage_trends_by_repo(
    State(state): State<AppState>,
    auth: AuthUser,
    Query(query): Query<TrendsQuery>,
) -> Result<Json<Vec<StorageTrendByRepoEntryResponse>>, ApiError> {
    let days = query.days.map_or(30, Days::get);
    let repos = readable_repos(&state.pool, auth.principal()).await?;
    let rows = db::get_storage_trends_by_repo(&state.pool, days).await?;
    let entries = rows
        .into_iter()
        .filter(|row| repos.allows(row.repo_id))
        .map(|row| StorageTrendByRepoEntryResponse {
            repo_id: row.repo_id,
            repo_name: row.repo_name,
            entry: StorageTrendEntryResponse {
                date: row.date.to_string(),
                original_size: row.original_size,
                compressed_size: row.compressed_size,
                deduplicated_size: row.deduplicated_size,
            },
        })
        .collect();
    Ok(Json(entries))
}

/// Query parameters for the calendar view.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct CalendarQuery {
    /// Month in YYYY-MM format.
    pub month: String,
    /// Filter by repository ID.
    pub repo_id: Option<i64>,
}

/// Type of event displayed on the calendar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, strum_macros::IntoStaticStr)]
#[strum(serialize_all = "lowercase")]
pub enum CalendarEventType {
    /// A backup operation.
    Backup,
    /// A repository check operation.
    Check,
    /// A repository verify operation.
    Verify,
}

impl CalendarEventType {
    fn as_str(self) -> &'static str {
        (&self).into()
    }
}

impl TryFrom<&str> for CalendarEventType {
    type Error = String;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        match value {
            "backup" => Ok(Self::Backup),
            "check" => Ok(Self::Check),
            "verify" => Ok(Self::Verify),
            other => Err(format!("unknown calendar event type: {other}")),
        }
    }
}

/// Status of a calendar event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, strum_macros::IntoStaticStr)]
#[strum(serialize_all = "lowercase")]
pub enum CalendarEventStatus {
    /// The event completed successfully.
    Success,
    /// The event failed.
    Failed,
    /// The event is scheduled to occur.
    Scheduled,
}

impl CalendarEventStatus {
    fn as_str(self) -> &'static str {
        (&self).into()
    }
}

impl TryFrom<&str> for CalendarEventStatus {
    type Error = String;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        match value {
            "success" => Ok(Self::Success),
            "failed" => Ok(Self::Failed),
            "scheduled" => Ok(Self::Scheduled),
            other => Err(format!("unknown calendar event status: {other}")),
        }
    }
}

/// Projects each schedule's upcoming cron occurrences within `[month_start, month_end)`
/// into `day_map` as `Scheduled` calendar events, skipping schedules filtered out by
/// `filter_repo_id` and stopping each schedule's projection after 62 occurrences (a
/// generous bound for one calendar month across any supported cron cadence).
#[allow(
    clippy::too_many_arguments,
    reason = "grouping these into a struct would obscure the call site more than it would clarify \
              it; all params are single-use scalars from the caller's own locals"
)]
async fn project_upcoming_schedule_events(
    pool: &sqlx::PgPool,
    schedules: &[db::ScheduleRow],
    repos: &[db::RepoRow],
    filter_repo_id: Option<i64>,
    tz: &jiff::tz::TimeZone,
    now: Timestamp,
    month_start: Date,
    month_end: Date,
    day_map: &mut std::collections::BTreeMap<String, Vec<CalendarEventResponse>>,
) {
    // Batch-fetch target hostnames for every schedule up front instead of one query per
    // schedule inside the loop below -- this scales with fleet size on every calendar load.
    let schedule_ids: Vec<i64> = schedules.iter().map(|s| s.id).collect();
    let hostnames_by_schedule = db::get_schedule_target_hostnames_by_schedule(pool, &schedule_ids)
        .await
        .unwrap_or_default();

    for schedule in schedules {
        if filter_repo_id.is_some_and(|rid| schedule.repo_id != Some(rid)) {
            continue;
        }
        let repo_name = schedule
            .repo_id
            .and_then(|rid| repos.iter().find(|r| r.id == rid))
            .map(|r| r.name.clone())
            .unwrap_or_default();
        let hostname = hostnames_by_schedule
            .get(&schedule.id)
            .and_then(|h| h.first())
            .cloned()
            .unwrap_or_default();

        let mut cursor = now;
        for _ in 0..62 {
            let Ok(next) =
                shared::schedule::calculate_next_run(&schedule.cron_expression, cursor, tz)
            else {
                break;
            };
            let next_date = next.utc_date();
            if next_date >= month_end {
                break;
            }
            if next_date >= month_start && next > now {
                let time_str = next.strftime("%H:%M");
                day_map
                    .entry(next_date.to_string())
                    .or_default()
                    .push(CalendarEventResponse {
                        event_type: CalendarEventType::Backup.as_str().to_owned(),
                        status: CalendarEventStatus::Scheduled.as_str().to_owned(),
                        repo_name: repo_name.clone(),
                        hostname: hostname.clone(),
                        time: time_str,
                        report_id: None,
                        repo_id: schedule.repo_id,
                        schedule_id: Some(schedule.id),
                        archive_name: None,
                        error_message: None,
                    });
            }
            cursor = next;
        }
    }
}

#[utoipa::path(
    get,
    path = "/api/stats/calendar",
    tag = "Statistics",
    operation_id = "getCalendar",
    params(
        ("month" = String, Query, description = "Month in YYYY-MM format"),
        ("repo_id" = Option<i64>, Query, description = "Filter by repository ID"),
    ),
    responses(
        (status = 200, description = "Calendar events", body = Vec<CalendarDayResponse>),
        (status = 401, description = "Unauthorized"),
    )
)]
/// Get calendar view of backups for a month.
///
/// # Errors
///
/// Returns [`ApiError::BadRequest`] if the request is invalid.
pub async fn calendar(
    State(state): State<AppState>,
    auth: AuthUser,
    Query(query): Query<CalendarQuery>,
) -> Result<Json<Vec<CalendarDayResponse>>, ApiError> {
    let parts: Vec<&str> = query.month.split('-').collect();
    let [year_str, month_str] = parts.as_slice() else {
        return Err(ApiError::BadRequest(
            "month must be in YYYY-MM format".to_string(),
        ));
    };
    let year: i32 = year_str
        .parse()
        .map_err(|_| ApiError::BadRequest("invalid year".to_string()))?;
    let month: u32 = month_str
        .parse()
        .map_err(|_| ApiError::BadRequest("invalid month".to_string()))?;

    let readable = readable_repos(&state.pool, auth.principal()).await?;
    let repo_ids = trend_scope(&state, &auth, query.repo_id).await?;
    let tz = db::get_schedule_timezone(&state.pool).await?;
    let rows = db::get_calendar_events(
        &state.pool,
        year,
        month,
        query.repo_id,
        &tz,
        repo_ids.as_deref(),
    )
    .await?;

    let visible = visible_schedules(&state.pool, auth.principal()).await?;
    let schedules: Vec<_> = db::get_enabled_schedules_for_calendar(&state.pool)
        .await?
        .into_iter()
        .filter(|schedule| {
            visible.allows(schedule.id) && schedule.repo_id.is_some_and(|id| readable.allows(id))
        })
        .collect();
    let now = Timestamp::now();

    let (month_start, month_end) = Date::month_bounds(year, month)
        .ok_or_else(|| ApiError::BadRequest("invalid month".to_string()))?;

    let mut day_map: std::collections::BTreeMap<String, Vec<CalendarEventResponse>> =
        std::collections::BTreeMap::new();

    for row in rows {
        let Ok(event_type) = CalendarEventType::try_from(row.event_type.as_str()) else {
            continue;
        };
        let Ok(status) = CalendarEventStatus::try_from(row.status.as_str()) else {
            continue;
        };
        day_map
            .entry(row.date.to_string())
            .or_default()
            .push(CalendarEventResponse {
                event_type: event_type.as_str().to_owned(),
                status: status.as_str().to_owned(),
                repo_name: row.repo_name,
                hostname: row.hostname,
                time: row.time,
                report_id: row.report_id,
                repo_id: row.repo_id,
                schedule_id: None,
                archive_name: row.archive_name,
                error_message: row.error_message,
            });
    }

    let repos: Vec<_> = db::list_all_repos(&state.pool)
        .await?
        .into_iter()
        .filter(|repo| readable.allows(repo.id))
        .collect();

    project_upcoming_schedule_events(
        &state.pool,
        &schedules,
        &repos,
        query.repo_id,
        &tz,
        now,
        month_start,
        month_end,
        &mut day_map,
    )
    .await;

    let result = day_map
        .into_iter()
        .map(|(date, events)| CalendarDayResponse { date, events })
        .collect();

    Ok(Json(result))
}

/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn dismiss_finding(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(finding_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    db::dashboard::dismiss_finding(&state.pool, auth.user_id, &finding_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn undismiss_finding(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(finding_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    db::dashboard::undismiss_finding(&state.pool, auth.user_id, &finding_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// The repository scope of a statistic that covers one repository or all of
/// them: one named repository has to be readable, and the all-repositories
/// form is narrowed to the readable ones.
///
/// # Errors
///
/// Returns [`ApiError::NotFound`] when `repo_id` names a repository the
/// caller may not read.
async fn trend_scope(
    state: &AppState,
    auth: &AuthUser,
    repo_id: Option<i64>,
) -> Result<Option<Vec<i64>>, ApiError> {
    if let Some(repo_id) = repo_id {
        require_readable_repo(&state.pool, auth, repo_id).await?;
    }
    Ok(readable_repos(&state.pool, auth.principal())
        .await?
        .sql_ids())
}

#[cfg(test)]
mod tests {
    use shared::{
        time::Timestamp,
        types::{BackupStatus, FindingKind, FindingSeverity},
    };

    use super::{
        BulkAcknowledgeQuery, CalendarEventStatus, CalendarEventType, DashboardQuotaStatus,
        HealthQuery, MAX_ACKNOWLEDGE_WINDOW_DAYS,
    };

    /// The schedule detail page narrows the health summary to one schedule
    /// while the dashboard, the hosts grid and the schedules list still ask for
    /// all of it, so both shapes of the query have to parse.
    #[test]
    fn health_query_parses_with_and_without_a_schedule_id() {
        let scoped: HealthQuery = serde_json::from_str(r#"{"schedule_id":7}"#).unwrap();
        assert_eq!(scoped.schedule_id, Some(7));
        assert!(format!("{scoped:?}").contains('7'));

        let unscoped: HealthQuery = serde_json::from_str("{}").unwrap();
        assert_eq!(unscoped.schedule_id, None);
    }

    /// An unfiltered bulk acknowledge is the Activity Log's "clear everything",
    /// so it keeps reaching system events; naming any slice of the feed makes
    /// it about backup reports alone.
    #[test]
    fn bulk_acknowledge_is_unfiltered_only_without_a_scope() {
        assert!(BulkAcknowledgeQuery::default().is_unfiltered());
        assert!(
            !BulkAcknowledgeQuery {
                repo_id: Some(7),
                days: None,
            }
            .is_unfiltered()
        );
        assert!(
            !BulkAcknowledgeQuery {
                repo_id: None,
                days: Some(30),
            }
            .is_unfiltered()
        );
    }

    #[test]
    fn bulk_acknowledge_filters_pass_the_scope_through() {
        let filters = BulkAcknowledgeQuery {
            repo_id: Some(3),
            days: Some(30),
        }
        .filters();
        assert_eq!(filters.repo_id, Some(3));
        assert_eq!(filters.days, Some(30));
        assert_eq!(BulkAcknowledgeQuery::default().filters().days, None);
    }

    /// A nonsense window must never widen what gets acknowledged: a negative
    /// one clamps to zero days (matching nothing) and an oversized one to a
    /// bound `make_interval` can represent.
    #[test]
    fn bulk_acknowledge_clamps_a_nonsense_window() {
        assert_eq!(
            BulkAcknowledgeQuery {
                repo_id: None,
                days: Some(-30),
            }
            .filters()
            .days,
            Some(0)
        );
        assert_eq!(
            BulkAcknowledgeQuery {
                repo_id: None,
                days: Some(i64::MAX),
            }
            .filters()
            .days,
            i32::try_from(MAX_ACKNOWLEDGE_WINDOW_DAYS).ok()
        );
    }

    /// An hourly schedule's health row with the given last run, last
    /// completed run and its timestamp.
    fn health_row(
        last_status: Option<shared::types::ReportStatus>,
        last_backup_at: Option<Timestamp>,
        last_backup_status: Option<shared::types::ReportStatus>,
    ) -> crate::db::HealthRow {
        crate::db::HealthRow {
            repo_id: 1,
            schedule_id: 1,
            hostname: "host".into(),
            target_name: "target".into(),
            last_status,
            last_backup_at,
            last_backup_status,
            last_success_at: None,
            last_error_message: None,
            cron_expression: Some("0 * * * *".into()),
            schedule_enabled: Some(true),
            consecutive_missed_backups: 0,
            missed_backup_threshold: 3,
        }
    }

    #[test]
    fn health_response_parses_valid_status() {
        let response = super::health_response(
            health_row(
                Some(shared::types::ReportStatus::Success),
                Some(Timestamp::now()),
                Some(shared::types::ReportStatus::Success),
            ),
            &jiff::tz::TimeZone::UTC,
        );
        assert_eq!(response.last_status, Some(BackupStatus::Success));
        assert_eq!(response.last_backup_status, Some(BackupStatus::Success));
    }

    #[test]
    fn severity_rank_orders_critical_before_warning_before_info() {
        assert!(
            super::severity_rank(super::FindingSeverity::Critical)
                < super::severity_rank(super::FindingSeverity::Warning)
        );
        assert!(
            super::severity_rank(super::FindingSeverity::Warning)
                < super::severity_rank(super::FindingSeverity::Info)
        );
    }

    #[test]
    fn health_response_none_status_when_no_last_backup() {
        let response =
            super::health_response(health_row(None, None, None), &jiff::tz::TimeZone::UTC);
        assert_eq!(response.last_status, None);
        assert_eq!(response.last_backup_status, None);
        assert!(!response.is_overdue);
    }

    /// The specific scenario the health-summary regression test at the DB
    /// layer can't reach: a run in progress nulls out `last_status` (its raw
    /// "pending"/"started" status has no `BackupStatus` counterpart), but
    /// `last_backup_status` must still carry the outcome of the last
    /// *completed* run so a coverage/staleness consumer isn't left blind by
    /// the in-flight run.
    #[test]
    fn health_response_keeps_last_backup_status_while_last_status_is_in_flight() {
        let response = super::health_response(
            health_row(
                Some(shared::types::ReportStatus::Pending),
                Some(Timestamp::now() - shared::time::hours(5)),
                Some(shared::types::ReportStatus::Success),
            ),
            &jiff::tz::TimeZone::UTC,
        );
        assert_eq!(
            response.last_status, None,
            "'pending' has no BackupStatus counterpart"
        );
        assert_eq!(
            response.last_backup_status,
            Some(BackupStatus::Success),
            "the last completed run's outcome must survive a run in progress"
        );
    }

    #[test]
    fn is_overdue_with_no_last_backup_returns_false() {
        assert!(!super::is_overdue(
            None,
            Some("0 * * * *"),
            &jiff::tz::TimeZone::UTC
        ));
    }

    #[test]
    fn is_overdue_with_no_cron_returns_false() {
        let now = Timestamp::now();
        assert!(!super::is_overdue(
            Some(now),
            None,
            &jiff::tz::TimeZone::UTC
        ));
    }

    #[test]
    fn is_overdue_with_invalid_cron_returns_false() {
        let now = Timestamp::now();
        assert!(!super::is_overdue(
            Some(now),
            Some("invalid cron"),
            &jiff::tz::TimeZone::UTC
        ));
    }

    #[test]
    fn percentage_of_zero_part_yields_zero() {
        assert!((super::percentage_of(0, 100) - 0.0).abs() < f64::EPSILON);
    }

    #[test]
    fn percentage_of_equal_values_yields_100() {
        assert!((super::percentage_of(100, 100) - 100.0).abs() < f64::EPSILON);
    }

    #[test]
    fn percentage_of_half_yields_50() {
        assert!((super::percentage_of(50, 100) - 50.0).abs() < f64::EPSILON);
    }

    fn base_target_row() -> crate::db::dashboard::TargetRow {
        crate::db::dashboard::TargetRow {
            schedule_id: 1,
            schedule_name: Some("nightly".to_owned()),
            cron_expression: "0 3 * * *".to_owned(),
            schedule_enabled: true,
            schedule_last_run_at: None,
            next_run_at: None,
            agent_id: 1,
            hostname: "host-a".to_owned(),
            repo_id: 1,
            repo_name: "repo-a".to_owned(),
            latest_report_id: Some(42),
            latest_started_at: None,
            // `backup_reports.finished_at` is NOT NULL, so any target with a
            // latest report has one. Recent, as a just-filed report would be.
            latest_finished_at: Some(Timestamp::now()),
            latest_failed: Some(false),
            latest_warning: Some(false),
            latest_started: Some(false),
            latest_acknowledged: Some(false),
            latest_message: None,
            last_success_at: Some(Timestamp::now()),
        }
    }

    fn now_and_due_soon() -> (Timestamp, Timestamp) {
        let now = Timestamp::now();
        let due_soon = now.checked_add(shared::time::hours(2)).unwrap_or(now);
        (now, due_soon)
    }

    #[test]
    fn target_finding_returns_none_while_backup_in_progress() {
        let mut target = base_target_row();
        target.latest_started = Some(true);
        let (now, due_soon) = now_and_due_soon();

        let finding = super::target_finding(
            &target,
            &std::collections::HashSet::new(),
            now,
            due_soon,
            &jiff::tz::TimeZone::UTC,
        );

        assert!(finding.is_none());
    }

    /// A target whose latest run has started and not finished is listed as a
    /// running operation that links to its report; a finished one is not.
    #[test]
    fn dashboard_running_operations_lists_only_started_runs() {
        let finished = base_target_row();
        let mut running = base_target_row();
        running.latest_report_id = Some(43);
        running.latest_started = Some(true);
        running.latest_started_at = Some(Timestamp::now());

        let operations = super::dashboard_running_operations(&[finished, running]);

        assert_eq!(operations.len(), 1);
        let operation = operations.first().expect("one running operation");
        assert_eq!(operation.report_id, 43);
        assert_eq!(operation.schedule_name, "nightly");
        assert!(matches!(operation.status, super::FindingStatus::Running));
        assert!(matches!(
            operation.destination,
            super::DashboardDestinationResponse::Activity { report_id: 43 }
        ));
    }

    /// A repository whose last sync or import failed is a critical finding,
    /// carrying the failure as its reason.
    #[test]
    fn dashboard_findings_report_a_failed_repository_import() {
        let repo = crate::db::dashboard::RepositoryRow {
            repo_id: 3,
            repo_name: "offsite".to_owned(),
            deduplicated_size: 0,
            warn_bytes: None,
            critical_bytes: None,
            quota_enabled: None,
            enabled_schedule_count: Some(1),
            importing: false,
            import_error: Some("borg list failed: connection refused".to_owned()),
            last_synced_at: None,
        };
        let (now, due_soon) = now_and_due_soon();

        let findings = super::dashboard_findings(
            &[],
            &[],
            &[],
            &[repo],
            &std::collections::HashSet::new(),
            now,
            due_soon,
            &jiff::tz::TimeZone::UTC,
            &std::collections::HashSet::new(),
        );

        assert_eq!(findings.len(), 1, "{findings:?}");
        let finding = findings.first().unwrap();
        assert_eq!(finding.kind, FindingKind::RepositoryImportFailed);
        assert_eq!(finding.severity, FindingSeverity::Critical);
        assert_eq!(finding.repo_id, Some(3));
        assert_eq!(finding.reason, "borg list failed: connection refused");
    }

    #[test]
    fn target_finding_reports_backup_failed() {
        let mut target = base_target_row();
        target.latest_failed = Some(true);
        target.latest_message = Some("boom".to_owned());
        let (now, due_soon) = now_and_due_soon();

        let finding = super::target_finding(
            &target,
            &std::collections::HashSet::new(),
            now,
            due_soon,
            &jiff::tz::TimeZone::UTC,
        )
        .expect("expected a backup_failed finding");

        assert_eq!(finding.kind, FindingKind::BackupFailed);
        assert_eq!(finding.severity, FindingSeverity::Critical);
        assert_eq!(finding.reason, "boom");
        assert!(matches!(
            finding.destination,
            super::DashboardDestinationResponse::Activity { report_id } if report_id == 42
        ));
    }

    #[test]
    fn target_finding_drops_an_acknowledged_failure() {
        let mut target = base_target_row();
        target.latest_failed = Some(true);
        target.latest_message = Some("boom".to_owned());
        target.latest_acknowledged = Some(true);
        let (now, due_soon) = now_and_due_soon();

        assert!(
            super::target_finding(
                &target,
                &std::collections::HashSet::new(),
                now,
                due_soon,
                &jiff::tz::TimeZone::UTC,
            )
            .is_none(),
            "an acknowledged failure must stop counting against Needs Attention"
        );
    }

    #[test]
    fn target_finding_drops_an_acknowledged_warning() {
        let mut target = base_target_row();
        target.latest_warning = Some(true);
        target.latest_acknowledged = Some(true);
        let (now, due_soon) = now_and_due_soon();

        assert!(
            super::target_finding(
                &target,
                &std::collections::HashSet::new(),
                now,
                due_soon,
                &jiff::tz::TimeZone::UTC,
            )
            .is_none()
        );
    }

    #[test]
    fn an_acknowledgment_stops_covering_a_target_that_then_goes_silent() {
        // Regression: `latest_acknowledged` is only ever cleared by a fresh
        // report, so a host that dies right after its failure was reviewed
        // used to drop off Needs Attention permanently - the failure muted by
        // the acknowledgment, the overdue state muted along with it, and no
        // report ever arriving to re-arm either. A target that keeps missing
        // runs has to come back.
        let mut target = base_target_row();
        target.latest_failed = Some(true);
        target.latest_acknowledged = Some(true);
        // Reviewed a month ago; the daily schedule has missed ~30 runs since.
        let reviewed = Timestamp::now()
            .checked_sub(shared::time::days(30))
            .expect("timestamp in range");
        target.latest_finished_at = Some(reviewed);
        target.last_success_at = Some(reviewed);
        let (now, due_soon) = now_and_due_soon();

        let finding = super::target_finding(
            &target,
            &std::collections::HashSet::new(),
            now,
            due_soon,
            &jiff::tz::TimeZone::UTC,
        )
        .expect("a target that kept missing runs must come back to the panel");
        assert_eq!(finding.kind, FindingKind::ScheduleTargetOverdue);
    }

    #[test]
    fn an_acknowledgment_still_covers_a_target_within_its_next_run_window() {
        // The other side of the bound: acknowledging a failure has to actually
        // quieten the target now, or the count never drops - it just swaps
        // backup_failed for overdue.
        let mut target = base_target_row();
        target.latest_failed = Some(true);
        target.latest_acknowledged = Some(true);
        // Reviewed moments ago, so the next daily run is still ahead.
        target.latest_finished_at = Some(Timestamp::now());
        target.last_success_at = Some(
            Timestamp::now()
                .checked_sub(shared::time::days(30))
                .expect("timestamp in range"),
        );
        let (now, due_soon) = now_and_due_soon();

        assert!(
            super::target_finding(
                &target,
                &std::collections::HashSet::new(),
                now,
                due_soon,
                &jiff::tz::TimeZone::UTC,
            )
            .is_none(),
            "a freshly acknowledged failure must not leave the overdue finding behind"
        );
    }

    #[test]
    fn a_backup_finishing_in_the_repeated_hour_is_not_overdue_at_once() {
        // Finished at 01:10 UTC on 2026-10-25, which is 02:10 CET, the second
        // pass through that hour in Berlin.
        let berlin = jiff::tz::TimeZone::get("Europe/Berlin").unwrap();
        let finished = Timestamp::utc(2026, 10, 25, 1, 10, 0).unwrap();
        assert_eq!(
            super::run_deadline_after("30 2 * * *", finished, &berlin),
            Timestamp::utc(2026, 10, 26, 2, 0, 0),
            "the next daily run is tomorrow's, plus the grace period"
        );
        assert_eq!(
            super::run_deadline_after("0 * * * *", finished, &berlin),
            Timestamp::utc(2026, 10, 25, 2, 30, 0),
        );
    }

    #[test]
    fn acknowledging_a_failure_also_mutes_the_overdue_state_it_left_behind() {
        // Without this the count would not actually drop: the same target
        // simply swaps its backup_failed finding for the overdue one that
        // failure caused.
        let mut target = base_target_row();
        target.latest_failed = Some(true);
        target.last_success_at = Some(
            Timestamp::now()
                .checked_sub(shared::time::days(30))
                .expect("timestamp in range"),
        );
        let (now, due_soon) = now_and_due_soon();

        let before = super::target_finding(
            &target,
            &std::collections::HashSet::new(),
            now,
            due_soon,
            &jiff::tz::TimeZone::UTC,
        )
        .expect("expected a finding while unacknowledged");
        assert_eq!(before.kind, FindingKind::BackupFailed);

        target.latest_acknowledged = Some(true);
        assert!(
            super::target_finding(
                &target,
                &std::collections::HashSet::new(),
                now,
                due_soon,
                &jiff::tz::TimeZone::UTC,
            )
            .is_none()
        );
    }

    #[test]
    fn target_finding_still_warns_about_an_offline_host_after_an_acknowledgment() {
        // The offline-and-due-soon finding does not come from the latest
        // report, so acknowledging that report must not mute it.
        let mut target = base_target_row();
        target.latest_failed = Some(true);
        target.latest_acknowledged = Some(true);
        let (now, due_soon) = now_and_due_soon();
        target.next_run_at = Some(now.checked_add(shared::time::minutes(30)).unwrap());

        let finding = super::target_finding(
            &target,
            &std::collections::HashSet::new(),
            now,
            due_soon,
            &jiff::tz::TimeZone::UTC,
        )
        .expect("expected a host_offline_due_soon finding");
        assert_eq!(finding.kind, FindingKind::HostOfflineDueSoon);
    }

    #[test]
    fn target_finding_reports_schedule_target_overdue() {
        let mut target = base_target_row();
        target.last_success_at = Some(Timestamp::now() - shared::time::days(3));
        let (now, due_soon) = now_and_due_soon();

        let finding = super::target_finding(
            &target,
            &std::collections::HashSet::new(),
            now,
            due_soon,
            &jiff::tz::TimeZone::UTC,
        )
        .expect("expected a schedule_target_overdue finding");

        assert_eq!(finding.kind, FindingKind::ScheduleTargetOverdue);
        assert!(matches!(
            finding.destination,
            super::DashboardDestinationResponse::Schedule { schedule_id } if schedule_id == 1
        ));
    }

    #[test]
    fn target_finding_reports_backup_warning() {
        let mut target = base_target_row();
        target.latest_warning = Some(true);
        target.latest_message = Some("low disk space".to_owned());
        let (now, due_soon) = now_and_due_soon();

        let finding = super::target_finding(
            &target,
            &std::collections::HashSet::new(),
            now,
            due_soon,
            &jiff::tz::TimeZone::UTC,
        )
        .expect("expected a backup_warning finding");

        assert_eq!(finding.kind, FindingKind::BackupWarning);
        assert_eq!(finding.severity, FindingSeverity::Warning);
        assert_eq!(finding.reason, "low disk space");
    }

    fn target_tests(verified_days_ago: i64, failed: bool) -> crate::db::restore_tests::TargetTests {
        crate::db::restore_tests::TargetTests {
            schedule_id: 1,
            schedule_name: "nightly".to_owned(),
            schedule_enabled: true,
            interval_days: 7,
            agent_id: 2,
            hostname: "host-a".to_owned(),
            repo_id: 3,
            repo_name: "repo-a".to_owned(),
            running: false,
            verified_at: Timestamp::now().checked_sub(shared::time::days(verified_days_ago)),
            tried_since: None,
            failed,
            last_status: None,
            last_finished_at: Some(Timestamp::now()),
            last_archive_name: None,
            last_files: None,
            last_bytes: None,
            last_error: None,
        }
    }

    #[test]
    fn a_failed_or_stale_restore_test_needs_attention() {
        let (now, due_soon) = now_and_due_soon();
        let failed = crate::db::restore_tests::TargetTests {
            last_error: Some("etc/hosts: size differs".to_owned()),
            ..target_tests(1, true)
        };
        let paused = crate::db::restore_tests::TargetTests {
            schedule_enabled: false,
            ..failed.clone()
        };
        let findings = super::dashboard_findings(
            &[],
            &[
                target_tests(20, false),
                failed,
                target_tests(1, false),
                paused,
            ],
            &[],
            &[],
            &std::collections::HashSet::new(),
            now,
            due_soon,
            &jiff::tz::TimeZone::UTC,
            &std::collections::HashSet::new(),
        );

        let shown: Vec<_> = findings
            .iter()
            .map(|f| (f.kind, f.severity, f.id.as_str(), f.reason.as_str()))
            .collect();
        assert_eq!(
            shown,
            [
                (
                    FindingKind::RestoreTestFailed,
                    FindingSeverity::Critical,
                    "restore-test:1:2:3:restore_test_failed",
                    "etc/hosts: size differs"
                ),
                (
                    FindingKind::RestoreTestStale,
                    FindingSeverity::Warning,
                    "restore-test:1:2:3:restore_test_stale",
                    "No restore test has passed for more than two intervals"
                ),
            ]
        );
    }

    #[test]
    fn finding_reason_keeps_short_messages_verbatim() {
        assert_eq!(super::finding_reason(Some("boom"), "fallback"), "boom");
    }

    #[test]
    fn finding_reason_falls_back_for_missing_or_blank_messages() {
        assert_eq!(super::finding_reason(None, "fallback"), "fallback");
        assert_eq!(
            super::finding_reason(Some("   \n\t"), "fallback"),
            "fallback"
        );
    }

    #[test]
    fn finding_reason_collapses_whitespace_into_a_single_line() {
        assert_eq!(
            super::finding_reason(Some("borg failed:\n  lock timeout\n"), "fallback"),
            "borg failed: lock timeout"
        );
    }

    #[test]
    fn finding_reason_truncates_messages_beyond_the_character_cap() {
        let reason = super::finding_reason(Some(&"a".repeat(5_000)), "fallback");

        assert_eq!(reason.chars().count(), super::MAX_FINDING_REASON_CHARS + 3);
        assert!(reason.ends_with("..."));
    }

    #[test]
    fn finding_reason_truncates_on_character_boundaries() {
        let reason = super::finding_reason(Some(&"\u{e4}".repeat(5_000)), "fallback");

        assert_eq!(
            reason,
            format!("{}...", "\u{e4}".repeat(super::MAX_FINDING_REASON_CHARS))
        );
    }

    #[test]
    fn finding_reason_keeps_a_message_exactly_at_the_cap_untruncated() {
        let message = "a".repeat(super::MAX_FINDING_REASON_CHARS);
        let reason = super::finding_reason(Some(&message), "fallback");

        assert_eq!(reason, message);
        assert!(!reason.ends_with("..."));
    }

    #[test]
    fn target_finding_truncates_an_unbounded_failure_message() {
        let mut target = base_target_row();
        target.latest_failed = Some(true);
        target.latest_message = Some("borg stderr ".repeat(1_000));
        let (now, due_soon) = now_and_due_soon();

        let finding = super::target_finding(
            &target,
            &std::collections::HashSet::new(),
            now,
            due_soon,
            &jiff::tz::TimeZone::UTC,
        )
        .expect("expected a backup_failed finding");

        assert_eq!(
            finding.reason.chars().count(),
            super::MAX_FINDING_REASON_CHARS + 3
        );
        assert!(finding.reason.starts_with("borg stderr"));
        assert!(finding.reason.ends_with("..."));
    }

    #[test]
    fn target_finding_reports_schedule_target_never_succeeded() {
        let mut target = base_target_row();
        target.last_success_at = None;
        target.schedule_last_run_at = Some(Timestamp::now());
        let (now, due_soon) = now_and_due_soon();

        let finding = super::target_finding(
            &target,
            &std::collections::HashSet::new(),
            now,
            due_soon,
            &jiff::tz::TimeZone::UTC,
        )
        .expect("expected a schedule_target_never_succeeded finding");

        assert_eq!(finding.kind, FindingKind::ScheduleTargetNeverSucceeded);
    }

    /// The never-succeeded branch shares `acknowledgment_covers_schedule` with
    /// the overdue one, so it needs the same three cases: muted right after a
    /// review, still muted while the next run is ahead, and back once that run
    /// has come and gone with nothing filed.
    fn never_succeeded_target(
        reviewed_ago: shared::time::SignedDuration,
    ) -> crate::db::dashboard::TargetRow {
        let mut target = base_target_row();
        target.last_success_at = None;
        target.schedule_last_run_at = Some(Timestamp::now());
        target.latest_failed = Some(true);
        target.latest_acknowledged = Some(true);
        target.latest_finished_at = Timestamp::now().checked_sub(reviewed_ago);
        target
    }

    #[test]
    fn acknowledging_a_failure_also_mutes_the_never_succeeded_state_it_left_behind() {
        let target = never_succeeded_target(shared::time::minutes(1));
        let (now, due_soon) = now_and_due_soon();

        assert!(
            super::target_finding(
                &target,
                &std::collections::HashSet::new(),
                now,
                due_soon,
                &jiff::tz::TimeZone::UTC,
            )
            .is_none(),
            "a freshly acknowledged failure must not leave the never-succeeded finding behind"
        );
    }

    #[test]
    fn a_never_succeeded_target_comes_back_once_the_acknowledgment_stops_covering_it() {
        // Reviewed a month ago on a daily schedule, and still nothing has ever
        // succeeded - the target has to be visible again.
        let target = never_succeeded_target(shared::time::days(30));
        let (now, due_soon) = now_and_due_soon();

        let finding = super::target_finding(
            &target,
            &std::collections::HashSet::new(),
            now,
            due_soon,
            &jiff::tz::TimeZone::UTC,
        )
        .expect("a target that has still never succeeded must come back to the panel");
        assert_eq!(finding.kind, FindingKind::ScheduleTargetNeverSucceeded);
    }

    #[test]
    fn target_finding_reports_host_offline_due_soon_when_host_disconnected() {
        let mut target = base_target_row();
        let (now, due_soon) = now_and_due_soon();
        target.next_run_at = now.checked_add(shared::time::hours(1));

        let finding = super::target_finding(
            &target,
            &std::collections::HashSet::new(),
            now,
            due_soon,
            &jiff::tz::TimeZone::UTC,
        )
        .expect("expected a host_offline_due_soon finding");

        assert_eq!(finding.kind, FindingKind::HostOfflineDueSoon);
        assert!(matches!(
            finding.destination,
            super::DashboardDestinationResponse::Host { ref hostname } if hostname == "host-a"
        ));
    }

    #[test]
    fn target_finding_returns_none_when_host_due_soon_but_connected() {
        let mut target = base_target_row();
        let (now, due_soon) = now_and_due_soon();
        target.next_run_at = now.checked_add(shared::time::hours(1));
        let mut connected = std::collections::HashSet::new();
        connected.insert(target.agent_id);

        let finding =
            super::target_finding(&target, &connected, now, due_soon, &jiff::tz::TimeZone::UTC);

        assert!(finding.is_none());
    }

    #[test]
    fn target_finding_returns_none_for_healthy_target() {
        let target = base_target_row();
        let (now, due_soon) = now_and_due_soon();

        let finding = super::target_finding(
            &target,
            &std::collections::HashSet::new(),
            now,
            due_soon,
            &jiff::tz::TimeZone::UTC,
        );

        assert!(finding.is_none());
    }

    #[test]
    fn dashboard_quota_status_as_str_roundtrip() {
        let variants = [
            (DashboardQuotaStatus::Unconfigured, "unconfigured"),
            (DashboardQuotaStatus::Healthy, "healthy"),
            (DashboardQuotaStatus::Warning, "warning"),
            (DashboardQuotaStatus::Critical, "critical"),
        ];
        for (variant, expected) in variants {
            assert_eq!(variant.as_str(), expected);
        }
    }

    #[test]
    fn calendar_event_type_as_str_roundtrip() {
        let variants = [
            (CalendarEventType::Backup, "backup"),
            (CalendarEventType::Check, "check"),
            (CalendarEventType::Verify, "verify"),
        ];
        for (variant, expected) in variants {
            assert_eq!(variant.as_str(), expected);
        }
    }

    #[test]
    fn calendar_event_status_as_str_roundtrip() {
        let variants = [
            (CalendarEventStatus::Success, "success"),
            (CalendarEventStatus::Failed, "failed"),
            (CalendarEventStatus::Scheduled, "scheduled"),
        ];
        for (variant, expected) in variants {
            assert_eq!(variant.as_str(), expected);
        }
    }
}
