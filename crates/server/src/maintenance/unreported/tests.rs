// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use std::slice;

use axum::{
    Json,
    extract::{Path, State},
};
use shared::{
    append_only::{AppendOnlyStatusResponse, MaintenanceOutcome},
    archive_names::{archive_name, set_aside_name},
    time::{SignedDuration, days, hours, minutes},
    types::BackupStatus,
};

use super::*;
use crate::{
    api::{append_only, auth::RequireAdmin},
    db::InsertReportParams,
    maintenance::{self, notices, real_host::RealHost},
    test_support::{build_test_state, insert_agent_schedule, insert_auth_user, insert_test_repo},
};

fn ago(time: SignedDuration) -> Timestamp {
    Timestamp::now().checked_sub(time).unwrap()
}

/// An append-only repository that a schedule of the host `web` backs up to.
struct Fixture {
    pool: PgPool,
    repo_id: i64,
    agent_id: i64,
    schedule_id: i64,
}

impl Fixture {
    async fn new(pool: PgPool) -> Self {
        let state = build_test_state(pool, b"unreported-archives");
        let repo_id = insert_test_repo(&state, "vault").await;
        db::append_only::ensure_maintenance(&state.pool, repo_id, None)
            .await
            .unwrap();
        Self::on(state.pool, repo_id).await
    }

    async fn on(pool: PgPool, repo_id: i64) -> Self {
        let agent = db::insert_agent(&pool, "web", None, "hash", None, None)
            .await
            .unwrap();
        Self {
            schedule_id: insert_agent_schedule(&pool, repo_id, agent.id, "nightly").await,
            pool,
            repo_id,
            agent_id: agent.id,
        }
    }

    /// The name of an archive the schedule would write, told apart by `id`.
    fn name(&self, id: &str) -> String {
        archive_name("web", Some(self.schedule_id), id)
    }

    /// Reports a run that took an hour, the way an agent does.
    async fn report(&self, archive: Option<&str>, started_at: Timestamp) {
        let report = self.run(archive, started_at);
        db::insert_backup_report(&self.pool, &report).await.unwrap();
    }

    fn run(&self, archive: Option<&str>, started_at: Timestamp) -> InsertReportParams {
        InsertReportParams {
            agent_id: self.agent_id,
            repo_id: self.repo_id,
            schedule_id: Some(self.schedule_id),
            started_at,
            finished_at: started_at.checked_add(hours(1)).unwrap(),
            status: BackupStatus::Success,
            original_size: 0,
            compressed_size: 0,
            deduplicated_size: 0,
            repo_unique_csize: 0,
            files_processed: 0,
            duration_secs: 3600,
            error_message: None,
            warnings: Vec::new(),
            borg_version: None,
            matched: true,
            archive_name: archive.map(str::to_owned),
            borg_command: None,
            run_id: None,
            failed_command_source: None,
        }
    }

    async fn look(&self, archives: &[(&str, Option<Timestamp>)]) -> Vec<String> {
        self.look_at(archives, Timestamp::now()).await
    }

    async fn look_at(
        &self,
        archives: &[(&str, Option<Timestamp>)],
        looked_at: Timestamp,
    ) -> Vec<String> {
        look(&self.pool, self.repo_id, &listing(archives), looked_at)
            .await
            .unwrap()
    }

    async fn noted(&self) -> Vec<String> {
        names_of(
            db::unreported_archives::list(&self.pool, self.repo_id)
                .await
                .unwrap(),
        )
    }
}

fn listing(archives: &[(&str, Option<Timestamp>)]) -> Listing {
    let archives: Vec<_> = archives
        .iter()
        .map(
            |(name, at)| serde_json::json!({ "name": name, "time": at.map(Timestamp::to_rfc3339) }),
        )
        .collect();
    Listing::parse(
        serde_json::json!({ "archives": archives })
            .to_string()
            .as_bytes(),
    )
    .unwrap()
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn an_archive_counts_once_the_run_that_wrote_it_is_reported(pool: PgPool) {
    let fx = Fixture::new(pool).await;
    let (old, new, planted) = (fx.name("old"), fx.name("new"), fx.name("planted"));
    let long_ago = Some(ago(days(30)));

    // The first look takes the repository as it is, and only that.
    assert_eq!(
        fx.look_at(&[(&old, long_ago)], ago(days(3))).await,
        Vec::<String>::new()
    );
    let day_ago = ago(days(1));
    let at = Some(day_ago.checked_add(minutes(30)).unwrap());
    let listed = [(old.as_str(), long_ago), (&new, at), (&planted, at)];
    assert_eq!(fx.look(&listed).await, [new.clone(), planted.clone()]);
    assert_eq!(fx.noted().await, [new.clone(), planted.clone()]);
    fx.report(Some(&new), day_ago).await;
    assert_eq!(fx.look(&listed).await, slice::from_ref(&planted));

    // A deletion that is due is as good as done, until it is taken back. While
    // it waits, a prune would still count the archive.
    db::append_only::queue_deletion(&fx.pool, fx.repo_id, &planted, "admin", false)
        .await
        .unwrap();
    assert_eq!(fx.look(&listed).await, slice::from_ref(&planted));
    db::append_only::end_deletion_delay(&fx.pool, fx.repo_id, &planted)
        .await
        .unwrap();
    assert_eq!(fx.look(&listed).await, Vec::<String>::new());
    assert_eq!(fx.noted().await, Vec::<String>::new());
    db::append_only::cancel_deletion(&fx.pool, fx.repo_id, &planted)
        .await
        .unwrap();
    assert_eq!(fx.look(&listed).await, slice::from_ref(&planted));

    // What was accounted for once stays so without its report.
    sqlx::query!("DELETE FROM backup_reports")
        .execute(&fx.pool)
        .await
        .unwrap();
    assert_eq!(fx.look(&listed).await, [planted]);
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_report_accounts_only_for_what_its_run_can_have_written(pool: PgPool) {
    let fx = Fixture::new(pool).await;
    assert_eq!(fx.look_at(&[], ago(days(7))).await, Vec::<String>::new());

    let start = ago(days(2));
    let within = Some(start.checked_add(minutes(30)).unwrap());
    let (named, unnamed) = (fx.name("named"), fx.name("unnamed"));
    fx.report(Some(&named), start).await;
    assert_eq!(
        fx.look_at(&[(&named, within)], ago(days(7))).await,
        Vec::<String>::new()
    );

    for (what, at) in [
        ("before the run", Some(ago(days(3)))),
        ("after the run", Some(ago(days(1)))),
        ("without a time", None),
    ] {
        let other = fx.name(what);
        fx.report(Some(&other), start).await;
        assert_eq!(fx.look(&[(&other, at)]).await, [other], "{what}");
    }

    // An agent that was stopped does not say what it wrote, but its run
    // still says when.
    assert_eq!(
        fx.look(&[(&unnamed, within)]).await,
        slice::from_ref(&unnamed)
    );
    fx.report(None, start).await;
    let none = Vec::<String>::new();
    assert_eq!(fx.look_at(&[(&unnamed, within)], ago(hours(1))).await, none);

    // A run from before the last look cannot have written what was not there.
    let backdated = fx.name("backdated");
    fx.report(Some(&backdated), start).await;
    assert_eq!(fx.look(&[(&backdated, within)]).await, [backdated]);

    // Setting an archive aside renames it; it may be older than that.
    let aside = fx.name("aside");
    let set_aside = set_aside_name(&aside);
    fx.report(Some(&set_aside), start).await;
    assert_eq!(fx.look(&[(&set_aside, within)]).await, none);
}

#[test]
fn a_run_without_a_name_accounts_for_one_archive_at_most() {
    let write = |&(name, unnamed_report): &(&str, Option<i64>)| WriteRow {
        archive_name: name.to_owned(),
        unnamed_report,
    };
    let accounted = |writes: &[(&str, Option<i64>)]| {
        let writes: Vec<_> = writes.iter().map(write).collect();
        let mut names = accounted_for(&writes);
        names.sort();
        names
    };
    let none = Vec::<String>::new();
    assert_eq!(accounted(&[]), none);
    assert_eq!(accounted(&[("a", Some(1))]), ["a"]);
    assert_eq!(accounted(&[("a", Some(1)), ("b", Some(1))]), none);

    // A run that named its archive leaves the other to the nameless one.
    let one_named = [("a", Some(1)), ("a", None), ("b", Some(1))];
    assert_eq!(accounted(&one_named), ["a", "b"]);

    // `a` and `b` both make room, so that `c` gets the only run it has.
    let chain = [
        ("a", Some(1)),
        ("a", Some(2)),
        ("a", Some(3)),
        ("b", Some(1)),
        ("b", Some(2)),
        ("c", Some(1)),
    ];
    assert_eq!(accounted(&chain), ["a", "b", "c"]);

    // Three for two runs, whichever comes first. `z` has nothing to do with it.
    let crowded = [
        ("a", Some(1)),
        ("a", Some(2)),
        ("b", Some(1)),
        ("c", Some(2)),
        ("z", Some(3)),
    ];
    assert_eq!(accounted(&crowded), ["z"]);
}

/// One interrupted backup does not vouch for everything dated while it ran.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn an_interrupted_run_does_not_account_for_several_archives(pool: PgPool) {
    let fx = Fixture::new(pool).await;
    assert_eq!(fx.look_at(&[], ago(days(7))).await, Vec::<String>::new());
    let start = ago(days(1));
    let at = Some(start.checked_add(minutes(30)).unwrap());
    let (planted, real) = (fx.name("planted"), fx.name("real"));
    fx.report(None, start).await;
    let listed = [(planted.as_str(), at), (&real, at)];
    assert_eq!(fx.look(&listed).await, [planted.clone(), real.clone()]);
    look_for_late_reports(&fx.pool).await.unwrap();
    assert_eq!(fx.noted().await, [planted.clone(), real.clone()]);

    // With the one that is not wanted on its way out, the other is the run's.
    db::append_only::queue_deletion(&fx.pool, fx.repo_id, &planted, "admin", false)
        .await
        .unwrap();
    db::append_only::end_deletion_delay(&fx.pool, fx.repo_id, &planted)
        .await
        .unwrap();
    look_for_late_reports(&fx.pool).await.unwrap();
    assert_eq!(fx.noted().await, Vec::<String>::new());
    assert_eq!(fx.look(&listed).await, Vec::<String>::new());
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn only_what_a_prune_would_take_into_account_is_looked_at(pool: PgPool) {
    let fx = Fixture::new(pool).await;
    assert_eq!(fx.look_at(&[], ago(days(7))).await, Vec::<String>::new());
    let at = Some(ago(days(1)));
    let legacy = archive_name("web", None, "2026-11-03T02:00:00");
    let others = [
        ("by-hand", at),
        ("db-s1-2026-11-03T02:00:00", at),
        ("web-s999-2026-11-03T02:00:00", at),
    ];
    assert_eq!(
        fx.look_at(&others, ago(days(7))).await,
        Vec::<String>::new()
    );

    // Names from before schedules had theirs are vouched for by a run of the
    // host, but not by the report a sync makes up for what it finds.
    let started_at = ago(days(1));
    let made_up = InsertReportParams {
        schedule_id: None,
        ..fx.run(Some(&legacy), started_at)
    };
    db::insert_backup_report(&fx.pool, &made_up).await.unwrap();
    assert_eq!(
        fx.look_at(&[(&legacy, at)], ago(days(2))).await,
        slice::from_ref(&legacy)
    );
    let by_agent = InsertReportParams {
        borg_command: Some("borg create".to_owned()),
        ..made_up
    };
    db::insert_backup_report(&fx.pool, &by_agent).await.unwrap();
    assert_eq!(fx.look(&[(&legacy, at)]).await, Vec::<String>::new());
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn starting_over_keeps_what_was_noted(pool: PgPool) {
    let fx = Fixture::new(pool).await;
    assert_eq!(fx.look_at(&[], ago(days(7))).await, Vec::<String>::new());
    let (real, planted) = (fx.name("real"), fx.name("planted"));
    let at = ago(days(1));
    fx.report(Some(&real), at).await;
    let listed = [(real.as_str(), Some(at)), (&planted, Some(at))];
    assert_eq!(fx.look(&listed).await, slice::from_ref(&planted));

    // Importing the repository afresh forgets every report.
    db::delete_all_repo_archive_data(&fx.pool, fx.repo_id)
        .await
        .unwrap();
    assert_eq!(fx.look(&listed).await, slice::from_ref(&planted));
    db::unreported_archives::retain(&fx.pool, fx.repo_id, &[])
        .await
        .unwrap();
    db::delete_all_repo_archive_data(&fx.pool, fx.repo_id)
        .await
        .unwrap();
    assert_eq!(fx.look(&listed).await, Vec::<String>::new());
}

/// What an admin accepts was seen at the last look. Backups made since then
/// were not, and may be older than the decision.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_backup_made_before_an_admin_decides_still_counts(pool: PgPool) {
    let fx = Fixture::new(pool).await;
    let first_look = ago(days(5));
    assert_eq!(fx.look_at(&[], first_look).await, Vec::<String>::new());
    let planted = fx.name("planted");
    let listed = [(planted.as_str(), Some(ago(days(5))))];
    assert_eq!(fx.look_at(&listed, ago(days(4))).await, [planted.as_str()]);

    let (backup, started) = (fx.name("backup"), ago(days(3)));
    fx.report(Some(&backup), started).await;
    db::unreported_archives::accept_noted(&fx.pool, fx.repo_id, slice::from_ref(&planted))
        .await
        .unwrap();
    let accepted_at = db::unreported_archives::accepted_at(&fx.pool, fx.repo_id).await;
    let kept = accepted_at.unwrap().unwrap();
    assert!(kept < ago(days(4)), "the time of a look, not of a decision");

    let listed = [listed[0], (backup.as_str(), Some(started))];
    assert_eq!(fx.look(&listed).await, Vec::<String>::new());
}

struct Admin<'a> {
    host: &'a RealHost,
    user: RequireAdmin,
}

impl<'a> Admin<'a> {
    async fn of(host: &'a RealHost) -> Self {
        Self {
            host,
            user: RequireAdmin(insert_auth_user(&host.state.pool, "admin").await),
        }
    }

    async fn status(&self) -> AppendOnlyStatusResponse {
        let state = State(self.host.state.clone());
        let user = RequireAdmin(self.user.0.clone());
        append_only::get_append_only(state, user, Path(self.host.repo_id))
            .await
            .unwrap()
            .0
    }

    async fn stopped_for(&self) -> Option<Vec<String>> {
        let stopped = self.status().await.maintenance.unwrap().stopped?;
        Some(stopped.unreported_archives)
    }

    async fn maintain(&self) -> (MaintenanceOutcome, Option<String>) {
        maintenance::run(&self.host.state, self.host.repo_id, "admin").await;
        // What it left running reads the repository, and would lock it.
        self.host.settled().await;
        let run = self.status().await.recent_runs.into_iter().next().unwrap();
        (run.outcome, run.detail)
    }
}

/// Keeps the newest archive only, which made-up ones would displace.
async fn keep_one(fx: &Fixture) {
    sqlx::query!(
        "UPDATE schedules SET keep_hourly = 0, keep_daily = 1, keep_weekly = 0, keep_monthly = 0, \
         keep_yearly = 0",
    )
    .execute(&fx.pool)
    .await
    .unwrap();
}

/// What whoever holds the agents' key can do: create archives that have borg
/// prune the real ones.
#[ignore = "requires DATABASE_URL, borg and sshd"]
#[sqlx::test(migrations = "./migrations")]
async fn made_up_archives_do_not_have_real_ones_pruned(pool: PgPool) {
    RealHost::run(pool, "planted-archives", async |host| {
        let admin = Admin::of(host).await;
        let fx = Fixture::on(host.state.pool.clone(), host.repo_id).await;
        keep_one(&fx).await;
        assert_eq!(admin.maintain().await, (MaintenanceOutcome::Ok, None));

        let real = fx.name("real");
        host.backup(&real, "monday").await.unwrap();
        fx.report(Some(&real), Timestamp::now()).await;
        assert_eq!(admin.maintain().await, (MaintenanceOutcome::Ok, None));

        let planted = fx.name("planted");
        let source = host.path("source").to_string_lossy().into_owned();
        host.agent_borg(&[
            "create",
            "--timestamp",
            "2035-01-01T00:00:00",
            &format!("::{planted}"),
            &source,
        ])
        .await
        .unwrap();
        host.sync().await;
        let (outcome, detail) = admin.maintain().await;
        assert_eq!(outcome, MaintenanceOutcome::Stopped);
        assert!(detail.unwrap().contains(&planted));
        assert_eq!(
            host.archives().await.unwrap(),
            [real.clone(), planted.clone()]
        );
        assert_eq!(admin.stopped_for().await, Some(vec![planted.clone()]));
        notices::sweep(&host.state).await;
        assert_eq!(admin.stopped_for().await, Some(vec![planted.clone()]));
        let alerts = host.alerts().await;
        let [(event, message)] = alerts.as_slice() else {
            panic!("one alert: {alerts:?}");
        };
        assert_eq!(event, "archives_vanished");
        assert!(message.contains(&planted), "{message}");

        // It stays in the way until its deletion is due.
        db::append_only::queue_deletion(&fx.pool, fx.repo_id, &planted, "admin", false)
            .await
            .unwrap();
        notices::sweep(&host.state).await;
        assert_eq!(admin.stopped_for().await, Some(vec![planted.clone()]));
        db::append_only::end_deletion_delay(&fx.pool, fx.repo_id, &planted)
            .await
            .unwrap();
        notices::sweep(&host.state).await;
        assert_eq!(admin.stopped_for().await, None);
        assert_eq!(admin.maintain().await, (MaintenanceOutcome::Ok, None));
        assert_eq!(host.archives().await.unwrap(), [real]);
    })
    .await;
}

#[ignore = "requires DATABASE_URL, borg and sshd"]
#[sqlx::test(migrations = "./migrations")]
async fn a_late_report_or_an_admin_lets_maintenance_go_on(pool: PgPool) {
    RealHost::run(pool, "late-report", async |host| {
        let admin = Admin::of(host).await;
        let fx = Fixture::on(host.state.pool.clone(), host.repo_id).await;
        assert_eq!(admin.maintain().await, (MaintenanceOutcome::Ok, None));

        let (late, by_hand) = (fx.name("late"), fx.name("by-hand"));
        host.backup(&late, "monday").await.unwrap();
        assert_eq!(admin.maintain().await.0, MaintenanceOutcome::Stopped);
        fx.report(Some(&late), Timestamp::now()).await;
        notices::sweep(&host.state).await;
        assert_eq!(admin.stopped_for().await, None);

        host.backup(&by_hand, "tuesday").await.unwrap();
        assert_eq!(admin.maintain().await.0, MaintenanceOutcome::Stopped);
        let resumed = append_only::resume_maintenance(
            State(host.state.clone()),
            RequireAdmin(admin.user.0.clone()),
            Path(host.repo_id),
        )
        .await;
        let Json(status) = resumed.unwrap();
        assert!(status.maintenance.unwrap().stopped.is_none());
        assert_eq!(admin.maintain().await, (MaintenanceOutcome::Ok, None));

        // One that is gone again keeps nothing waiting either.
        let gone = fx.name("gone");
        host.backup(&gone, "wednesday").await.unwrap();
        assert_eq!(admin.maintain().await.0, MaintenanceOutcome::Stopped);
        let archive = format!("{}::{gone}", host.path("repo").display());
        host.host_borg(&["delete", &archive]).await;
        host.sync().await;
        assert_eq!(fx.noted().await, Vec::<String>::new());
    })
    .await;
}

/// What a sync finds after an admin put the repository back from a snapshot:
/// `newer` is missing, and `deleted` is there again without its report.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_repository_back_from_a_snapshot_needs_one_decision(pool: PgPool) {
    let fx = Fixture::new(pool).await;
    let (deleted, kept, newer) = (fx.name("deleted"), fx.name("kept"), fx.name("newer"));
    let written = ago(days(3));
    let snapshot = [
        (deleted.as_str(), Some(written)),
        (kept.as_str(), Some(ago(days(2)))),
    ];
    let sync = async |archives: &[(&str, Option<Timestamp>)]| {
        let listed = listing(archives);
        let known = db::list_archive_names_for_repo(&fx.pool, fx.repo_id)
            .await
            .unwrap();
        let gone = maintenance::gone_from(&fx.pool, fx.repo_id, &known, &listed)
            .await
            .unwrap();
        maintenance::reconcile_listing(&fx.pool, fx.repo_id, &listed, &gone)
            .await
            .unwrap();
    };

    // Before the first look every archive is taken as it is.
    fx.report(Some(&newer), ago(days(1))).await;
    sync(&snapshot).await;
    assert_eq!(fx.noted().await, Vec::<String>::new());

    let now = [snapshot[1], (newer.as_str(), Some(ago(days(1))))];
    sync(&now).await;
    assert_eq!(fx.look(&now).await, Vec::<String>::new());

    sync(&snapshot).await;
    let vanished = db::append_only::list_vanished(&fx.pool, fx.repo_id)
        .await
        .unwrap();
    assert_eq!(vanished, slice::from_ref(&newer));
    assert_eq!(fx.noted().await, slice::from_ref(&deleted));

    // What "Accept and resume" does with the two.
    db::delete_archive_records_by_names(&fx.pool, fx.repo_id, &vanished)
        .await
        .unwrap();
    db::append_only::clear_all_vanished(&fx.pool, fx.repo_id)
        .await
        .unwrap();
    db::unreported_archives::accept_noted(&fx.pool, fx.repo_id, &fx.noted().await)
        .await
        .unwrap();
    assert_eq!(
        fx.look(&snapshot).await,
        Vec::<String>::new(),
        "both accepted"
    );
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_database_that_is_away_is_an_error(pool: PgPool) {
    let fx = Fixture::new(pool).await;
    let state = build_test_state(fx.pool.clone(), b"unreported-archives");
    fx.pool.close().await;
    let looked = look(&fx.pool, fx.repo_id, &Listing::default(), Timestamp::now()).await;
    assert!(matches!(looked, Err(ApiError::Database(_))));
    assert!(look_for_late_reports(&fx.pool).await.is_err());
    // The sweep logs it, and tries again the next time.
    notices::sweep(&state).await;
}
