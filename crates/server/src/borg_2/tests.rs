// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use axum::{
    Json,
    extract::{Path, Query, State},
};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use shared::{
    borg::BorgStatus,
    types::{BorgEncryption, ReportStatus, RestoreRunStatus, ScheduleType},
};
use tokio::sync::mpsc;

use super::*;
use crate::{
    api::{
        self,
        auth::{AuthUser, RequireAdmin},
    },
    db::ScheduleRunTarget,
    error::ApiJson,
    restore_tests::tests::Fixture as RestoreTests,
    run_dispatch::{RunOrigin, RunRequest, run_targets_sequential},
    test_support::{
        TEST_CLIENT_IP, build_test_state, insert_agent_schedule, insert_auth_user,
        insert_test_repo, make_admin, make_borg_2,
    },
};

const HOSTNAME: &str = "web";

/// A borg 2 repository and an agent with a schedule there.
struct Fixture {
    state: AppState,
    user: AuthUser,
    repo_id: i64,
    agent_id: i64,
    schedule_id: i64,
}

fn request<T: DeserializeOwned>(value: Value) -> ApiJson<T> {
    ApiJson(serde_json::from_value(value).unwrap())
}

/// That `result` is a refusal for a borg 2 repository.
fn assert_refused<T>(result: Result<T, ApiError>, feature: Borg1Feature) {
    let error = result.err().expect("it is refused");
    let expected = format!("{feature} is not available for borg 2 repositories");
    assert!(
        matches!(&error, ApiError::Conflict(message) if *message == expected),
        "{feature:?}: {error:?}"
    );
}

impl Fixture {
    async fn new(pool: PgPool) -> Self {
        let state = build_test_state(pool, b"borg-2-test-key");
        let user = insert_auth_user(&state.pool, "admin").await;
        make_admin(&state.pool, user.user_id).await;
        let repo_id = insert_test_repo(&state, "two").await;
        make_borg_2(&state.pool, repo_id).await;
        db::update_repo_ssh_host_key(&state.pool, repo_id, "ssh-ed25519 AAAATEST")
            .await
            .unwrap();
        let agent = db::insert_agent(&state.pool, HOSTNAME, None, "hash", None, None)
            .await
            .unwrap();
        let schedule_id = insert_agent_schedule(&state.pool, repo_id, agent.id, "daily").await;
        Self {
            state,
            user,
            repo_id,
            agent_id: agent.id,
            schedule_id,
        }
    }

    fn state(&self) -> State<AppState> {
        State(self.state.clone())
    }

    fn admin(&self) -> RequireAdmin {
        RequireAdmin(self.user.clone())
    }

    fn repo(&self) -> Path<i64> {
        Path(self.repo_id)
    }

    /// Connects the agent, whose host has the borg 2 `status` tells of.
    async fn connect(&self, status: Option<BorgStatus>) -> mpsc::Receiver<ServerToAgent> {
        let (tx, rx) = mpsc::channel(8);
        self.state
            .registry
            .register(self.agent_id, tx, false, None, None)
            .await;
        if let Some(status) = status {
            self.state.registry.set_borg_2(self.agent_id, status).await;
        }
        rx
    }

    async fn config(&self) -> ServerToAgent {
        let key = &self.state.encryption_key;
        config_message(&self.state.pool, &self.state.registry, key, self.agent_id)
            .await
            .unwrap()
    }

    /// Runs the schedule now as run `run_id`, and returns how its report ends.
    async fn run_now(&self, run_id: &str, origin: RunOrigin) -> (ReportStatus, Option<String>) {
        let now = shared::time::Timestamp::now();
        let (pool, repo_id) = (&self.state.pool, self.repo_id);
        let schedule = Some(self.schedule_id);
        db::insert_backup_pending(pool, self.agent_id, repo_id, schedule, run_id, now)
            .await
            .unwrap();
        let target = ScheduleRunTarget {
            agent_id: self.agent_id,
            hostname: HOSTNAME.to_owned(),
        };
        let request = RunRequest {
            repo_ids: vec![shared::types::RepoId(repo_id)],
            schedule_type: ScheduleType::Backup,
            schedule_id: self.schedule_id,
            cron_expression: "0 2 * * *".to_owned(),
            now,
            run_id: run_id.to_owned(),
            origin,
        };
        run_targets_sequential(self.state.clone(), vec![target], request).await;
        let report = sqlx::query!(
            "SELECT status AS \"status: ReportStatus\", error_message FROM backup_reports WHERE \
             run_id = $1",
            run_id,
        )
        .fetch_one(pool)
        .await
        .unwrap();
        (report.status, report.error_message)
    }
}

fn found() -> BorgStatus {
    BorgStatus::available("2.0.0b25".to_owned())
}

fn missing() -> BorgStatus {
    BorgStatus::Missing {
        binary: "borg2".to_owned(),
    }
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn what_borg_2_repositories_lack_is_refused_by_name(pool: PgPool) {
    let fx = Fixture::new(pool).await;
    let one = insert_test_repo(&fx.state, "one").await;
    let archive = || Path((fx.repo_id, "nightly".to_owned()));

    let console = request(json!({ "args": ["list"] }));
    let ran = api::repos::exec_borg(fx.state(), fx.admin(), TEST_CLIENT_IP, fx.repo(), console);
    assert_refused(ran.await, Borg1Feature::Console);

    let mode = request(json!({ "target_encryption": "chacha20-poly1305" }));
    let (state, admin) = (fx.state(), fx.admin());
    let changed = api::repos::migrate_encryption(state, admin, TEST_CLIENT_IP, fx.repo(), mode);
    assert_refused(changed.await, Borg1Feature::ChangeEncryption);
    let mode = request(json!({ "target_encryption": "aes256-ocb" }));
    let (state, admin) = (fx.state(), fx.admin());
    let changed = api::repos::migrate_encryption(state, admin, TEST_CLIENT_IP, Path(one), mode);
    assert_refused(changed.await, Borg1Feature::ChangeEncryption);

    for (source, target) in [(fx.repo_id, one), (one, fx.repo_id)] {
        let copy = request(json!({
            "target_repo_id": target,
            "enabled": true,
            "after_backup": false,
            "cron_expression": "0 4 * * *",
        }));
        let saved = api::repo_copies::update_repo_copy(fx.state(), fx.admin(), Path(source), copy);
        assert_refused(saved.await, Borg1Feature::Copy);
    }

    let offsite = request(json!({
        "enabled": true,
        "endpoint": "https://s3.example.com",
        "region": "eu",
        "bucket": "b",
        "prefix": "p",
        "access_key_id": "id",
        "cron_expression": "0 4 * * *",
        "after_maintenance": false,
    }));
    let saved = api::offsite::update_offsite_copy(fx.state(), fx.admin(), fx.repo(), offsite);
    assert_refused(saved.await, Borg1Feature::OffsiteCopy);

    let quota = request(json!({ "warn_bytes": 1, "enabled": true }));
    let (state, admin) = (fx.state(), fx.admin());
    let saved = api::quota::upsert_quota(state, admin, TEST_CLIENT_IP, fx.repo(), quota);
    assert_refused(saved.await, Borg1Feature::Quota);

    let mount = request(json!({ "agent_id": fx.agent_id, "archive_name": "nightly" }));
    let (state, user) = (fx.state(), fx.user.clone());
    let mounted = api::mounts::mount_archive(state, user, TEST_CLIENT_IP, fx.repo(), mount);
    assert_refused(mounted.await, Borg1Feature::Mount);

    let ApiJson(restore) = request(json!({
        "archive_path": "dump",
        "target": { "mode": "original" },
        "hostname": HOSTNAME,
    }));
    let (state, admin) = (fx.state(), fx.admin());
    let restored = api::archive_databases::restore_database(
        state,
        admin,
        TEST_CLIENT_IP,
        archive(),
        Json(restore),
    );
    assert_refused(restored.await, Borg1Feature::DatabaseRestore);

    let on = request(json!({ "enabled": true }));
    let turned_on = api::append_only::set_append_only(fx.state(), fx.admin(), fx.repo(), on);
    assert_refused(turned_on.await, Borg1Feature::AppendOnly);

    let planned = api::append_only::undo::plan_undo_deletes(fx.state(), fx.admin(), fx.repo());
    assert_refused(planned.await, Borg1Feature::UndoDelete);

    let force = Query(serde_json::from_value(json!({ "force": true })).unwrap());
    let (state, user) = (fx.state(), fx.user.clone());
    let deleted = api::archives::delete_archive(state, user, TEST_CLIENT_IP, archive(), force);
    assert_refused(deleted.await, Borg1Feature::ForcedDeletion);

    for growth in [
        crate::archive_growth::ensure(&fx.state, fx.repo_id, "nightly").await,
        crate::archive_growth::recompute(&fx.state, fx.repo_id, "nightly").await,
    ] {
        assert_refused(growth, Borg1Feature::ArchiveGrowth);
    }
    // Queued after each backup, which is no failure to report.
    crate::archive_growth::queue(&fx.state, fx.repo_id, "nightly").await;
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_schedule_for_a_borg_2_repository_has_no_bandwidth_limit(pool: PgPool) {
    let fx = Fixture::new(pool).await;
    let settings = |limit: Option<u32>| {
        json!({
            "name": "limited",
            "repo_id": fx.repo_id,
            "agent_ids": [fx.agent_id],
            "cron_expression": "0 2 * * *",
            "rate_limit_kbps": limit,
            "enabled": false,
            "backup_sources": ["/etc"],
        })
    };
    let create = |limit| {
        let settings = request(settings(limit));
        api::schedules::create_schedule(fx.state(), fx.user.clone(), settings)
    };
    let update = |limit| {
        let settings = request(settings(limit));
        let id = Path(fx.schedule_id);
        api::schedules::update_schedule(fx.state(), fx.user.clone(), id, settings)
    };
    assert_refused(create(Some(500)).await, Borg1Feature::BandwidthLimit);
    assert_refused(update(Some(500)).await, Borg1Feature::BandwidthLimit);
    // The schedule form sends 0 for no limit.
    for none in [None, Some(0)] {
        assert!(create(none).await.is_ok(), "{none:?}");
        assert!(update(none).await.is_ok(), "{none:?}");
    }

    // A borg 1.x repository can have one.
    let repo_id = insert_test_repo(&fx.state, "one").await;
    let mut limited = settings(Some(500));
    *limited.get_mut("repo_id").unwrap() = json!(repo_id);
    let created =
        api::schedules::create_schedule(fx.state(), fx.user.clone(), request(limited)).await;
    assert!(created.is_ok());
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn an_agent_is_only_told_of_borg_2_repositories_it_can_open(pool: PgPool) {
    let fx = Fixture::new(pool).await;
    let one = insert_test_repo(&fx.state, "one").await;
    db::update_repo_ssh_host_key(&fx.state.pool, one, "ssh-ed25519 AAAATEST")
        .await
        .unwrap();
    insert_agent_schedule(&fx.state.pool, one, fx.agent_id, "one").await;

    for (status, told) in [
        (None, vec![one]),
        (Some(missing()), vec![one]),
        (Some(found()), vec![fx.repo_id, one]),
    ] {
        let _rx = fx.connect(status.clone()).await;
        let ServerToAgent::ConfigUpdate(update) = fx.config().await else {
            panic!("not a config");
        };
        let mut repos: Vec<i64> = update
            .config
            .repos
            .iter()
            .map(|repo| repo.repo_id.0)
            .collect();
        repos.sort_unstable();
        assert_eq!(repos, told, "{status:?}");
    }
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn an_edit_keeps_to_the_modes_of_the_repositorys_version(pool: PgPool) {
    let fx = Fixture::new(pool).await;
    let edit = |mode: Option<&str>| {
        let body = request(json!({
            "repo_path": "/backups/two",
            "ssh_user": "backup",
            "ssh_host": "storage.local",
            "encryption": mode,
        }));
        api::repos::update_repo(fx.state(), fx.admin(), TEST_CLIENT_IP, fx.repo(), body)
    };
    let Json(kept) = edit(None).await.unwrap();
    assert_eq!(kept.encryption, BorgEncryption::Aes256Ocb);
    assert_eq!(kept.borg_version, CommandLine::V2);
    let error = edit(Some("repokey-blake2")).await.unwrap_err();
    assert_eq!(
        error.to_string(),
        "conflict: this is a borg 2 repository, which cannot have the encryption mode \
         'repokey-blake2'"
    );
}

/// An agent that is too old says nothing of borg 2, and gets a moment to do so
/// after it connected.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_backup_is_refused_when_the_agent_has_no_borg_2(pool: PgPool) {
    let fx = Fixture::new(pool).await;
    for (run_id, status, origin) in [
        ("old", None, RunOrigin::Manual),
        ("missing", Some(missing()), RunOrigin::CatchUp),
    ] {
        let mut sent = fx.connect(status).await;
        let (status, error) = fx.run_now(run_id, origin).await;
        assert_eq!(status, ReportStatus::Failed, "{run_id}");
        let error = error.unwrap();
        assert!(
            error.starts_with("not run: agent 'web' cannot use the repository")
                && error.contains("needs borg 2"),
            "{error}"
        );
        assert!(sent.try_recv().is_err(), "{run_id}");
    }
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn an_agent_that_says_so_in_time_gets_the_job(pool: PgPool) {
    let fx = Fixture::new(pool).await;
    let _rx = fx.connect(None).await;
    let registry = &fx.state.registry;
    let (open, ()) = tokio::join!(
        agent_can_open(registry, fx.agent_id, HOSTNAME, CommandLine::V2),
        async {
            tokio::time::sleep(REPORT_POLL).await;
            registry.set_borg_2(fx.agent_id, found()).await;
        }
    );
    assert_eq!(open, Ok(()));
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn other_jobs_are_refused_when_the_agent_has_no_borg_2(pool: PgPool) {
    let fx = Fixture::new(pool).await;
    let _rx = fx.connect(Some(missing())).await;
    let pool = &fx.state.pool;

    let dry_run = request(json!({ "schedule_id": fx.schedule_id }));
    let user = fx.user.clone();
    let error = api::dryrun::dry_run(fx.state(), user, fx.repo(), dry_run)
        .await
        .unwrap_err();
    assert!(
        matches!(&error, ApiError::Conflict(m) if m.contains("needs borg 2")),
        "{error:?}"
    );

    let id = db::restore_runs::insert_restore_run(
        pool,
        &db::restore_runs::NewRestoreRun {
            agent_id: fx.agent_id,
            repo_id: fx.repo_id,
            archive_name: "nightly",
            paths: &["etc/hosts".to_owned()],
            target_path: "/restore",
            requested_by: "admin",
        },
    )
    .await
    .unwrap();
    crate::restore_runs::dispatch(&fx.state, id, fx.agent_id)
        .await
        .unwrap();
    let run = db::restore_runs::get_restore_run(pool, id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(run.status, RestoreRunStatus::Failed);
    assert!(run.error_message.unwrap().contains("needs borg 2"));
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_host_that_cannot_keep_borg_2_repositories_is_refused(pool: PgPool) {
    let fx = Fixture::new(pool).await;
    let _gate = crate::borg::acquire_test_binary_gate().await;
    let check =
        |version, host, provider| check_host(&fx.state.pool, version, host, "backup", provider);
    let (one, two) = (CommandLine::V1, CommandLine::V2);
    check(one, "new.example", HostProvider::Hetzner)
        .await
        .unwrap();

    let dir = tempfile::tempdir().unwrap();
    crate::borg::use_borg_2_for_tests(dir.path().join("borg2")).await;
    let error = check(two, "new.example", HostProvider::Generic)
        .await
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("on the server: this repository needs borg 2"),
        "{error}"
    );

    // Installed since, which the server notices by itself.
    let borg_2 = dir.path().join("borg2");
    crate::test_support::write_script(&borg_2, "#!/bin/sh\necho 'borg 2.0.0b25'\n").await;
    check(two, "new.example", HostProvider::Generic)
        .await
        .unwrap();
    let error = check(two, "new.example", HostProvider::Hetzner)
        .await
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("cannot keep borg 2 repositories"),
        "{error}"
    );

    let repo = db::get_repo_by_id(&fx.state.pool, fx.repo_id)
        .await
        .unwrap();
    db::append_only::record_login(&fx.state.pool, repo.repo_host_id, "backup", &[], None)
        .await
        .unwrap();
    assert_refused(
        check(two, "storage.local", HostProvider::Generic).await,
        Borg1Feature::AppendOnly,
    );
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn an_agent_without_borg_2_deletes_and_tests_no_archives(pool: PgPool) {
    let fx = RestoreTests::indexed(pool).await;
    make_borg_2(&fx.state.pool, fx.repo_id).await;
    fx.state.registry.set_borg_2(fx.agent_id, missing()).await;
    let failure = fx.failure_of_a_test().await;
    assert!(failure.contains("needs borg 2"), "{failure}");

    let user = insert_auth_user(&fx.state.pool, "admin").await;
    let domain = || Query(serde_json::from_value(json!({})).unwrap());
    let Json(removal) = api::agents::delete_agent_archives(
        State(fx.state.clone()),
        RequireAdmin(user.clone()),
        TEST_CLIENT_IP,
        Path("web-01".to_owned()),
        domain(),
    )
    .await
    .unwrap();
    let [error] = removal.errors.as_slice() else {
        panic!("{:?}", removal.errors);
    };
    assert!(
        error.contains("needs borg 2") && error.ends_with("-- skipped 1 archives"),
        "{error}"
    );

    make_admin(&fx.state.pool, user.user_id).await;
    let name = Path("web-01".to_owned());
    let agent = api::agents::get_agent(State(fx.state.clone()), user, name, domain()).await;
    assert_eq!(agent.unwrap().0.borg_2, Some(missing()));
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_configuration_import_gives_a_borg_2_repository_no_quota(pool: PgPool) {
    let fx = Fixture::new(pool).await;
    let _gate = crate::borg::acquire_test_binary_gate().await;
    let dir = tempfile::tempdir().unwrap();
    let borg_2 = dir.path().join("borg2");
    crate::test_support::write_script(&borg_2, "#!/bin/sh\necho 'borg 2.0.0b25'\n").await;
    crate::borg::use_borg_2_for_tests(borg_2).await;

    let import = |quota: Option<i64>| {
        let config = request(json!({
            "version": 1,
            "exported_at": "2026-01-01T00:00:00Z",
            "hosts": [],
            "schedules": [],
            "repos": [{
                "name": "two",
                "repo_path": "/backups/test",
                "ssh_user": "backup",
                "ssh_host": "storage.local",
                "ssh_port": 22,
                "compression": "lz4",
                "encryption": "aes256-ocb",
                "enabled": true,
                "sync_schedule": null,
                "ssh_host_key": null,
                "quota_warn_bytes": quota,
                "quota_critical_bytes": quota,
                "quota_enabled": quota.is_some(),
            }],
        }));
        api::config_io::import_config(fx.state(), fx.admin(), TEST_CLIENT_IP, config)
    };
    let error = import(Some(1000)).await.unwrap_err().to_string();
    assert!(
        error.contains("A storage quota is not available for borg 2 repositories"),
        "{error}"
    );
    assert!(import(None).await.is_ok());
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_configuration_import_gives_a_borg_2_schedule_no_bandwidth_limit(pool: PgPool) {
    let fx = Fixture::new(pool).await;
    insert_test_repo(&fx.state, "one").await;

    let import = |limit: Option<i32>, repo_targets: Value| {
        let config = request(json!({
            "version": 1,
            "exported_at": "2026-01-01T00:00:00Z",
            "hosts": [],
            "schedules": [{
                "name": "nightly",
                "schedule_type": "backup",
                "cron_expression": "0 2 * * *",
                "enabled": false,
                "canary_enabled": false,
                "execution_mode": "sequential",
                "on_failure": "continue",
                "exclude_patterns_raw": "",
                "ignore_global_excludes": false,
                "keep_hourly": 0,
                "keep_daily": 7,
                "keep_weekly": 4,
                "keep_monthly": 6,
                "keep_yearly": 0,
                "compact_enabled": true,
                "rate_limit_kbps": limit,
                "pre_backup_commands": [],
                "post_backup_commands": [],
                "backup_sources": [],
                "targets": [{
                    "hostname": "web",
                    "domain": null,
                    "execution_order": 0,
                    "backup_sources": [],
                    "exclude_patterns": "",
                    "include_patterns": "",
                    "file_change_patterns": "",
                }],
                "repo_name": "one",
                "repo_targets": repo_targets,
            }],
        }));
        api::config_io::import_config(fx.state(), fx.admin(), TEST_CLIENT_IP, config)
    };
    let to_both = json!([
        { "repo_name": "one", "required": true },
        { "repo_name": "two", "required": false },
    ]);
    assert_refused(
        import(Some(500), to_both.clone()).await,
        Borg1Feature::BandwidthLimit,
    );
    assert_eq!(
        db::list_schedules(&fx.state.pool).await.unwrap().len(),
        1,
        "a refused import must leave no schedule behind"
    );
    for (limit, repo_targets) in [
        (Some(0), to_both.clone()),
        (None, to_both),
        (Some(500), json!([])),
    ] {
        let imported = import(limit, repo_targets).await.unwrap();
        assert_eq!(imported.schedules_created, 1);
    }
}
