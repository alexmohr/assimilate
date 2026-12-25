// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use super::*;

fn at(text: &str) -> Timestamp {
    Timestamp::parse_assuming_utc(text).unwrap()
}

static UTC: TimeZone = TimeZone::UTC;

fn clock() -> Clock<'static> {
    Clock {
        now: at("2026-12-25T07:00:00Z"),
        timezone: &UTC,
    }
}

fn texts(section: &Section) -> Vec<&str> {
    section
        .items
        .iter()
        .map(|item| item.text.as_str())
        .collect()
}

fn run(schedule_id: Option<i64>, status: ReportStatus, run_id: Option<&str>) -> FinishedRunRow {
    FinishedRunRow {
        schedule_id,
        schedule_name: schedule_id.map(|_| "Nightly".to_owned()),
        agent_id: 1,
        hostname: "web-01".to_owned(),
        repo_id: 7,
        repo_name: "offsite".to_owned(),
        status,
        run_id: run_id.map(str::to_owned),
    }
}

#[test]
fn backups_that_went_wrong_are_listed_once_per_schedule_worst_first() {
    let (section, problems) = backups(&[
        run(Some(3), ReportStatus::Success, None),
        run(Some(3), ReportStatus::Warning, Some("w1")),
        run(Some(3), ReportStatus::Failed, Some("f2")),
        run(Some(3), ReportStatus::Failed, Some("f1")),
        run(None, ReportStatus::Failed, None),
    ]);
    assert_eq!(
        section.summary.text,
        "5 backups ran: 2 succeeded (1 with warnings), 3 failed"
    );
    assert_eq!(section.summary.severity, Severity::Failure);
    assert_eq!(
        texts(&section),
        [
            "web-01 to offsite (Nightly): failed 2 times",
            "web-01 to offsite: failed",
            "web-01 to offsite (Nightly): ended with warnings",
        ]
    );
    let paths: Vec<_> = section
        .items
        .iter()
        .map(|item| item.path.as_str())
        .collect();
    assert_eq!(
        paths,
        [
            "/activity?category=backup&run_id=f2",
            "/activity?category=backup&hostname=web-01",
            "/activity?category=backup&run_id=w1",
        ]
    );
    assert_eq!(problems, ["3 backups failed", "1 backup with warnings"]);
}

#[test]
fn backups_without_failures_are_a_success_and_warnings_a_warning() {
    let (section, problems) = backups(&[run(Some(3), ReportStatus::Success, None)]);
    assert_eq!(section.summary.text, "1 backup ran: 1 succeeded, 0 failed");
    assert_eq!(section.summary.severity, Severity::Success);
    assert_eq!((section.items.len(), problems.len()), (0, 0));

    let (section, _) = backups(&[run(Some(3), ReportStatus::Warning, None)]);
    assert_eq!(section.summary.severity, Severity::Warning);
    assert_eq!(
        backups(&[]).0.summary.text,
        "No backup finished in this time"
    );
}

/// A nightly target that last succeeded at `success` and has run since.
fn target(success: Option<Timestamp>) -> TargetRow {
    TargetRow {
        schedule_id: 3,
        schedule_name: Some("Nightly".to_owned()),
        cron_expression: "0 3 * * *".to_owned(),
        schedule_enabled: true,
        schedule_last_run_at: Some(at("2026-12-25T03:00:00Z")),
        next_run_at: None,
        agent_id: 1,
        hostname: "web-01".to_owned(),
        repo_id: 7,
        repo_name: "offsite".to_owned(),
        latest_report_id: None,
        latest_started_at: None,
        latest_finished_at: None,
        latest_failed: None,
        latest_warning: None,
        latest_started: None,
        latest_acknowledged: None,
        latest_message: None,
        last_success_at: success,
    }
}

#[test]
fn a_backup_that_did_not_succeed_in_time_is_overdue() {
    let (section, problems) = overdue(
        &[
            target(Some(at("2026-12-25T03:10:00Z"))),
            target(Some(at("2026-12-20T03:10:00Z"))),
            target(None),
        ],
        clock(),
    );
    assert_eq!(section.summary.text, "2 backups are overdue");
    assert_eq!(
        texts(&section),
        [
            "Nightly on web-01: last successful backup Sun 20 Dec 2026, 03:10",
            "Nightly on web-01: no successful backup yet",
        ]
    );
    assert!(section.items.iter().all(|item| item.path == "/schedules/3"));
    assert_eq!(problems, ["2 backups overdue"]);
}

#[test]
fn nothing_overdue_is_said_so() {
    let (section, problems) = overdue(&[target(Some(at("2026-12-25T03:10:00Z")))], clock());
    assert_eq!(section.summary.text, "No backup is overdue");
    assert_eq!(section.summary.severity, Severity::Success);
    assert_eq!(problems.len(), 0);
}

fn repo(name: &str, used: i64, warn: Option<i64>, critical: Option<i64>) -> RepositoryRow {
    RepositoryRow {
        repo_id: 7,
        repo_name: name.to_owned(),
        deduplicated_size: used,
        warn_bytes: warn,
        critical_bytes: critical,
        quota_enabled: Some(warn.is_some()),
        enabled_schedule_count: None,
        importing: false,
        import_error: None,
        last_synced_at: None,
    }
}

const GIB: i64 = 1 << 30;

#[test]
fn repositories_near_or_over_their_quota_are_listed() {
    let near = repo("near", 9 * GIB, Some(8 * GIB), Some(10 * GIB));
    let over = repo("over", 11 * GIB, Some(8 * GIB), Some(10 * GIB));
    let fine = repo("fine", GIB, Some(8 * GIB), Some(10 * GIB));
    let free = repo("free", 99 * GIB, None, None);
    let (section, problems) = quotas(&[near.clone(), over, fine.clone(), free]);
    assert_eq!(
        texts(&section),
        [
            "near: 9.0 GiB used, over its warning threshold of 8.0 GiB",
            "over: 11.0 GiB used, over its critical threshold of 10.0 GiB",
        ]
    );
    assert_eq!(section.summary.severity, Severity::Failure);
    assert_eq!(
        section.summary.text,
        "2 repositories are near or over their quota"
    );
    assert_eq!(problems, ["2 repositories near or over quota"]);

    assert_eq!(quotas(&[near]).0.summary.severity, Severity::Warning);
    let (section, problems) = quotas(&[fine]);
    assert_eq!(section.summary.text, "No repository is near its quota");
    assert_eq!(section.summary.severity, Severity::Success);
    assert_eq!(problems.len(), 0);
}

#[test]
fn storage_growth_lists_the_largest_change_first() {
    let row = |name: &str, size_before, size_after| RepoGrowthRow {
        repo_id: 7,
        repo_name: name.to_owned(),
        size_before,
        size_after,
    };
    let (section, problems) = growth(&[
        row("same", Some(GIB), GIB),
        row("grown", Some(GIB), 2 * GIB),
        row("new", None, 4 * GIB),
        row("pruned", Some(5 * GIB), 2 * GIB),
    ]);
    assert_eq!(
        texts(&section),
        [
            "new: first measured, 4.0 GiB",
            "pruned: shrank by 3.0 GiB to 2.0 GiB",
            "grown: grew by 1.0 GiB to 2.0 GiB",
        ]
    );
    assert_eq!(
        section.summary.text,
        "Repositories shrank by 2.0 GiB to 9.0 GiB"
    );
    assert_eq!(problems.len(), 0);
    assert_eq!(
        growth(&[row("same", Some(GIB), GIB)]).0.summary.text,
        "Repositories unchanged at 1.0 GiB"
    );
    assert_eq!(
        growth(&[]).0.summary.text,
        "No repository has been measured yet"
    );
}

#[test]
fn agents_offline_are_listed_with_when_they_were_last_seen() {
    let agent = |domain: Option<&str>, last_seen_at| OfflineAgent {
        hostname: "web 01".to_owned(),
        domain: domain.map(str::to_owned),
        last_seen_at,
    };
    let (section, problems) = offline(
        &[
            agent(None, Some(at("2026-12-24T22:15:00Z"))),
            agent(Some("lan & co"), None),
        ],
        3,
        clock(),
    );
    assert_eq!(section.summary.text, "2 of 3 agents offline");
    assert_eq!(
        texts(&section),
        [
            "web 01: last seen Thu 24 Dec 2026, 22:15",
            "web 01 (lan & co): never connected",
        ]
    );
    let paths: Vec<_> = section
        .items
        .iter()
        .map(|item| item.path.as_str())
        .collect();
    assert_eq!(
        paths,
        ["/agents/web%2001", "/agents/web%2001?domain=lan%20%26%20co"]
    );
    assert_eq!(problems, ["2 agents offline"]);
    assert_eq!(offline(&[], 1, clock()).0.summary.text, "1 agent online");
    assert_eq!(offline(&[], 0, clock()).0.summary.text, "No agents");
}

#[test]
fn checks_say_what_ran_and_what_failed() {
    let check = |is_verify, success, schedule_id| CheckResultRow {
        schedule_id,
        agent_id: 1,
        hostname: "web-01".to_owned(),
        repo_id: 7,
        repo_name: "offsite".to_owned(),
        is_verify,
        success,
    };
    let maintenance = |success| MaintenanceResultRow {
        repo_id: 8,
        repo_name: "vault".to_owned(),
        success,
    };
    let (section, problems) = checks(
        &[
            check(false, true, Some(4)),
            check(false, false, Some(4)),
            check(true, false, None),
        ],
        &[maintenance(true), maintenance(false)],
    );
    assert_eq!(
        section.summary.text,
        "2 checks, 1 verification, 2 maintenance runs ran, 3 failed"
    );
    assert_eq!(
        texts(&section),
        [
            "offsite on web-01: check failed",
            "offsite on web-01: verification failed",
            "vault: maintenance failed or was stopped",
        ]
    );
    let paths: Vec<_> = section
        .items
        .iter()
        .map(|item| item.path.as_str())
        .collect();
    assert_eq!(paths, ["/schedules/4", "/repos/7", "/repos/8"]);
    assert_eq!(problems, ["3 checks failed"]);

    let (section, problems) = checks(&[check(false, true, None)], &[]);
    assert_eq!(section.summary.text, "1 check ran without a problem");
    assert_eq!(section.summary.severity, Severity::Success);
    assert_eq!(problems.len(), 0);
    assert_eq!(
        checks(&[], &[]).0.summary.text,
        "No checks or verifications ran"
    );
}

#[test]
fn a_report_is_as_serious_as_its_worst_section() {
    use Severity::{Failure, Info, Success, Warning};

    let report = |severities: &[Severity]| Report {
        title: "Daily backup report",
        problems: Vec::new(),
        period: String::new(),
        sections: severities
            .iter()
            .map(|severity| Section {
                title: "Any",
                summary: Line::new(*severity, String::new(), "/"),
                items: Vec::new(),
            })
            .collect(),
    };
    assert_eq!(report(&[Success, Failure, Warning]).severity(), Failure);
    assert_eq!(report(&[Info, Warning]).severity(), Warning);
    assert_eq!(report(&[Info, Success]).severity(), Success);
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_report_needs_a_database_that_answers(pool: sqlx::PgPool) {
    let state = crate::test_support::build_test_state(pool.clone(), b"summary-report-test-key");
    pool.close().await;
    let now = Timestamp::now();
    let period = Period {
        from: now.saturating_sub(shared::time::days(1)),
        to: now,
    };
    let facts = Facts::load(
        &state,
        &shared::notifications::ChannelScope::default(),
        period,
    )
    .await;
    assert!(matches!(facts, Err(ApiError::Database(_))));
}
