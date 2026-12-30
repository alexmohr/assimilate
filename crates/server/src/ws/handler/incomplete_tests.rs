// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! A backup that lost a source while borg was reading it, from its report to
//! the archive set aside and the one catch-up it gets.

use std::time::Duration;

use shared::{
    protocol::{AgentToServer, ServerToAgent},
    time::Timestamp,
    types::{BackupReport, BackupStatus, BackupWarningKind, IncompleteArchives, SystemEventType},
};
use sqlx::PgPool;

use super::handle_agent_message;
use crate::{
    AppState,
    db::{self, incomplete_archives::list_due_catch_ups},
    incomplete::{CATCH_UP_DELAY_MINUTES, archives_of, run_due_catch_ups},
    test_support::{
        backup_report, build_test_state, expect_backup_completion, insert_agent_schedule,
        insert_test_repo, install_fake_borg,
    },
};

const HOSTNAME: &str = "db-1";
const ARCHIVE: &str = "db-1-s1-2026-06-05T12:00:00";
const SET_ASIDE: &str = "incomplete:db-1-s1-2026-06-05T12:00:00";

pub(super) struct Fixture {
    pub(super) state: AppState,
    agent_id: i64,
    pub(super) repo_id: i64,
    schedule_id: i64,
}

impl Fixture {
    /// An agent backing up into one repository, the next regular run of its
    /// schedule a day away.
    pub(super) async fn new(pool: PgPool) -> Self {
        let state = build_test_state(pool, b"incomplete-tests-key");
        let agent = db::insert_agent(&state.pool, HOSTNAME, None, "hash", None, None)
            .await
            .unwrap();
        let repo_id = insert_test_repo(&state, "incomplete").await;
        db::update_repo_ssh_host_key(&state.pool, repo_id, "ssh-ed25519 AAAATEST")
            .await
            .unwrap();
        let schedule_id = insert_agent_schedule(&state.pool, repo_id, agent.id, "nightly").await;
        let fixture = Self {
            state,
            agent_id: agent.id,
            repo_id,
            schedule_id,
        };
        fixture.next_run_in(shared::time::days(1)).await;
        fixture
    }

    async fn next_run_in(&self, span: shared::time::SignedDuration) {
        let next = Timestamp::now().checked_add(span).unwrap();
        sqlx::query!(
            "UPDATE schedules SET next_run_at = $2 WHERE id = $1",
            self.schedule_id,
            next,
        )
        .execute(&self.state.pool)
        .await
        .unwrap();
    }

    /// Has the agent report a run that wrote `archive_name`.
    async fn report(&self, status: BackupStatus, archive_name: Option<&str>, incomplete: bool) {
        let mut report = backup_report(self.agent_id, self.repo_id, Some(self.schedule_id));
        report.status = status;
        report.archive_name = archive_name.map(str::to_owned);
        self.deliver_expected(report, incomplete).await;
    }

    /// Has the agent report a run that failed with `error`.
    pub(super) async fn report_failure(&self, error: &str) {
        let mut report = backup_report(self.agent_id, self.repo_id, Some(self.schedule_id));
        report.status = BackupStatus::Failed;
        report.archive_name = None;
        report.error_message = Some(error.to_owned());
        self.deliver_expected(report, false).await;
    }

    async fn deliver_expected(&self, report: BackupReport, incomplete: bool) {
        expect_backup_completion(
            &self.state.pool,
            self.agent_id,
            self.repo_id,
            report.started_at,
        )
        .await;
        self.deliver(report, incomplete).await;
    }

    /// Hands the server the result `report` and waits for what it sets off.
    async fn deliver(&self, report: BackupReport, incomplete: bool) {
        let message = serde_json::to_string(&AgentToServer::BackupCompleted {
            report,
            warning_kind: BackupWarningKind::General,
            incomplete,
            only_canary_failed: false,
        })
        .unwrap();
        handle_agent_message(&message, HOSTNAME, self.agent_id, &self.state).await;
        self.state
            .background_task_tracker
            .assert_idle(Duration::from_secs(20))
            .await;
    }

    async fn archives(&self) -> IncompleteArchives {
        archives_of(&self.state.pool, self.repo_id).await.unwrap()
    }

    /// How many catch-ups are due once their delay is over.
    async fn due(&self) -> usize {
        list_due_catch_ups(&self.state.pool, after_the_delay())
            .await
            .unwrap()
            .len()
    }

    async fn connect(&self) -> tokio::sync::mpsc::Receiver<ServerToAgent> {
        let (tx, rx) = tokio::sync::mpsc::channel(32);
        self.state
            .registry
            .register(self.agent_id, tx, false, None, None)
            .await;
        rx
    }

    async fn catch_ups_recorded(&self) -> i64 {
        sqlx::query_scalar!(
            "SELECT COUNT(*) AS \"count!\" FROM system_events WHERE event_type = $1",
            SystemEventType::ScheduleCatchUp.to_string(),
        )
        .fetch_one(&self.state.pool)
        .await
        .unwrap()
    }
}

fn after_the_delay() -> Timestamp {
    Timestamp::now()
        .checked_add(shared::time::minutes(CATCH_UP_DELAY_MINUTES + 1))
        .unwrap()
}

/// A borg whose repository lists the one archive `name`.
fn borg_listing(name: &str) -> String {
    let start = "2026-06-05T12:00:00.000000";
    let listing = serde_json::json!({
        "archives": [
            {"name": name, "id": "id", "hostname": HOSTNAME, "start": start, "time": start},
        ],
    });
    format!(
        r#"#!/bin/sh
case "$1" in
  list | info) echo '{listing}' ;;
  rename) exit 0 ;;
  *) exit 2 ;;
esac
"#
    )
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn an_archive_the_agent_could_not_set_aside_is_set_aside_by_the_server(pool: PgPool) {
    let _gate = crate::borg::acquire_test_binary_gate().await;
    let (_dir, _borg) = install_fake_borg(&borg_listing(SET_ASIDE)).await;
    let fx = Fixture::new(pool).await;

    fx.report(BackupStatus::Warning, Some(ARCHIVE), true).await;

    assert_eq!(fx.archives().await, IncompleteArchives::SetAside);
    let names = db::incomplete_archives::list_incomplete_archives(&fx.state.pool, fx.repo_id)
        .await
        .unwrap();
    assert_eq!(names, vec![SET_ASIDE.to_owned()]);
}

/// Until the archive has its new name, every agent is told not to prune.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn an_archive_nobody_could_set_aside_stops_every_prune(pool: PgPool) {
    let _gate = crate::borg::acquire_test_binary_gate().await;
    let (_dir, _borg) = install_fake_borg("#!/bin/sh\nexit 2\n").await;
    let fx = Fixture::new(pool).await;
    let sent = async || {
        crate::config_assembler::assemble_config(
            &fx.state.pool,
            &fx.state.encryption_key,
            fx.agent_id,
        )
        .await
        .unwrap()
        .repos
        .iter()
        .map(|repo| repo.incomplete_archives)
        .collect::<Vec<_>>()
    };
    assert_eq!(sent().await, vec![IncompleteArchives::None]);

    fx.report(BackupStatus::Warning, Some(ARCHIVE), true).await;

    assert_eq!(sent().await, vec![IncompleteArchives::Unmarked]);
}

/// The server cannot tell the agent's lost rename from one that failed, but
/// borg can: the archive is there under its new name.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_rename_the_agent_did_not_hear_back_about_is_recognised(pool: PgPool) {
    let _gate = crate::borg::acquire_test_binary_gate().await;
    let script = borg_listing(SET_ASIDE).replace("rename) exit 0", "rename) exit 2");
    let (_dir, _borg) = install_fake_borg(&script).await;
    let fx = Fixture::new(pool).await;

    fx.report(BackupStatus::Warning, Some(ARCHIVE), true).await;

    assert_eq!(fx.archives().await, IncompleteArchives::SetAside);
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn an_archive_stays_unmarked_when_borg_cannot_be_run(pool: PgPool) {
    let _gate = crate::borg::acquire_test_binary_gate().await;
    let _borg = crate::borg::override_binary_for_tests("/nonexistent/borg".into());
    let fx = Fixture::new(pool).await;

    fx.report(BackupStatus::Warning, Some(ARCHIVE), true).await;

    assert_eq!(fx.archives().await, IncompleteArchives::Unmarked);
}

/// Without a record that it is incomplete, the archive must not go on record
/// at all: the next prune would take it for a complete one.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_backup_that_cannot_be_marked_incomplete_is_not_recorded(pool: PgPool) {
    let _gate = crate::borg::acquire_test_binary_gate().await;
    let (_dir, _borg) = install_fake_borg("#!/bin/sh\nexit 2\n").await;
    let fx = Fixture::new(pool).await;
    sqlx::query!("ALTER TABLE backup_reports DROP COLUMN incomplete")
        .execute(&fx.state.pool)
        .await
        .unwrap();

    fx.report(BackupStatus::Warning, Some(ARCHIVE), true).await;

    let recorded = sqlx::query_scalar!(
        "SELECT COUNT(*) AS \"count!\" FROM backup_reports WHERE archive_name IS NOT NULL"
    )
    .fetch_one(&fx.state.pool)
    .await
    .unwrap();
    assert_eq!(recorded, 0);
}

/// The server may have given up on the run before its agent reports.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_run_the_server_gave_up_on_is_still_marked_incomplete(pool: PgPool) {
    let fx = Fixture::new(pool).await;
    let started_at = Timestamp::now();
    expect_backup_completion(&fx.state.pool, fx.agent_id, fx.repo_id, started_at).await;
    sqlx::query!(
        "UPDATE backup_reports SET status = 'failed', archive_name = $1",
        ARCHIVE
    )
    .execute(&fx.state.pool)
    .await
    .unwrap();

    db::incomplete_archives::mark_run_incomplete(
        &fx.state.pool,
        fx.agent_id,
        fx.repo_id,
        None,
        started_at,
    )
    .await
    .unwrap();

    assert_eq!(fx.archives().await, IncompleteArchives::Unmarked);
}

/// The late result of a run the server gave up on corrects the run without
/// passing its archive off as a complete one.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_late_result_corrects_its_run_and_keeps_it_incomplete(pool: PgPool) {
    let _gate = crate::borg::acquire_test_binary_gate().await;
    let (_dir, _borg) = install_fake_borg("#!/bin/sh\nexit 2\n").await;
    let fx = Fixture::new(pool).await;
    let mut report = backup_report(fx.agent_id, fx.repo_id, Some(fx.schedule_id));
    report.status = BackupStatus::Warning;
    report.archive_name = Some(ARCHIVE.to_owned());
    expect_backup_completion(&fx.state.pool, fx.agent_id, fx.repo_id, report.started_at).await;
    sqlx::query!("UPDATE backup_reports SET status = 'failed', abandoned = true")
        .execute(&fx.state.pool)
        .await
        .unwrap();

    fx.deliver(report, true).await;

    let run = sqlx::query!("SELECT status, abandoned, incomplete FROM backup_reports")
        .fetch_one(&fx.state.pool)
        .await
        .unwrap();
    assert_eq!(run.status, BackupStatus::Warning.to_string());
    assert!(!run.abandoned);
    assert!(run.incomplete);
    assert_eq!(fx.archives().await, IncompleteArchives::Unmarked);
}

/// The failed run lists no archive; the one it left behind is imported under
/// its new name, still known to be incomplete.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn an_incomplete_archive_of_a_failed_run_is_set_aside_and_imported(pool: PgPool) {
    let _gate = crate::borg::acquire_test_binary_gate().await;
    let (_dir, _borg) = install_fake_borg(&borg_listing(SET_ASIDE)).await;
    let fx = Fixture::new(pool).await;

    fx.report(BackupStatus::Failed, Some(ARCHIVE), true).await;

    assert_eq!(fx.archives().await, IncompleteArchives::SetAside);
    let listed = sqlx::query_scalar!(
        "SELECT status FROM backup_reports WHERE repo_id = $1 AND archive_name = $2 AND incomplete",
        fx.repo_id,
        SET_ASIDE,
    )
    .fetch_all(&fx.state.pool)
    .await
    .unwrap();
    assert_eq!(listed, vec![BackupStatus::Success.to_string()]);
}

/// What an agent sends after a source did not exist: the run failed and lists
/// no archive, as the agent has set it aside already.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_failed_run_whose_agent_set_its_archive_aside_is_tried_once_more(pool: PgPool) {
    let _gate = crate::borg::acquire_test_binary_gate().await;
    let (_dir, _borg) = install_fake_borg(&borg_listing(SET_ASIDE)).await;
    let fx = Fixture::new(pool).await;

    fx.report(BackupStatus::Failed, None, true).await;

    assert_eq!(fx.archives().await, IncompleteArchives::SetAside);
    assert_eq!(fx.due().await, 1);
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_source_that_stays_broken_gets_one_catch_up_per_regular_run(pool: PgPool) {
    let _gate = crate::borg::acquire_test_binary_gate().await;
    let (_dir, _borg) = install_fake_borg(&borg_listing(SET_ASIDE)).await;
    let fx = Fixture::new(pool).await;
    let mut to_agent = fx.connect().await;

    fx.report(BackupStatus::Warning, Some(SET_ASIDE), true)
        .await;
    run_due_catch_ups(&fx.state, Timestamp::now()).await;
    assert_eq!(fx.catch_ups_recorded().await, 0, "not before its delay");

    run_due_catch_ups(&fx.state, after_the_delay()).await;
    assert_eq!(fx.catch_ups_recorded().await, 1);
    let sent = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            if let ServerToAgent::RunBackupNow { repo_id, .. } = to_agent.recv().await.unwrap() {
                break repo_id.0;
            }
        }
    })
    .await
    .expect("the agent is sent the catch-up");
    assert_eq!(sent, fx.repo_id);

    // The catch-up fares no better, and does not queue another.
    db::incomplete_archives::mark_imported_set_aside(&fx.state.pool, fx.repo_id)
        .await
        .unwrap();
    queue_again(&fx).await;
    assert_eq!(fx.due().await, 0);

    // The dispatch set the next run by the schedule's own time, 03:00: shortly
    // before it, no catch-up would fit in between.
    fx.next_run_in(shared::time::days(1)).await;
    // The next regular run may have one of its own.
    sqlx::query!("UPDATE incomplete_catch_ups SET expires_at = NOW() - INTERVAL '1 minute'")
        .execute(&fx.state.pool)
        .await
        .unwrap();
    queue_again(&fx).await;
    assert_eq!(fx.due().await, 1);
}

/// What an incomplete run does about its catch-up, without a second report.
async fn queue_again(fx: &Fixture) {
    crate::incomplete::settle_run(
        &fx.state.pool,
        crate::incomplete::FinishedTarget {
            schedule_id: fx.schedule_id,
            agent_id: fx.agent_id,
            repo_id: fx.repo_id,
            started_at: Timestamp::now(),
        },
        true,
    )
    .await;
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_complete_backup_cancels_the_catch_up(pool: PgPool) {
    let _gate = crate::borg::acquire_test_binary_gate().await;
    let (_dir, _borg) = install_fake_borg("#!/bin/sh\nexit 2\n").await;
    let fx = Fixture::new(pool).await;
    queue_again(&fx).await;
    assert_eq!(fx.due().await, 1);

    fx.report(BackupStatus::Failed, None, false).await;
    assert_eq!(fx.due().await, 1, "a failed run wrote no complete archive");

    fx.report(BackupStatus::Success, None, false).await;
    assert_eq!(fx.due().await, 0);
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_catch_up_past_the_schedules_cutoff_is_dropped(pool: PgPool) {
    let fx = Fixture::new(pool).await;
    let _to_agent = fx.connect().await;
    // The schedule's cutoff is two hours.
    fx.next_run_in(shared::time::hours(2)).await;
    queue_again(&fx).await;

    run_due_catch_ups(&fx.state, after_the_delay()).await;

    assert_eq!(fx.catch_ups_recorded().await, 0);
    assert_eq!(fx.due().await, 0);
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_catch_up_waits_for_an_agent_that_is_away(pool: PgPool) {
    let fx = Fixture::new(pool).await;
    queue_again(&fx).await;

    run_due_catch_ups(&fx.state, after_the_delay()).await;
    assert_eq!(fx.due().await, 1);

    sqlx::query!(
        "UPDATE schedules SET enabled = false WHERE id = $1",
        fx.schedule_id
    )
    .execute(&fx.state.pool)
    .await
    .unwrap();
    assert_eq!(fx.due().await, 0, "a disabled schedule catches nothing up");
}
