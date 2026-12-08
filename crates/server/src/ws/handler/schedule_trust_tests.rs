// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! What an agent's backup report may claim: the schedule it names must run on
//! that agent and write into the reported repository, and a repository size
//! only the agent vouches for must not stop other hosts' schedules.

use std::time::Duration;

use shared::{
    crypto::{derive_key, encrypt_passphrase},
    protocol::AgentToServer,
    time::Timestamp,
    types::{AgentId, BackupReport, BackupStatus, QuotaAction, RepoId, ReportId},
};
use sqlx::PgPool;

use super::{handle_agent_message, quota::check_repo_quota_after_backup, resolve_agent_schedule};
use crate::{
    AppState,
    db::{self, AgentRow, InsertRepoParams, RepoRow, ScheduleParams},
};

const KEY_MATERIAL: &[u8] = b"handler-test-secret-key";

fn build_test_state(pool: PgPool) -> AppState {
    crate::test_support::build_test_state(pool, KEY_MATERIAL)
}

async fn add_agent(pool: &PgPool, hostname: &str) -> AgentRow {
    db::insert_agent(pool, hostname, None, "hash", None, None)
        .await
        .unwrap()
}

async fn add_repo(pool: &PgPool, name: &str, ssh_host: &str) -> RepoRow {
    let passphrase_encrypted =
        encrypt_passphrase("test-passphrase", &derive_key(KEY_MATERIAL).unwrap()).unwrap();
    db::insert_repo(
        pool,
        &InsertRepoParams {
            name,
            repo_path: &format!("/backups/{name}"),
            ssh_user: "backup",
            ssh_host,
            ssh_port: 22,
            passphrase_encrypted: &passphrase_encrypted,
            compression: "lz4",
            encryption: "repokey",
            owner_id: None,
            sync_schedule: None,
        },
    )
    .await
    .unwrap()
}

/// A schedule writing into `repo_id`, run by `agent_id` alone.
async fn add_schedule(pool: &PgPool, repo_id: i64, agent_id: i64, name: &str) -> i64 {
    let schedule = db::insert_schedule(
        pool,
        repo_id,
        &ScheduleParams::for_test(name, "0 3 * * *"),
        None,
    )
    .await
    .unwrap();
    db::insert_schedule_targets(pool, schedule.id, &[(agent_id, 0)])
        .await
        .unwrap();
    schedule.id
}

async fn schedule_enabled(pool: &PgPool, schedule_id: i64) -> bool {
    db::get_schedule_by_id(pool, schedule_id)
        .await
        .unwrap()
        .enabled
}

fn completed_message(
    agent_id: i64,
    repo_id: i64,
    schedule_id: Option<i64>,
    repo_unique_csize: i64,
) -> String {
    let started_at = Timestamp::utc(2026, 6, 5, 12, 0, 0).unwrap();
    let report = BackupReport {
        id: ReportId(1),
        agent_id: AgentId(agent_id),
        repo_id: RepoId(repo_id),
        schedule_id,
        started_at,
        finished_at: started_at.checked_add(shared::time::minutes(5)).unwrap(),
        status: BackupStatus::Success,
        original_size: 10,
        compressed_size: 10,
        deduplicated_size: 10,
        repo_unique_csize,
        files_processed: 1,
        duration_secs: 300,
        error_message: None,
        warnings: vec![],
        borg_version: Some("1.0.0".to_owned()),
        archive_name: None,
        borg_command: None,
        run_id: None,
    };
    serde_json::to_string(&AgentToServer::BackupCompleted {
        report,
        warning_kind: shared::types::BackupWarningKind::General,
    })
    .unwrap()
}

async fn report_completion(
    state: &AppState,
    agent: &AgentRow,
    repo_id: i64,
    schedule_id: Option<i64>,
    repo_unique_csize: i64,
) {
    let msg = completed_message(agent.id, repo_id, schedule_id, repo_unique_csize);
    handle_agent_message(&msg, &agent.hostname, agent.id, state).await;
    state
        .background_task_tracker
        .assert_idle(Duration::from_secs(10))
        .await;
}

async fn reported_schedule_ids(pool: &PgPool, agent_id: i64) -> Vec<Option<i64>> {
    db::list_reports_for_agent(pool, agent_id, None, 10, 0, None)
        .await
        .unwrap()
        .into_iter()
        .map(|report| report.schedule_id)
        .collect()
}

async fn set_measured_size(pool: &PgPool, repo_id: i64, deduplicated_size: i64) {
    db::update_repo_info_stats(
        pool,
        repo_id,
        &db::RepoInfoStats {
            deduplicated_size,
            ..Default::default()
        },
    )
    .await
    .unwrap();
}

async fn set_repo_quota(pool: &PgPool, repo_id: i64, critical_action: QuotaAction) {
    db::quota::upsert_quota(
        pool,
        repo_id,
        None,
        Some(100),
        QuotaAction::NotifyOnly,
        critical_action,
        true,
    )
    .await
    .unwrap();
}

/// An agent's own schedule on the repository, as its primary target or as a
/// further copy, is kept; another agent's schedule, or one of the agent's own
/// that writes elsewhere, is dropped.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn only_a_schedule_running_the_agent_on_the_repo_is_kept(pool: PgPool) {
    let agent = add_agent(&pool, "trust-agent-a").await;
    let other_agent = add_agent(&pool, "trust-agent-b").await;
    let repo = add_repo(&pool, "trust-repo", "trust.local").await;
    let elsewhere = add_repo(&pool, "trust-elsewhere", "trust.local").await;
    let own = add_schedule(&pool, repo.id, agent.id, "own").await;
    let foreign = add_schedule(&pool, repo.id, other_agent.id, "foreign").await;
    let own_elsewhere = add_schedule(&pool, elsewhere.id, agent.id, "own-elsewhere").await;
    let copy = add_schedule(&pool, elsewhere.id, agent.id, "copy").await;
    db::replace_schedule_repos(&pool, copy, &[(elsewhere.id, true), (repo.id, false)])
        .await
        .unwrap();

    let resolve = |schedule_id| {
        resolve_agent_schedule(
            &pool,
            agent.id,
            repo.id,
            schedule_id,
            &agent.hostname,
            "Test",
        )
    };
    assert_eq!(resolve(Some(own)).await, Some(own));
    assert_eq!(resolve(Some(copy)).await, Some(copy));
    assert_eq!(resolve(Some(foreign)).await, None);
    assert_eq!(resolve(Some(own_elsewhere)).await, None);
    assert_eq!(resolve(Some(i64::MAX)).await, None);
    assert_eq!(resolve(None).await, None);
}

/// A completion naming another agent's schedule, or one of the agent's own
/// schedules that does not write into the repository, is filed without one.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_completion_naming_a_foreign_schedule_is_filed_without_it(pool: PgPool) {
    let agent = add_agent(&pool, "trust-agent-a").await;
    let other_agent = add_agent(&pool, "trust-agent-b").await;
    let repo = add_repo(&pool, "trust-repo", "trust.local").await;
    let elsewhere = add_repo(&pool, "trust-elsewhere", "trust.local").await;
    add_schedule(&pool, repo.id, agent.id, "own").await;
    let foreign = add_schedule(&pool, repo.id, other_agent.id, "foreign").await;
    let own_elsewhere = add_schedule(&pool, elsewhere.id, agent.id, "own-elsewhere").await;
    let state = build_test_state(pool.clone());

    report_completion(&state, &agent, repo.id, Some(foreign), 1).await;
    assert_eq!(reported_schedule_ids(&pool, agent.id).await, vec![None]);

    let msg = serde_json::to_string(&AgentToServer::BackupStarted {
        repo_id: RepoId(repo.id),
        schedule_id: Some(own_elsewhere),
        started_at: Timestamp::utc(2026, 6, 6, 12, 0, 0).unwrap(),
        borg_command: None,
        run_id: None,
    })
    .unwrap();
    handle_agent_message(&msg, &agent.hostname, agent.id, &state).await;
    assert_eq!(
        reported_schedule_ids(&pool, agent.id).await,
        vec![None, None]
    );
}

/// `disable_schedule` disables the schedule that ran the breaching backup;
/// naming another agent's schedule disables only the reporting agent's own.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_forged_schedule_id_cannot_disable_another_agents_schedule(pool: PgPool) {
    let agent = add_agent(&pool, "trust-agent-a").await;
    let other_agent = add_agent(&pool, "trust-agent-b").await;
    let repo = add_repo(&pool, "trust-repo", "trust.local").await;
    let own = add_schedule(&pool, repo.id, agent.id, "own").await;
    let foreign = add_schedule(&pool, repo.id, other_agent.id, "foreign").await;
    set_repo_quota(&pool, repo.id, QuotaAction::DisableSchedule).await;
    let state = build_test_state(pool.clone());

    report_completion(&state, &agent, repo.id, Some(foreign), 1_000).await;

    assert!(schedule_enabled(&pool, foreign).await);
    assert!(!schedule_enabled(&pool, own).await);
}

/// A size only the agent claims blocks that agent's own schedules on the
/// repository; once the server's own measurement agrees, every schedule.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_forged_repo_size_blocks_only_the_reporting_agents_schedules(pool: PgPool) {
    let agent = add_agent(&pool, "trust-agent-a").await;
    let other_agent = add_agent(&pool, "trust-agent-b").await;
    let repo = add_repo(&pool, "trust-repo", "trust.local").await;
    let own = add_schedule(&pool, repo.id, agent.id, "own").await;
    let foreign = add_schedule(&pool, repo.id, other_agent.id, "foreign").await;
    set_repo_quota(&pool, repo.id, QuotaAction::BlockBackups).await;
    set_measured_size(&pool, repo.id, 10).await;
    let state = build_test_state(pool.clone());

    report_completion(&state, &agent, repo.id, Some(own), 1_000_000).await;
    assert!(!schedule_enabled(&pool, own).await);
    assert!(schedule_enabled(&pool, foreign).await);

    set_measured_size(&pool, repo.id, 500).await;
    report_completion(&state, &agent, repo.id, None, 1_000_000).await;
    assert!(!schedule_enabled(&pool, foreign).await);
}

/// A server quota breach only the agent's figure shows blocks that agent's
/// schedules on the host, not another agent's schedule for another repository
/// there; once the host's measured total agrees, it does.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_forged_repo_size_cannot_block_another_agents_schedules_on_the_host(pool: PgPool) {
    let agent = add_agent(&pool, "trust-agent-a").await;
    let other_agent = add_agent(&pool, "trust-agent-b").await;
    let repo = add_repo(&pool, "trust-repo-a", "shared-trust.local").await;
    let other_repo = add_repo(&pool, "trust-repo-b", "shared-trust.local").await;
    let own = add_schedule(&pool, repo.id, agent.id, "own").await;
    let foreign = add_schedule(&pool, other_repo.id, other_agent.id, "foreign").await;
    db::server_quota::upsert_server_quota(
        &pool,
        "shared-trust.local",
        None,
        Some(100),
        QuotaAction::NotifyOnly,
        QuotaAction::BlockBackups,
        true,
    )
    .await
    .unwrap();
    let state = build_test_state(pool.clone());

    report_completion(&state, &agent, repo.id, Some(own), 1_000_000).await;
    assert!(!schedule_enabled(&pool, own).await);
    assert!(schedule_enabled(&pool, foreign).await);

    set_measured_size(&pool, other_repo.id, 150).await;
    report_completion(&state, &agent, repo.id, Some(own), 1_000_000).await;
    assert!(!schedule_enabled(&pool, foreign).await);
}

/// A schedule whose assignment cannot be checked is dropped, as an unknown
/// one would be.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_schedule_that_cannot_be_checked_is_dropped(pool: PgPool) {
    let agent = add_agent(&pool, "trust-agent-a").await;
    let repo = add_repo(&pool, "trust-repo", "trust.local").await;
    let own = add_schedule(&pool, repo.id, agent.id, "own").await;
    sqlx::query!("ALTER TABLE schedule_repos RENAME TO schedule_repos_hidden")
        .execute(&pool)
        .await
        .unwrap();

    let (resolved, logs) = crate::test_support::formatted_logs_while(Box::pin(
        resolve_agent_schedule(&pool, agent.id, repo.id, Some(own), &agent.hostname, "Test"),
    ))
    .await;

    assert_eq!(resolved, None);
    assert!(
        logs.contains("failed to check the schedule an agent reported"),
        "{logs}"
    );
}

/// When the server's own measurement cannot be read, nothing confirms the
/// agent's figure: the breach reaches only the reporting agent's schedules.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn an_unreadable_measurement_confirms_nothing(pool: PgPool) {
    let agent = add_agent(&pool, "trust-agent-a").await;
    let other_agent = add_agent(&pool, "trust-agent-b").await;
    let repo = add_repo(&pool, "trust-repo", "trust.local").await;
    let own = add_schedule(&pool, repo.id, agent.id, "own").await;
    let foreign = add_schedule(&pool, repo.id, other_agent.id, "foreign").await;
    set_repo_quota(&pool, repo.id, QuotaAction::BlockBackups).await;
    set_measured_size(&pool, repo.id, 1_000).await;
    sqlx::query!("ALTER TABLE repo_stats RENAME TO repo_stats_hidden")
        .execute(&pool)
        .await
        .unwrap();
    let state = build_test_state(pool.clone());

    let ((), logs) =
        crate::test_support::formatted_logs_while(Box::pin(check_repo_quota_after_backup(
            &state,
            &agent.hostname,
            agent.id,
            repo.id,
            Some(own),
            1_000,
            &repo.name,
        )))
        .await;

    assert!(
        logs.contains("failed to read the repository's measured size"),
        "{logs}"
    );
    assert!(!schedule_enabled(&pool, own).await);
    assert!(schedule_enabled(&pool, foreign).await);
    state
        .background_task_tracker
        .assert_idle(Duration::from_secs(10))
        .await;
}
