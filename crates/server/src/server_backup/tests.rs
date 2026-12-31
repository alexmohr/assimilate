// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use std::{collections::HashSet, time::Duration};

use shared::{
    server_backup::ServerBackupHealth,
    types::{DeploymentMode, FindingKind},
};
use sqlx::PgPool;
use tempfile::TempDir;

use super::*;
use crate::{
    borg::{TestBinaryOverrideGuard, acquire_test_binary_gate},
    db::server_backup::{RunRow, SettingsUpdate},
    server_backup::pg::TEST_PROGRAM_DIR,
    ssh::TEST_KEY_DIR,
    test_support::{build_test_state, insert_test_repo, install_fake_borg, write_script},
};

mod quota;

/// Notes its arguments, checks that the staged files are where it runs, and
/// answers like borg. `FAIL` and `HANG` stand for a command.
const BORG: &str = r#"#!/bin/sh
here=$(dirname "$0")
echo "$*" >> "$here/calls"
case "$1" in
FAIL) echo "no space left" >&2; exit 2 ;;
HANG) pwd > "$here/staging"; exec sleep 60 ;;
create) ls >> "$here/files"; echo '{"archive":{"stats":{"original_size":2048}}}' ;;
esac
"#;

/// A server with its keys and programs, and borg replaced by a script.
struct Fixture {
    state: AppState,
    keys: TempDir,
    programs: TempDir,
    borg: TempDir,
    _override: TestBinaryOverrideGuard,
}

impl Fixture {
    async fn new(pool: PgPool, borg: &str) -> Self {
        let keys = tempfile::tempdir().unwrap();
        tokio::fs::write(keys.path().join("id_ed25519"), "private key")
            .await
            .unwrap();
        let programs = tempfile::tempdir().unwrap();
        write_script(&programs.path().join("pg_dump"), "#!/bin/sh\nprintf dump\n").await;
        let (borg, borg_override) = install_fake_borg(borg).await;
        Self {
            state: build_test_state(pool, b"server-backup-tests"),
            keys,
            programs,
            borg,
            _override: borg_override,
        }
    }

    /// Chooses new repositories called `names` for a schedule that is on.
    async fn choose(&self, names: &[&str]) -> Vec<i64> {
        let mut repo_ids = Vec::new();
        for name in names {
            repo_ids.push(insert_test_repo(&self.state, name).await);
        }
        let update = SettingsUpdate {
            enabled: true,
            cron_expression: "0 3 * * *",
            keep_daily: 7,
            keep_weekly: 4,
            keep_monthly: 0,
            next_run_at: Some("2026-01-01T03:00:00Z".parse().unwrap()),
            repo_ids: &repo_ids,
        };
        db::server_backup::update_settings(&self.state.pool, update)
            .await
            .unwrap();
        repo_ids
    }

    async fn scoped<F: Future>(&self, work: F) -> F::Output {
        let programs = self.programs.path().to_path_buf();
        TEST_KEY_DIR
            .scope(
                self.keys.path().to_path_buf(),
                TEST_PROGRAM_DIR.scope(programs, work),
            )
            .await
    }

    async fn run(&self) -> Vec<RunRow> {
        let handle = self
            .state
            .server_backup
            .try_start(&self.state.shutdown_token)
            .unwrap();
        self.scoped(run(&self.state, "alice", &handle)).await;
        self.runs().await
    }

    async fn runs(&self) -> Vec<RunRow> {
        db::server_backup::list_runs(&self.state.pool, 20)
            .await
            .unwrap()
    }

    /// What borg's stand-in wrote into `file`.
    async fn noted(&self, file: &str) -> String {
        tokio::fs::read_to_string(self.borg.path().join(file))
            .await
            .unwrap_or_default()
    }

    async fn findings(&self, dismissed: &HashSet<String>) -> Vec<(String, FindingKind)> {
        status::findings(&self.state, dismissed)
            .await
            .unwrap()
            .into_iter()
            .map(|finding| (finding.id, finding.kind))
            .collect()
    }
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_backup_writes_every_chosen_repository_and_prunes_only_its_own_archives(pool: PgPool) {
    let _gate = acquire_test_binary_gate().await;
    let server = Fixture::new(pool, BORG).await;
    server.choose(&["one", "two"]).await;

    let runs = server.run().await;

    assert_eq!(runs.len(), 2);
    for run in &runs {
        assert_eq!(run.outcome, Some(ServerBackupOutcome::Ok), "{run:?}");
        assert_eq!(run.size_bytes, Some(2048));
        assert!(
            run.archive_name
                .as_ref()
                .unwrap()
                .starts_with(ARCHIVE_PREFIX)
        );
    }
    let calls = server.noted("calls").await;
    let prune: Vec<&str> = calls
        .lines()
        .filter(|call| call.starts_with("prune"))
        .collect();
    assert_eq!(prune.len(), 2, "{calls}");
    for call in prune {
        assert!(call.contains("assimilate-server:*"), "{call}");
        assert!(call.contains("--keep-daily"), "{call}");
    }
    assert_eq!(
        calls
            .lines()
            .filter(|call| call.starts_with("compact"))
            .count(),
        2
    );
    let files = server.noted("files").await;
    for file in bundle::FILES {
        assert!(files.contains(file), "{files}");
    }
    assert!(!server.state.server_backup.is_running());
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn nothing_is_pruned_without_a_retention_or_where_it_cannot_be(pool: PgPool) {
    let _gate = acquire_test_binary_gate().await;
    let server = Fixture::new(pool, BORG).await;
    let repo_ids = server.choose(&["vault"]).await;
    sqlx::query!("UPDATE server_backup_settings SET keep_daily = 0, keep_weekly = 0")
        .execute(&server.state.pool)
        .await
        .unwrap();
    server.run().await;
    sqlx::query!("UPDATE server_backup_settings SET keep_daily = 7")
        .execute(&server.state.pool)
        .await
        .unwrap();
    sqlx::query!(
        "INSERT INTO append_only_logins (repo_host_id, ssh_user) SELECT repo_host_id, ssh_user \
         FROM repos WHERE id = $1",
        *repo_ids.first().unwrap()
    )
    .execute(&server.state.pool)
    .await
    .unwrap();

    let runs = server.run().await;

    assert!(
        runs.iter()
            .all(|run| run.outcome == Some(ServerBackupOutcome::Ok)),
        "{runs:?}"
    );
    let calls = server.noted("calls").await;
    assert_eq!(calls.lines().count(), 2, "{calls}");
    assert!(
        calls.lines().all(|call| call.starts_with("create")),
        "{calls}"
    );
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_backup_that_cannot_be_pruned_still_counts(pool: PgPool) {
    let _gate = acquire_test_binary_gate().await;
    let server = Fixture::new(pool, &BORG.replace("FAIL", "prune")).await;
    server.choose(&["one"]).await;

    let runs = server.run().await;

    assert_eq!(
        runs.first().unwrap().outcome,
        Some(ServerBackupOutcome::Warning)
    );
    assert!(runs.first().unwrap().archive_name.is_some());
    assert!(
        runs.first()
            .unwrap()
            .error
            .as_ref()
            .unwrap()
            .contains("no space left"),
        "{runs:?}"
    );
    let repos = db::server_backup::list_destinations(&server.state.pool)
        .await
        .unwrap();
    assert!(repos.first().unwrap().last_success_at.is_some());
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_failed_backup_says_why_and_leaves_the_other_repository_alone(pool: PgPool) {
    let _gate = acquire_test_binary_gate().await;
    let script = BORG.replace(
        "case \"$1\" in",
        "case \"$*\" in *backups/broken*) echo 'no space left' >&2; exit 2 ;; esac\ncase \"$1\" in",
    );
    let server = Fixture::new(pool, &script).await;
    server.choose(&["broken", "good"]).await;

    let runs = server.run().await;

    let outcome = |name: &str| {
        let run = runs.iter().find(|run| run.repo_name == name).unwrap();
        (run.outcome, run.error.clone().unwrap_or_default())
    };
    assert_eq!(outcome("good").0, Some(ServerBackupOutcome::Ok));
    let (broken, error) = outcome("broken");
    assert_eq!(broken, Some(ServerBackupOutcome::Failed));
    assert!(error.contains("no space left"), "{error}");
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_repository_that_lost_its_encryption_gets_nothing(pool: PgPool) {
    let _gate = acquire_test_binary_gate().await;
    let server = Fixture::new(pool, BORG).await;
    server.choose(&["one"]).await;
    sqlx::query!("UPDATE repos SET encryption = 'none'")
        .execute(&server.state.pool)
        .await
        .unwrap();

    let runs = server.run().await;

    assert_eq!(
        runs.first().unwrap().outcome,
        Some(ServerBackupOutcome::Failed)
    );
    assert_eq!(
        runs.first().unwrap().error.as_deref(),
        Some(ServerBackupRefusal::NotEncrypted.to_string().as_str())
    );
    assert_eq!(server.noted("calls").await, "");
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn without_a_dump_every_repository_fails(pool: PgPool) {
    let _gate = acquire_test_binary_gate().await;
    let server = Fixture::new(pool, BORG).await;
    server.choose(&["one", "two"]).await;
    write_script(
        &server.programs.path().join("pg_dump"),
        "#!/bin/sh\necho 'server version mismatch' >&2\nexit 1\n",
    )
    .await;

    let runs = server.run().await;

    assert_eq!(runs.len(), 2);
    for run in runs {
        assert_eq!(run.outcome, Some(ServerBackupOutcome::Failed));
        assert!(run.error.unwrap().contains("server version mismatch"));
    }
    assert_eq!(server.noted("calls").await, "");
}

/// Cancels the run once `ready` holds, and returns how it ended.
async fn cancel_when(server: &Fixture, ready: impl AsyncFn() -> bool) -> Vec<RunRow> {
    let handle = server
        .state
        .server_backup
        .try_start(&server.state.shutdown_token)
        .unwrap();
    let cancel = async {
        while !ready().await {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(server.state.server_backup.cancel());
    };
    let work = server.scoped(run(&server.state, "alice", &handle));
    tokio::time::timeout(Duration::from_secs(50), async {
        tokio::join!(work, cancel)
    })
    .await
    .unwrap();
    server.runs().await
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_stopped_backup_leaves_no_files_and_no_borg_behind(pool: PgPool) {
    let _gate = acquire_test_binary_gate().await;
    let server = Fixture::new(pool, &BORG.replace("HANG", "create")).await;
    let repo_ids = server.choose(&["one", "two"]).await;

    let runs = cancel_when(&server, async || !server.noted("staging").await.is_empty()).await;

    assert_eq!(runs.len(), 2);
    assert!(
        runs.iter()
            .all(|run| run.outcome == Some(ServerBackupOutcome::Cancelled)),
        "{runs:?}"
    );
    let staging = server.noted("staging").await;
    assert!(staging.contains("assimilate-server-backup-"), "{staging}");
    assert!(!tokio::fs::try_exists(staging.trim()).await.unwrap());
    // The second repository was never touched, and the first is free again.
    assert_eq!(server.noted("calls").await.lines().count(), 1);
    drop(
        server
            .state
            .repo_lock
            .acquire(*repo_ids.first().unwrap())
            .await,
    );
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_backup_can_be_stopped_while_it_waits_or_dumps(pool: PgPool) {
    let _gate = acquire_test_binary_gate().await;
    let server = Fixture::new(pool, BORG).await;
    let repo_ids = server.choose(&["one"]).await;

    let busy = server
        .state
        .repo_lock
        .acquire(*repo_ids.first().unwrap())
        .await;
    let queued = async || {
        server
            .state
            .repo_op_tracker
            .get(*repo_ids.first().unwrap())
            .await
            .is_some()
    };
    let runs = cancel_when(&server, queued).await;
    assert_eq!(
        runs.first().unwrap().outcome,
        Some(ServerBackupOutcome::Cancelled)
    );
    drop(busy);

    write_script(
        &server.programs.path().join("pg_dump"),
        "#!/bin/sh\nexec sleep 60\n",
    )
    .await;
    let runs = cancel_when(&server, async || !server.runs().await.is_empty()).await;
    assert_eq!(
        runs.first().unwrap().outcome,
        Some(ServerBackupOutcome::Cancelled)
    );
    assert_eq!(server.noted("calls").await, "");
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_due_backup_starts_once_and_not_beside_another(pool: PgPool) {
    let _gate = acquire_test_binary_gate().await;
    let server = Fixture::new(pool, BORG).await;
    let state = &server.state;
    run_due(state).await;
    assert!(server.runs().await.is_empty(), "off by default");

    server.choose(&["one"]).await;
    let busy = state
        .server_backup
        .try_start(&state.shutdown_token)
        .unwrap();
    run_due(state).await;
    drop(busy);
    let settings = db::server_backup::get_settings(&state.pool).await.unwrap();
    let next = settings.next_run_at.unwrap();
    assert!(
        next > Timestamp::now(),
        "the skipped run is not made up for"
    );
    assert!(server.runs().await.is_empty());

    // The spawned run finds no keys, which is beside the point here.
    try_run_due(state, next).await.unwrap();
    tokio::time::timeout(Duration::from_secs(30), async {
        while server.runs().await.iter().all(|run| run.outcome.is_none()) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(server.runs().await.len(), 1);
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_restart_ends_the_runs_it_cut_short(pool: PgPool) {
    let _gate = acquire_test_binary_gate().await;
    let server = Fixture::new(pool, BORG).await;
    let repo_ids = server.choose(&["one"]).await;
    db::server_backup::start_run(&server.state.pool, *repo_ids.first().unwrap())
        .await
        .unwrap();

    recover_interrupted(&server.state).await;
    recover_interrupted(&server.state).await;

    let runs = server.runs().await;
    assert_eq!(
        runs.first().unwrap().outcome,
        Some(ServerBackupOutcome::Cancelled)
    );
    assert!(runs.first().unwrap().finished_at.is_some());
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_lost_database_stops_nothing_but_the_backup(pool: PgPool) {
    let _gate = acquire_test_binary_gate().await;
    let server = Fixture::new(pool, BORG).await;
    server.choose(&["one"]).await;
    let destinations = db::server_backup::list_destinations(&server.state.pool)
        .await
        .unwrap();
    server.state.pool.close().await;

    let handle = server
        .state
        .server_backup
        .try_start(&server.state.shutdown_token)
        .unwrap();
    server.scoped(run(&server.state, "alice", &handle)).await;
    run_due(&server.state).await;
    recover_interrupted(&server.state).await;
    let run = Run {
        id: None,
        destination: destinations.into_iter().next().unwrap(),
    };
    finish(&server.state, &run, &failed("gone"), "alice").await;

    assert_eq!(server.noted("calls").await, "");
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn the_dashboard_asks_for_a_backup_and_then_for_a_kit(pool: PgPool) {
    let _gate = acquire_test_binary_gate().await;
    let server = Fixture::new(pool, BORG).await;
    let nothing = HashSet::new();
    let ids = async |dismissed: &HashSet<String>| server.findings(dismissed).await;

    let never = (
        "server-backup:never".to_owned(),
        FindingKind::ServerBackupMissing,
    );
    assert_eq!(ids(&nothing).await, std::slice::from_ref(&never));
    assert_eq!(ids(&HashSet::from([never.0])).await, []);

    let repo_ids = server.choose(&["one"]).await;
    server.run().await;
    let missing = (
        "server-backup:kit-missing".to_owned(),
        FindingKind::RecoveryKitMissing,
    );
    assert_eq!(ids(&nothing).await, [missing]);

    let state = &server.state;
    let contents = kit::contents(
        &state.pool,
        &state.encryption_key,
        &state.secret_key,
        &repo_ids,
    )
    .await
    .unwrap();
    let exported = kit::fingerprint(&contents, &state.encryption_key);
    db::server_backup::record_kit_export(&state.pool, &exported)
        .await
        .unwrap();
    assert_eq!(ids(&nothing).await, []);

    sqlx::query!("UPDATE repos SET repo_path = '/elsewhere'")
        .execute(&state.pool)
        .await
        .unwrap();
    sqlx::query!("UPDATE server_backup_runs SET finished_at = NOW() - INTERVAL '3 days'")
        .execute(&state.pool)
        .await
        .unwrap();
    let kinds: Vec<FindingKind> = ids(&nothing)
        .await
        .into_iter()
        .map(|(_, kind)| kind)
        .collect();
    assert_eq!(
        kinds,
        [
            FindingKind::ServerBackupMissing,
            FindingKind::RecoveryKitMissing
        ]
    );

    let mut desktop = state.clone();
    desktop.deployment_mode = DeploymentMode::Desktop;
    assert!(
        status::findings(&desktop, &nothing)
            .await
            .unwrap()
            .is_empty()
    );
}

/// Asks for the status all the while runs end, as a page or a script does.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_status_read_while_a_backup_ends_does_not_contradict_itself(pool: PgPool) {
    let _gate = acquire_test_binary_gate().await;
    let server = Fixture::new(pool, BORG).await;
    server.choose(&["one"]).await;
    let state = &server.state;
    let result = RunResult {
        outcome: ServerBackupOutcome::Ok,
        archive_name: None,
        size_bytes: None,
        error: None,
    };

    // Each round ends the run at another point of the reading.
    for pause in (0..4000).step_by(200).cycle().take(60) {
        sqlx::query!("DELETE FROM server_backup_runs")
            .execute(&state.pool)
            .await
            .unwrap();
        let handle = state.server_backup.try_start(&state.shutdown_token);
        let repos = db::server_backup::list_destinations(&state.pool)
            .await
            .unwrap();
        let id = db::server_backup::start_run(&state.pool, repos.first().unwrap().repo_id)
            .await
            .unwrap();
        let ends = async {
            tokio::time::sleep(Duration::from_micros(pause)).await;
            db::server_backup::finish_run(&state.pool, id, &result)
                .await
                .unwrap();
            drop(handle);
        };
        let asks = async {
            loop {
                let status = status::response(state).await.unwrap();
                let recorded = status.runs.first().unwrap().outcome.is_some();
                assert!(
                    !recorded || status.health == ServerBackupHealth::Current,
                    "after {pause} µs: {status:?}"
                );
                assert!(recorded || status.running, "after {pause} µs: {status:?}");
                if !status.running {
                    break;
                }
            }
        };
        tokio::join!(ends, asks);
    }
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn the_pages_hear_of_the_end_once_the_backup_is_over(pool: PgPool) {
    let _gate = acquire_test_binary_gate().await;
    let server = Fixture::new(pool, BORG).await;
    let state = &server.state;
    let mut messages = state.ui_broadcast.subscribe();
    let handle = state
        .server_backup
        .try_start(&state.shutdown_token)
        .unwrap();
    // Without its settings a run ends at once, and says so all the same.
    sqlx::query!("DELETE FROM server_backup_settings")
        .execute(&state.pool)
        .await
        .unwrap();

    spawn(state, "alice".to_owned(), handle);

    let message = tokio::time::timeout(Duration::from_secs(30), messages.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(message, ServerToUi::DataChanged), "{message:?}");
    assert!(!state.server_backup.is_running());
}
