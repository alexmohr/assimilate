// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! What a summary report says, before it is laid out for a channel.

use std::collections::HashSet;

use jiff::tz::TimeZone;
use shared::{summary_report::ReportFrequency, time::Timestamp, types::ReportStatus};

use super::{period::Period, scope::ReportScope};
use crate::{
    AppState,
    api::stats::{self, DashboardQuotaStatus},
    db::{
        self,
        dashboard::{RepositoryRow, TargetRow},
        summary_reports::{CheckResultRow, FinishedRunRow, MaintenanceResultRow, RepoGrowthRow},
    },
    error::ApiError,
    notifications::{
        build_activity_path, messaging::Severity, percent_encode_query_value,
        template::format_bytes,
    },
};

/// One line, and the page it leads to: a path inside Assimilate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Line {
    pub(super) text: String,
    pub(super) path: String,
    pub(super) severity: Severity,
}

impl Line {
    fn new(severity: Severity, text: String, path: impl Into<String>) -> Self {
        Self {
            text,
            path: path.into(),
            severity,
        }
    }
}

/// One subject: what it comes to, then what stands out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Section {
    pub(super) title: &'static str,
    pub(super) summary: Line,
    pub(super) items: Vec<Line>,
}

/// A whole report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Report {
    /// "Daily backup report" or "Weekly backup report".
    pub(super) title: &'static str,
    /// What needs a look, shortest first words: "2 backups failed". Empty
    /// when nothing does.
    pub(super) problems: Vec<String>,
    /// The time it is about, in words.
    pub(super) period: String,
    pub(super) sections: Vec<Section>,
}

impl Report {
    /// One line for a subject or a title.
    pub(super) fn subject(&self) -> String {
        let outcome = if self.problems.is_empty() {
            "no problems".to_owned()
        } else {
            self.problems.join(", ")
        };
        format!("{}: {outcome}", self.title)
    }

    /// How bad the worst of it is.
    pub(super) fn severity(&self) -> Severity {
        let any = |severity| {
            self.sections
                .iter()
                .any(|section| section.summary.severity == severity)
        };
        if any(Severity::Failure) {
            Severity::Failure
        } else if any(Severity::Warning) {
            Severity::Warning
        } else {
            Severity::Success
        }
    }
}

/// An agent that is not connected.
#[derive(Debug, Clone)]
struct OfflineAgent {
    hostname: String,
    domain: Option<String>,
    last_seen_at: Option<Timestamp>,
}

/// What a report is made from, already narrowed to what its channel may tell.
struct Facts {
    runs: Vec<FinishedRunRow>,
    targets: Vec<TargetRow>,
    repos: Vec<RepositoryRow>,
    growth: Vec<RepoGrowthRow>,
    agents: usize,
    offline: Vec<OfflineAgent>,
    checks: Vec<CheckResultRow>,
    maintenance: Vec<MaintenanceResultRow>,
}

impl Facts {
    async fn load(
        state: &AppState,
        scope: &shared::notifications::ChannelScope,
        period: Period,
    ) -> Result<Self, ApiError> {
        let Period { from, to } = period;
        let pool = &state.pool;
        let (runs, targets, repos, growth, agents, checks, maintenance, links) = tokio::try_join!(
            db::summary_reports::finished_runs(pool, from, to),
            db::dashboard::targets(pool),
            db::dashboard::repositories(pool),
            db::summary_reports::repo_growth(pool, from, to),
            db::list_agents(pool, false),
            db::summary_reports::check_results(pool, from, to),
            db::summary_reports::maintenance_results(pool, from, to),
            db::summary_reports::schedule_links(pool),
        )?;
        let connected: HashSet<i64> = state
            .registry
            .connected_agents()
            .await
            .into_iter()
            .collect();
        let scope = ReportScope::new(scope, &links);
        // A schedule that checks or verifies never has a backup to be late.
        let backups: HashSet<i64> = links
            .iter()
            .filter(|link| link.is_backup)
            .map(|link| link.schedule_id)
            .collect();
        let agents: Vec<_> = agents
            .into_iter()
            .filter(|a| a.agent_token_hash != db::IMPORTED_TOKEN_HASH && scope.allows_agent(a.id))
            .collect();
        Ok(Self {
            runs: kept(runs, |r| {
                scope.allows_run(r.schedule_id, r.agent_id, r.repo_id)
            }),
            targets: kept(targets, |t| {
                t.schedule_enabled
                    && backups.contains(&t.schedule_id)
                    && scope.allows_run(Some(t.schedule_id), t.agent_id, t.repo_id)
            }),
            repos: kept(repos, |r| scope.allows_repo(r.repo_id)),
            growth: kept(growth, |r| scope.allows_repo(r.repo_id)),
            agents: agents.len(),
            offline: agents
                .into_iter()
                .filter(|agent| !connected.contains(&agent.id))
                .map(|agent| OfflineAgent {
                    hostname: agent.hostname,
                    domain: agent.domain,
                    last_seen_at: agent.last_seen_at,
                })
                .collect(),
            checks: kept(checks, |c| {
                scope.allows_run(c.schedule_id, c.agent_id, c.repo_id)
            }),
            maintenance: kept(maintenance, |m| scope.allows_repo(m.repo_id)),
        })
    }
}

fn kept<T>(rows: Vec<T>, keep: impl Fn(&T) -> bool) -> Vec<T> {
    rows.into_iter().filter(keep).collect()
}

/// Builds the report on `period` that a channel limited to `scope` may send.
/// What is overdue or offline is told as of `now`.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if a query fails.
pub(super) async fn build(
    state: &AppState,
    scope: &shared::notifications::ChannelScope,
    frequency: ReportFrequency,
    period: Period,
    now: Timestamp,
    timezone: &TimeZone,
) -> Result<Report, ApiError> {
    let facts = Facts::load(state, scope, period).await?;
    let clock = Clock { now, timezone };
    let parts = [
        backups(&facts.runs),
        overdue(&facts.targets, clock),
        quotas(&facts.repos),
        growth(&facts.growth),
        offline(&facts.offline, facts.agents, clock),
        checks(&facts.checks, &facts.maintenance),
    ];
    let mut problems = Vec::new();
    let mut sections = Vec::new();
    for (section, found) in parts {
        problems.extend(found);
        sections.push(section);
    }
    Ok(Report {
        title: match frequency {
            ReportFrequency::Off | ReportFrequency::Daily => "Daily backup report",
            ReportFrequency::Weekly => "Weekly backup report",
        },
        problems,
        period: format!(
            "{} to {} ({})",
            clock.words(period.from),
            clock.words(period.to),
            timezone.iana_name().unwrap_or("server time")
        ),
        sections,
    })
}

/// The moment a report is written, on the server's clock.
#[derive(Clone, Copy)]
struct Clock<'a> {
    now: Timestamp,
    timezone: &'a TimeZone,
}

impl Clock<'_> {
    /// `at` as "Fri 25 Dec 2026, 07:00".
    fn words(self, at: Timestamp) -> String {
        at.to_zoned(self.timezone.clone())
            .strftime("%a %-d %b %Y, %H:%M")
            .to_string()
    }
}

/// `count` of a thing: "1 backup", "2 backups".
fn counted(count: usize, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

/// `text` when there is anything to count.
fn found(count: usize, one: &str, many: &str) -> Option<String> {
    (count > 0).then(|| counted(count, one, many))
}

/// A section and the problems it adds to the subject line.
type Part = (Section, Vec<String>);

/// Runs that ended the same way for the same schedule, agent and repository.
struct RunGroup<'a> {
    latest: &'a FinishedRunRow,
    count: usize,
}

fn grouped(runs: &[FinishedRunRow], status: ReportStatus) -> Vec<RunGroup<'_>> {
    let mut groups: Vec<RunGroup<'_>> = Vec::new();
    for run in runs.iter().filter(|run| run.status == status) {
        let same = |group: &&mut RunGroup<'_>| {
            let latest = group.latest;
            (latest.schedule_id, latest.agent_id, latest.repo_id)
                == (run.schedule_id, run.agent_id, run.repo_id)
        };
        match groups.iter_mut().find(same) {
            Some(group) => group.count = group.count.saturating_add(1),
            None => groups.push(RunGroup {
                latest: run,
                count: 1,
            }),
        }
    }
    groups
}

/// The run's entry in the Activity Log.
fn run_path(run: &FinishedRunRow) -> String {
    build_activity_path(&serde_json::json!({
        "event_type": shared::notifications::EventType::BackupFailed.to_string(),
        "run_id": run.run_id,
        "hostname": run.hostname,
        "schedule_id": run.schedule_id,
    }))
    .unwrap_or_else(|| ACTIVITY.to_owned())
}

const ACTIVITY: &str = "/activity?category=backup";

fn backups(runs: &[FinishedRunRow]) -> Part {
    let count = |status| runs.iter().filter(|run| run.status == status).count();
    let failed = count(ReportStatus::Failed);
    let warned = count(ReportStatus::Warning);
    let succeeded = runs.len().saturating_sub(failed);
    let severity = match (failed, warned) {
        (0, 0) => Severity::Success,
        (0, _) => Severity::Warning,
        (_, _) => Severity::Failure,
    };
    let text = if runs.is_empty() {
        "No backup finished in this time".to_owned()
    } else {
        let with_warnings = if warned > 0 {
            format!(" ({warned} with warnings)")
        } else {
            String::new()
        };
        format!(
            "{} ran: {succeeded} succeeded{with_warnings}, {failed} failed",
            counted(runs.len(), "backup", "backups")
        )
    };
    let lines = |status, severity, what: &'static str| {
        grouped(runs, status).into_iter().map(move |group| {
            let run = group.latest;
            let name = run
                .schedule_name
                .as_deref()
                .filter(|name| !name.trim().is_empty())
                .map_or_else(String::new, |name| format!(" ({name})"));
            let times = if group.count > 1 {
                format!(" {} times", group.count)
            } else {
                String::new()
            };
            Line::new(
                severity,
                format!("{} to {}{name}: {what}{times}", run.hostname, run.repo_name),
                run_path(run),
            )
        })
    };
    let items = lines(ReportStatus::Failed, Severity::Failure, "failed")
        .chain(lines(
            ReportStatus::Warning,
            Severity::Warning,
            "ended with warnings",
        ))
        .collect();
    let problems = [
        found(failed, "backup failed", "backups failed"),
        found(warned, "backup with warnings", "backups with warnings"),
    ];
    (
        Section {
            title: "Backups",
            summary: Line::new(severity, text, ACTIVITY),
            items,
        },
        problems.into_iter().flatten().collect(),
    )
}

fn overdue(targets: &[TargetRow], clock: Clock<'_>) -> Part {
    let items: Vec<Line> = targets
        .iter()
        .filter_map(|target| {
            let since = if stats::overdue_since(target, clock.now, clock.timezone).is_some() {
                target
                    .last_success_at
                    .map(|at| format!("last successful backup {}", clock.words(at)))
            } else {
                stats::never_succeeded(target, clock.now, clock.timezone)
                    .then(|| "no successful backup yet".to_owned())
            }?;
            Some(Line::new(
                Severity::Failure,
                format!(
                    "{} on {}: {since}",
                    target.schedule_name.as_deref().unwrap_or_default(),
                    target.hostname
                ),
                format!("/schedules/{}", target.schedule_id),
            ))
        })
        .collect();
    let summary = if items.is_empty() {
        Line::new(
            Severity::Success,
            "No backup is overdue".to_owned(),
            "/schedules",
        )
    } else {
        Line::new(
            Severity::Failure,
            counted(items.len(), "backup is overdue", "backups are overdue"),
            "/schedules",
        )
    };
    let problems = found(items.len(), "backup overdue", "backups overdue");
    (
        Section {
            title: "Overdue",
            summary,
            items,
        },
        problems.into_iter().collect(),
    )
}

fn quotas(repos: &[RepositoryRow]) -> Part {
    let items: Vec<Line> = repos
        .iter()
        .filter_map(|repo| {
            let (severity, word, limit) = match stats::repository_quota_status(repo) {
                DashboardQuotaStatus::Critical => {
                    (Severity::Failure, "critical", repo.critical_bytes)
                }
                DashboardQuotaStatus::Warning => (Severity::Warning, "warning", repo.warn_bytes),
                DashboardQuotaStatus::Unconfigured | DashboardQuotaStatus::Healthy => return None,
            };
            Some(Line::new(
                severity,
                format!(
                    "{}: {} used, over its {word} threshold of {}",
                    repo.repo_name,
                    format_bytes(repo.deduplicated_size),
                    format_bytes(limit.unwrap_or_default()),
                ),
                format!("/repos/{}", repo.repo_id),
            ))
        })
        .collect();
    let severity = [Severity::Failure, Severity::Warning]
        .into_iter()
        .find(|severity| items.iter().any(|item| item.severity == *severity))
        .unwrap_or(Severity::Success);
    let text = if items.is_empty() {
        "No repository is near its quota".to_owned()
    } else {
        counted(
            items.len(),
            "repository is near or over its quota",
            "repositories are near or over their quota",
        )
    };
    let problems = found(
        items.len(),
        "repository near or over quota",
        "repositories near or over quota",
    );
    (
        Section {
            title: "Quotas",
            summary: Line::new(severity, text, "/repos"),
            items,
        },
        problems.into_iter().collect(),
    )
}

/// "grew by 1.2 GiB to 40 GiB".
fn change(before: i64, after: i64) -> String {
    let to = format_bytes(after);
    match after.saturating_sub(before) {
        0 => format!("unchanged at {to}"),
        grown if grown > 0 => format!("grew by {} to {to}", format_bytes(grown)),
        shrunk => format!(
            "shrank by {} to {to}",
            format_bytes(shrunk.saturating_abs())
        ),
    }
}

fn growth(rows: &[RepoGrowthRow]) -> Part {
    let mut changed: Vec<(i64, Line)> = rows
        .iter()
        .filter(|row| row.size_before != Some(row.size_after))
        .map(|row| {
            let (by, text) = match row.size_before {
                Some(before) => (
                    row.size_after.saturating_sub(before).saturating_abs(),
                    change(before, row.size_after),
                ),
                None => (
                    row.size_after,
                    format!("first measured, {}", format_bytes(row.size_after)),
                ),
            };
            let line = Line::new(
                Severity::Info,
                format!("{}: {text}", row.repo_name),
                format!("/repos/{}", row.repo_id),
            );
            (by, line)
        })
        .collect();
    changed.sort_by_key(|(by, _)| std::cmp::Reverse(*by));
    let text = if rows.is_empty() {
        "No repository has been measured yet".to_owned()
    } else {
        // One first measured now did not grow by all it holds.
        let before = rows
            .iter()
            .map(|row| row.size_before.unwrap_or(row.size_after))
            .sum();
        let after = rows.iter().map(|row| row.size_after).sum();
        format!("Repositories {}", change(before, after))
    };
    (
        Section {
            title: "Storage",
            summary: Line::new(Severity::Info, text, "/repos"),
            items: changed.into_iter().map(|(_, line)| line).collect(),
        },
        Vec::new(),
    )
}

fn offline(agents: &[OfflineAgent], all: usize, clock: Clock<'_>) -> Part {
    let items: Vec<Line> = agents
        .iter()
        .map(|agent| {
            let seen = agent.last_seen_at.map_or_else(
                || "never connected".to_owned(),
                |at| format!("last seen {}", clock.words(at)),
            );
            let domain = agent.domain.as_deref().filter(|domain| !domain.is_empty());
            let (name, query) = domain.map_or_else(
                || (agent.hostname.clone(), String::new()),
                |domain| {
                    (
                        format!("{} ({domain})", agent.hostname),
                        format!("?domain={}", percent_encode_query_value(domain)),
                    )
                },
            );
            Line::new(
                Severity::Warning,
                format!("{name}: {seen}"),
                format!(
                    "/agents/{}{query}",
                    percent_encode_query_value(&agent.hostname)
                ),
            )
        })
        .collect();
    let (severity, text) = match (items.len(), all) {
        (0, 0) => (Severity::Info, "No agents".to_owned()),
        (0, all) => (
            Severity::Success,
            format!("{} online", counted(all, "agent", "agents")),
        ),
        (down, all) => (
            Severity::Warning,
            format!("{down} of {} offline", counted(all, "agent", "agents")),
        ),
    };
    let problems = found(items.len(), "agent offline", "agents offline");
    (
        Section {
            title: "Agents",
            summary: Line::new(severity, text, "/agents"),
            items,
        },
        problems.into_iter().collect(),
    )
}

fn checks(checks: &[CheckResultRow], maintenance: &[MaintenanceResultRow]) -> Part {
    let verifies = checks.iter().filter(|check| check.is_verify).count();
    let ran = [
        found(checks.len().saturating_sub(verifies), "check", "checks"),
        found(verifies, "verification", "verifications"),
        found(maintenance.len(), "maintenance run", "maintenance runs"),
    ];
    let ran: Vec<String> = ran.into_iter().flatten().collect();
    let failed_checks = checks.iter().filter(|check| !check.success).map(|check| {
        let kind = if check.is_verify {
            "verification"
        } else {
            "check"
        };
        Line::new(
            Severity::Failure,
            format!("{} on {}: {kind} failed", check.repo_name, check.hostname),
            check.schedule_id.map_or_else(
                || format!("/repos/{}", check.repo_id),
                |id| format!("/schedules/{id}"),
            ),
        )
    });
    let failed_maintenance = maintenance.iter().filter(|run| !run.success).map(|run| {
        Line::new(
            Severity::Failure,
            format!("{}: maintenance failed or was stopped", run.repo_name),
            format!("/repos/{}", run.repo_id),
        )
    });
    let items: Vec<Line> = failed_checks.chain(failed_maintenance).collect();
    let (severity, text) = if ran.is_empty() {
        (Severity::Info, "No checks or verifications ran".to_owned())
    } else if items.is_empty() {
        (
            Severity::Success,
            format!("{} ran without a problem", ran.join(", ")),
        )
    } else {
        (
            Severity::Failure,
            format!("{} ran, {} failed", ran.join(", "), items.len()),
        )
    };
    let problems = found(items.len(), "check failed", "checks failed");
    (
        Section {
            title: "Checks",
            summary: Line::new(severity, text, "/schedules"),
            items,
        },
        problems.into_iter().collect(),
    )
}

#[cfg(test)]
mod tests;
