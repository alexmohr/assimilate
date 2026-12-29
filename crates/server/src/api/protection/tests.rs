// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use shared::{
    protection::{ProtectionRule, RuleResult},
    types::{DeploymentMode, ScheduleType},
};
use sqlx::PgPool;

use super::*;
use crate::{
    db::summary_reports::{CheckResult, insert_check_result},
    restore_tests::tests::Fixture,
    server_backup::kit,
    test_support::{grant_repo_view, insert_auth_user, insert_test_repo, make_admin},
};

async fn listed(state: &AppState, auth: &AuthUser) -> Vec<HostProtection> {
    list_host_protection(State(state.clone()), auth.clone())
        .await
        .unwrap()
        .0
}

async fn only(state: &AppState, auth: &AuthUser) -> HostProtection {
    let mut hosts = listed(state, auth).await;
    assert_eq!(hosts.len(), 1);
    hosts.remove(0)
}

async fn admin(pool: &PgPool) -> AuthUser {
    let admin = insert_auth_user(pool, "admin").await;
    make_admin(pool, admin.user_id).await;
    admin
}

/// Has the fixture's agent finish a check of `kind` of its repository.
async fn checked(fixture: &Fixture, kind: ScheduleType, success: bool) {
    let result = CheckResult {
        agent_id: fixture.agent_id,
        repo_id: fixture.repo_id,
        kind,
        success,
    };
    insert_check_result(&fixture.state.pool, result)
        .await
        .unwrap();
}

fn rule(host: &HostProtection, rule: ProtectionRule) -> RuleResult {
    host.rules.iter().find(|r| r.rule == rule).unwrap().clone()
}

fn outcome(host: &HostProtection, of: ProtectionRule) -> RuleOutcome {
    rule(host, of).outcome
}

/// Someone who sees one of two copies gets the very same answer as when there
/// is no other copy: neither the score, nor a rule, nor a name tells.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_score_says_nothing_about_what_the_user_may_not_see(pool: PgPool) {
    let fixture = Fixture::new(pool).await;
    let (state, pool) = (&fixture.state, &fixture.state.pool);
    let reader = insert_auth_user(pool, "reader").await;
    assert_eq!(listed(state, &reader).await, []);
    grant_repo_view(pool, reader.user_id, fixture.repo_id).await;
    let before = only(state, &reader).await;
    assert!(before.limited_view);

    let secret = insert_test_repo(state, "secret-vault").await;
    fixture.back_up_to(secret).await;
    // A schedule that checks the visible repository through the hidden one.
    sqlx::query!(
        "WITH s AS (INSERT INTO schedules (name, schedule_type, cron_expression, repo_id) VALUES \
         ('hidden check', 'check', '0 3 * * *', $1) RETURNING id) INSERT INTO schedule_repos \
         (schedule_id, repo_id, execution_order) SELECT id, $1, 0 FROM s",
        secret,
    )
    .execute(pool)
    .await
    .unwrap();
    sqlx::query!(
        "INSERT INTO agent_database_sources (agent_id, runtime, namespace, name) VALUES ($1, \
         'docker', '', 'db')",
        fixture.agent_id,
    )
    .execute(pool)
    .await
    .unwrap();
    crate::db::insert_agent(pool, "hidden-host", None, "hash", None, None)
        .await
        .unwrap();
    assert_eq!(only(state, &reader).await, before);

    let all = listed(state, &admin(pool).await).await;
    let names: Vec<_> = all.iter().map(|host| &*host.hostname).collect();
    assert_eq!(names, ["hidden-host", "web-01"]);
    let seen = all.last().unwrap();
    assert!(!seen.limited_view);
    assert_eq!(outcome(seen, ProtectionRule::SecondCopy), RuleOutcome::Met);
    assert_eq!(
        outcome(seen, ProtectionRule::Databases),
        RuleOutcome::Missing
    );
}

/// The facts as the database holds them: paths, checks, warnings, virtual
/// machines, the machine and its login.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn the_rules_read_the_facts_of_the_host(pool: PgPool) {
    use ProtectionRule::{
        AppendOnlyCopy, ConsistentFiles, Databases, OffsiteCopy, RepositoryCheck, VirtualMachines,
    };
    use RuleOutcome::{Met, Missing, NotApplicable, Unknown};

    let fixture = Fixture::new(pool).await;
    let (state, pool) = (&fixture.state, &fixture.state.pool);
    let admin = admin(pool).await;
    let bare = only(state, &admin).await;
    for (of, expected) in [
        (AppendOnlyCopy, Missing),
        (RepositoryCheck, Missing),
        (OffsiteCopy, Unknown),
        (VirtualMachines, NotApplicable),
        (Databases, NotApplicable),
        (ConsistentFiles, NotApplicable),
    ] {
        assert_eq!(outcome(&bare, of), expected, "{of}");
    }

    sqlx::query!(
        "UPDATE backup_reports SET status = 'warning', warnings = ARRAY['/var/log/a: file changed \
         while we backed it up']"
    )
    .execute(pool)
    .await
    .unwrap();
    sqlx::query!(
        "INSERT INTO append_only_logins (repo_host_id, ssh_user) SELECT repo_host_id, ssh_user \
         FROM repos"
    )
    .execute(pool)
    .await
    .unwrap();
    sqlx::query!(
        "UPDATE agents SET machine_id = (SELECT machine_id FROM repo_hosts LIMIT 1), \
         vm_snapshot_selection = 'all'"
    )
    .execute(pool)
    .await
    .unwrap();
    sqlx::query!(
        "INSERT INTO agent_vms (agent_id, name) VALUES ($1, 'mail')",
        fixture.agent_id
    )
    .execute(pool)
    .await
    .unwrap();
    for (kind, passed) in [(ScheduleType::Check, true), (ScheduleType::Verify, true)] {
        checked(&fixture, kind, passed).await;
    }
    let full = only(state, &admin).await;
    for (of, expected) in [
        (AppendOnlyCopy, Met),
        (RepositoryCheck, Met),
        (OffsiteCopy, Missing),
        (VirtualMachines, Missing),
        (ConsistentFiles, Missing),
    ] {
        assert_eq!(outcome(&full, of), expected, "{of}");
    }

    // One of the two failing is enough, whichever was last.
    checked(&fixture, ScheduleType::Verify, false).await;
    let failed = only(state, &admin).await;
    assert_eq!(outcome(&failed, RepositoryCheck), Missing);
}

/// A copy in S3 storage counts while it runs, succeeded last, is not behind and
/// was taken after a backup of the host.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_copy_in_s3_storage_counts_while_it_is_current(pool: PgPool) {
    let fixture = Fixture::new(pool).await;
    let (state, pool) = (&fixture.state, &fixture.state.pool);
    let admin = admin(pool).await;
    // The repository is on the host itself, so nothing else can be offsite.
    sqlx::query!("UPDATE agents SET machine_id = (SELECT machine_id FROM repo_hosts LIMIT 1)")
        .execute(pool)
        .await
        .unwrap();
    sqlx::query!("UPDATE backup_reports SET finished_at = NOW() - INTERVAL '10 hours'")
        .execute(pool)
        .await
        .unwrap();
    let schedule = Some(ProtectionFix::ScheduleTargets {
        schedule_id: fixture.schedule_id,
    });
    let settings = Some(ProtectionFix::RepositoryOffsiteCopy {
        repo_id: fixture.repo_id,
    });
    let offsite = async || rule(&only(state, &admin).await, ProtectionRule::OffsiteCopy).fix;
    assert_eq!(offsite().await, schedule);

    // Enabled, how the last copy ended, hours since it was taken and since it
    // was set up, and the limit.
    for (enabled, ended, taken, set_up, limit, expected) in [
        (true, Some("ok"), Some(9), 90, Some(48), None),
        (true, Some("ok"), Some(9), 90, None, None),
        (true, Some("ok"), Some(9), 90, Some(8), settings),
        (true, Some("failed"), Some(9), 90, None, settings),
        (
            true,
            Some("needs_confirmation"),
            Some(9),
            90,
            None,
            settings,
        ),
        (true, None, None, 90, Some(48), settings),
        // Too new to tell, or from before the backup.
        (true, None, None, 1, Some(48), schedule),
        (true, Some("ok"), Some(11), 90, Some(48), schedule),
        (false, Some("ok"), Some(9), 90, Some(48), schedule),
    ] {
        sqlx::query!("DELETE FROM offsite_copies")
            .execute(pool)
            .await
            .unwrap();
        sqlx::query!(
            "INSERT INTO offsite_copies (repo_id, enabled, endpoint, region, bucket, prefix, \
             access_key_id, secret_access_key_encrypted, cron_expression, after_maintenance, \
             max_lag_hours, last_outcome, last_synced_at, created_at) VALUES ($1, $2, '', '', '', \
             '', '', '', '', false, $3, $4, NOW() - make_interval(hours => $5), NOW() - \
             make_interval(hours => $6))",
            fixture.repo_id,
            enabled,
            limit,
            ended,
            taken,
            set_up,
        )
        .execute(pool)
        .await
        .unwrap();
        assert_eq!(
            offsite().await,
            expected,
            "{enabled} {ended:?} {taken:?} {set_up} {limit:?}"
        );
    }
}

/// The passphrases are kept once the server is backed up and a kit was exported.
/// Only an admin learns whether they are.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn key_escrow_follows_the_server_backup_and_its_kit(pool: PgPool) {
    use RuleOutcome::{Met, Missing, Unknown};

    let fixture = Fixture::new(pool).await;
    let (mut state, repo_id) = (fixture.state.clone(), fixture.repo_id);
    let pool = state.pool.clone();
    let admin = admin(&pool).await;
    let reader = insert_auth_user(&pool, "reader").await;
    grant_repo_view(&pool, reader.user_id, repo_id).await;
    let before = only(&state, &reader).await;
    assert_eq!(outcome(&before, ProtectionRule::KeyEscrow), Unknown);
    let never = rule(&only(&state, &admin).await, ProtectionRule::KeyEscrow);
    assert_eq!(never.outcome, Missing);
    assert_eq!(never.fix, Some(ProtectionFix::ServerBackup));

    sqlx::query!(
        "INSERT INTO server_backup_repos (repo_id) VALUES ($1)",
        repo_id
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query!(
        "INSERT INTO server_backup_runs (repo_id, finished_at, outcome) VALUES ($1, NOW(), 'ok')",
        repo_id
    )
    .execute(&pool)
    .await
    .unwrap();
    let no_kit = only(&state, &admin).await;
    assert_eq!(outcome(&no_kit, ProtectionRule::KeyEscrow), Missing);

    let contents = kit::contents(&pool, &state.encryption_key, &state.secret_key, &[repo_id])
        .await
        .unwrap();
    let fingerprint = kit::fingerprint(&contents, &state.encryption_key);
    db::server_backup::record_kit_export(&pool, &fingerprint)
        .await
        .unwrap();
    let kept = only(&state, &admin).await;
    assert_eq!(outcome(&kept, ProtectionRule::KeyEscrow), Met);
    assert_eq!(only(&state, &reader).await, before);

    state.deployment_mode = DeploymentMode::Desktop;
    let desktop = only(&state, &admin).await;
    assert_eq!(outcome(&desktop, ProtectionRule::KeyEscrow), Unknown);
}

/// Without what the user may see, or without the facts, there is an error and
/// no score.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_failing_query_gives_no_score(pool: PgPool) {
    let fixture = Fixture::new(pool).await;
    let state = &fixture.state;
    let reader = insert_auth_user(&state.pool, "reader").await;
    let read = || visible_protection(state, &reader, &[], Timestamp::now());
    assert!(read().await.is_ok());

    sqlx::query!("DROP TABLE repo_permissions CASCADE")
        .execute(&state.pool)
        .await
        .unwrap();
    assert!(matches!(read().await, Err(ApiError::Database(_))));

    sqlx::query!("DROP TABLE check_results")
        .execute(&state.pool)
        .await
        .unwrap();
    assert!(matches!(read().await, Err(ApiError::Database(_))));
}

/// A result that cannot be stored, such as one of a repository that is gone, is
/// only logged.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_check_that_cannot_be_recorded_is_logged(pool: PgPool) {
    let ((), logs) = crate::test_support::formatted_logs_while(Box::pin(
        crate::db::repo_checks::remember_server_check(&pool, 1, true),
    ))
    .await;
    assert!(
        logs.contains("failed to record how a check ended"),
        "{logs}"
    );
}

fn host(score: Option<u32>, fix: ProtectionFix) -> HostProtection {
    let result = |rule: ProtectionRule, detail: &str, fix| RuleResult {
        rule,
        outcome: RuleOutcome::Missing,
        points: rule.points(),
        detail: detail.to_owned(),
        fix: Some(fix),
    };
    HostProtection {
        agent_id: 7,
        hostname: "web-01".to_owned(),
        domain: None,
        score,
        limited_view: false,
        rules: vec![
            result(ProtectionRule::RecentBackup, "nightly is overdue", fix),
            result(ProtectionRule::SecondCopy, "one copy", fix),
        ],
    }
}

#[test]
fn only_a_low_score_that_nothing_else_reports_is_a_finding() {
    let fix = ProtectionFix::Schedule { schedule_id: 1 };
    let finding = low_score_finding(&host(Some(49), fix)).unwrap();
    assert_eq!(finding.id, "agent:7:protection:recent_backup,second_copy");
    assert_eq!(
        finding.reason,
        "Protection score 49: nightly is overdue; one copy"
    );
    assert!(low_score_finding(&host(Some(50), fix)).is_none());
    assert!(low_score_finding(&host(None, fix)).is_none());
    assert!(low_score_finding(&host(Some(0), ProtectionFix::NewSchedule)).is_none());
}

/// The check that maintenance runs before it prunes counts like any other.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn the_check_before_pruning_is_recorded(pool: PgPool) {
    let state = crate::test_support::build_test_state(pool, b"protection-secret-key");
    let repo_id = insert_test_repo(&state, "vault").await;
    crate::db::append_only::ensure_maintenance(&state.pool, repo_id, None)
        .await
        .unwrap();
    for (code, passed) in [(2, false), (0, true)] {
        let script = format!(
            "#!/bin/sh\nfor arg; do [ \"$arg\" = check ] && exit {code}; done\necho \
             '{{\"archives\": []}}'\n"
        );
        let (_dir, _guard) = crate::test_support::install_fake_borg(&script).await;
        crate::maintenance::run(&state, repo_id, "admin").await;
        let checks = crate::db::repo_checks::list(&state.pool).await.unwrap();
        let recorded: Vec<_> = checks
            .iter()
            .map(|c| (c.repo_id, c.failed, c.last_passed_at.is_some()))
            .collect();
        assert_eq!(recorded, [(repo_id, !passed, passed)]);
    }
}

/// A host whose score is low is on the dashboard until the user dismisses it.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_low_score_needs_attention_until_dismissed(pool: PgPool) {
    use crate::api::stats::{dashboard_overview, dismiss_finding};

    let fixture = Fixture::new(pool).await;
    let (state, pool) = (&fixture.state, &fixture.state.pool);
    let admin = admin(pool).await;
    // The last backup is long overdue.
    sqlx::query!("UPDATE backup_reports SET finished_at = NOW() - INTERVAL '9 days'")
        .execute(pool)
        .await
        .unwrap();
    let low = async || {
        let overview = dashboard_overview(State(state.clone()), admin.clone())
            .await
            .unwrap()
            .0;
        assert_eq!(overview.summary.needs_attention, overview.findings.len());
        overview
            .findings
            .into_iter()
            .filter(|finding| finding.kind == FindingKind::LowProtectionScore)
            .map(|finding| finding.id)
            .collect::<Vec<_>>()
    };
    let mut found = low().await;
    assert_eq!(found.len(), 1);
    dismiss_finding(
        State(state.clone()),
        admin.clone(),
        axum::extract::Path(found.remove(0)),
    )
    .await
    .unwrap();
    assert_eq!(low().await.len(), 0);
}
