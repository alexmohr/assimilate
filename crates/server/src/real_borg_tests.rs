// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Runs the server's borg command lines against the real borg 1.4 that
//! `ASSIMILATE_TEST_BORG` names. The fake borgs of the other tests take any
//! command line, so only these tests notice one that borg refuses, or output
//! that does not look as the server expects. [`borg_2`] runs those for borg 2
//! repositories.

use std::{path::PathBuf, process::Stdio, time::Duration};

use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
    response::Response,
};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use shared::{
    append_only::MaintenanceOutcome,
    archive_growth::ArchiveGrowthStatus,
    borg::{BorgStatus, CommandLine},
    types::BorgEncryption,
};

use crate::{
    AppState,
    api::{
        archives,
        auth::{AuthUser, RequireAdmin},
        diff, export, keys, repos,
        repos::ExecBorgRequest,
        search,
    },
    archive_growth,
    borg::{
        TestBinaryOverrideGuard, acquire_test_binary_gate, override_binary_for_tests,
        use_borg_2_for_tests,
    },
    db,
    error::{ApiError, ApiJson},
    incomplete, maintenance,
    test_support::{
        TEST_CLIENT_IP, TestSshKeyDir, TestSshServer, build_test_state, insert_agent_schedule,
        insert_auth_user, make_admin, spawn_test_ssh_server, write_script,
    },
};

mod borg_2;

const PASSPHRASE: &str = "hunter2";

/// How long background work and borg get.
const PATIENCE: Duration = Duration::from_mins(2);

/// The archives of the agent `web`, all of one hour. Pruning keeps the oldest
/// and the newest of them.
const OLDEST: &str = "web-2026-01-02T10:00:00";
const MIDDLE: &str = "web-2026-01-02T10:20:00";
const NEWEST: &str = "web-2026-01-02T10:40:00";

/// A server that has created a repository on a stand-in host, where every
/// borg is the real one.
struct Server {
    state: AppState,
    user: AuthUser,
    repo_id: i64,
    version: CommandLine,
    real_borg: PathBuf,
    dir: tempfile::TempDir,
    host: TestSshServer,
    _keys: TestSshKeyDir,
    _binary: TestBinaryOverrideGuard,
    _gate: tokio::sync::MutexGuard<'static, ()>,
}

impl Server {
    async fn start(pool: sqlx::PgPool) -> Self {
        Self::start_with(pool, CommandLine::V1).await
    }

    /// A server with borg 1.x only, or with borg 2 as well for a repository of
    /// that version.
    async fn start_with(pool: sqlx::PgPool, version: CommandLine) -> Self {
        let gate = acquire_test_binary_gate().await;
        let real = std::env::var("ASSIMILATE_TEST_BORG")
            .expect("ASSIMILATE_TEST_BORG has to name a borg 1.4 executable");
        let dir = tempfile::tempdir().unwrap();
        let borg = install_real_borg(dir.path(), CommandLine::V1, "REAL_BORG", &real).await;
        let real = match version {
            CommandLine::V1 => real,
            CommandLine::V2 => {
                let real = std::env::var("ASSIMILATE_TEST_BORG2")
                    .expect("ASSIMILATE_TEST_BORG2 has to name a borg 2 executable");
                let borg_2 = install_real_borg(dir.path(), version, "REAL_BORG2", &real).await;
                let status = use_borg_2_for_tests(borg_2).await;
                assert!(matches!(status, BorgStatus::Available { .. }), "{status:?}");
                real
            }
        };

        let state = build_test_state(pool, b"real-borg-test-key");
        let user = insert_auth_user(&state.pool, "admin").await;
        make_admin(&state.pool, user.user_id).await;
        let mut server = Self {
            state,
            user,
            repo_id: 0,
            version,
            dir,
            host: spawn_test_ssh_server().await,
            _keys: TestSshKeyDir::setup().await,
            _binary: override_binary_for_tests(borg),
            real_borg: real.into(),
            _gate: gate,
        };
        server.init().await;
        server
    }

    fn admin(&self) -> RequireAdmin {
        RequireAdmin(self.user.clone())
    }

    fn state(&self) -> State<AppState> {
        State(self.state.clone())
    }

    fn repo_path(&self) -> String {
        self.dir.path().join("repo").display().to_string()
    }

    async fn init(&mut self) {
        let request = json!({
            "name": "repo",
            "repo_path": self.repo_path(),
            "ssh_user": "borg",
            "ssh_host": "127.0.0.1",
            "ssh_port": self.host.port,
            "passphrase": PASSPHRASE,
            "encryption": BorgEncryption::default_for(self.version),
        });
        let request = ApiJson(serde_json::from_value(request).unwrap());
        let (status, Json(created)) = Box::pin(repos::init_repo(
            self.state(),
            self.admin(),
            TEST_CLIENT_IP,
            request,
        ))
        .await
        .unwrap();
        assert_eq!(status, StatusCode::CREATED);
        self.repo_id = created.repo.id;
    }

    /// Writes `config` into a source and backs it up as `name`, as an agent
    /// of the host would.
    async fn back_up(&self, name: &str, config: &str) {
        let source = self.dir.path().join("source");
        tokio::fs::create_dir_all(source.join("etc")).await.unwrap();
        tokio::fs::write(source.join("etc/app.conf"), config)
            .await
            .unwrap();
        let (_, time) = name.split_once('-').unwrap();
        let archive = self.version.new_archive(name);
        let args = ["create", "--timestamp", time, &archive, "etc"];
        let created = self.host_borg(&args).output().await.unwrap();
        assert!(created.status.success(), "{created:?}");
    }

    /// borg, as the repository's host itself runs it.
    fn host_borg(&self, args: &[&str]) -> tokio::process::Command {
        let mut command = tokio::process::Command::new(&self.real_borg);
        command
            .args(args)
            .current_dir(self.dir.path().join("source"))
            .env("BORG_REPO", self.repo_path())
            .env("BORG_PASSPHRASE", PASSPHRASE)
            .env("BORG_BASE_DIR", self.dir.path().join("host"))
            .kill_on_drop(true);
        command
    }

    fn archive(&self, name: &str) -> Path<(i64, String)> {
        Path((self.repo_id, name.to_owned()))
    }

    async fn idle(&self) {
        self.state
            .background_task_tracker
            .assert_idle(PATIENCE)
            .await;
    }

    /// Syncs the archives of the repository.
    async fn sync(&self) {
        let (status, _) = repos::sync_repo(
            self.state(),
            self.admin(),
            query(json!({ "build_index": true })),
            Path(self.repo_id),
        )
        .await
        .unwrap();
        assert_eq!(status, StatusCode::ACCEPTED);
        self.idle().await;
    }

    /// The names the server lists, newest first.
    async fn listed(&self) -> Vec<String> {
        let Json(listed) =
            archives::list_archives(self.state(), self.user.clone(), Path(self.repo_id))
                .await
                .unwrap();
        listed.into_iter().map(|archive| archive.name).collect()
    }

    async fn set_passphrase(&self, passphrase: &str) -> Result<StatusCode, ApiError> {
        keys::set_passphrase(
            self.state(),
            self.admin(),
            TEST_CLIENT_IP,
            Path(self.repo_id),
            request(json!({ "passphrase": passphrase })),
        )
        .await
    }

    async fn export_key(&self) -> String {
        let exported = keys::export_key(
            self.state(),
            self.admin(),
            TEST_CLIENT_IP,
            Path(self.repo_id),
        )
        .await
        .unwrap();
        String::from_utf8(body(exported).await).unwrap()
    }

    async fn change_passphrase(&self, passphrase: &str) {
        let ApiJson(changed) = request(json!({ "new_passphrase": passphrase }));
        let status = keys::change_passphrase(
            self.state(),
            self.admin(),
            TEST_CLIENT_IP,
            Path(self.repo_id),
            Json(changed),
        )
        .await
        .unwrap();
        assert_eq!(status, StatusCode::NO_CONTENT);
    }

    async fn import_key(&self, key_data: &str) -> Response {
        let ApiJson(key) = request(json!({ "key_data": key_data }));
        keys::import_key(
            self.state(),
            self.admin(),
            TEST_CLIENT_IP,
            Path(self.repo_id),
            Json(key),
        )
        .await
        .unwrap()
    }
}

/// Puts the stand-in for borg of `version` into `dir`, which runs the borg at
/// `real` and has it named by `variable`, and returns its path.
async fn install_real_borg(
    dir: &std::path::Path,
    version: CommandLine,
    variable: &str,
    real: &str,
) -> PathBuf {
    let name = version.executable_name();
    let stand_in = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/real-borg")
        .join(name);
    let borg = dir.join(name);
    write_script(
        &borg,
        &format!(
            "#!/bin/sh\nexport {variable}='{real}' BORG_BASE_DIR='{}'\nexec '{}' \"$@\"\n",
            dir.join("base").display(),
            stand_in.display()
        ),
    )
    .await;
    borg
}

fn request<T: DeserializeOwned>(value: Value) -> ApiJson<T> {
    ApiJson(serde_json::from_value(value).unwrap())
}

fn query<T: DeserializeOwned>(value: Value) -> Query<T> {
    Query(serde_json::from_value(value).unwrap())
}

async fn body(response: Response) -> Vec<u8> {
    axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap()
        .to_vec()
}

#[ignore = "requires DATABASE_URL and ASSIMILATE_TEST_BORG"]
#[sqlx::test(migrations = "./migrations")]
async fn archives_can_be_read(pool: sqlx::PgPool) {
    let server = Box::pin(Server::start(pool)).await;
    server.back_up(OLDEST, "one\n").await;
    server.back_up(NEWEST, "one\ntwo\n").await;
    server.sync().await;
    assert_eq!(server.listed().await, [NEWEST, OLDEST]);

    let Json(info) =
        archives::archive_info(server.state(), server.user.clone(), server.archive(NEWEST))
            .await
            .unwrap();
    assert_eq!((info.nfiles, info.original_size), (1, 8));
    assert!(info.deduplicated_size > 0);

    let Json(contents) = archives::list_contents(
        server.state(),
        server.user.clone(),
        server.archive(NEWEST),
        query(json!({ "path": "etc" })),
    )
    .await
    .unwrap();
    let contents: Vec<_> = contents
        .entries
        .iter()
        .map(|entry| (entry.path.as_str(), entry.size))
        .collect();
    assert_eq!(contents, [("etc/app.conf", 8)]);

    let Json(found) = search::search_archive(
        server.state(),
        server.user.clone(),
        server.archive(NEWEST),
        query(json!({ "pattern": "**/*.conf" })),
    )
    .await
    .unwrap();
    let found: Vec<_> = found.items.iter().map(|item| item.path.as_str()).collect();
    assert_eq!(found, ["etc/app.conf"]);

    archive_growth::ensure(&server.state, server.repo_id, NEWEST)
        .await
        .unwrap();
    server.idle().await;
    let growth = archive_growth::read(&server.state.pool, server.repo_id, NEWEST)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(growth.status, ArchiveGrowthStatus::Done, "{growth:?}");
    let growth = growth.growth.unwrap();
    assert_eq!(growth.files, 1);
    assert!(growth.total_bytes > 0);

    let extracted = archives::extract_file(
        server.state(),
        server.user.clone(),
        TEST_CLIENT_IP,
        server.archive(NEWEST),
        query(json!({ "path": "etc/app.conf" })),
    )
    .await
    .unwrap();
    assert_eq!(body(extracted).await, b"one\ntwo\n");

    let exported = export::export_archive(
        server.state(),
        server.user.clone(),
        TEST_CLIENT_IP,
        server.archive(NEWEST),
        query(json!({})),
    )
    .await
    .unwrap();
    // The magic number of an lz4 frame.
    assert!(body(exported).await.starts_with(&[0x04, 0x22, 0x4D, 0x18]));

    let Json(changes) = diff::diff_archives(
        server.state(),
        server.user.clone(),
        Path(server.repo_id),
        query(json!({ "archive1": OLDEST, "archive2": NEWEST })),
    )
    .await
    .unwrap();
    assert_eq!(changes.modified, ["etc/app.conf"]);
    assert_eq!(changes.total_changes, 1);

    server.host.shutdown().await;
}

#[ignore = "requires DATABASE_URL and ASSIMILATE_TEST_BORG"]
#[sqlx::test(migrations = "./migrations")]
async fn archives_can_be_deleted_and_pruned(pool: sqlx::PgPool) {
    let server = Box::pin(Server::start(pool)).await;
    let pool = &server.state.pool;
    let agent = db::insert_agent(pool, "web", None, "hash", None, None)
        .await
        .unwrap();
    insert_agent_schedule(pool, server.repo_id, agent.id, "daily").await;
    db::append_only::ensure_maintenance(pool, server.repo_id, None)
        .await
        .unwrap();
    let doomed = "web-2026-01-01T10:00:00";
    for name in [doomed, OLDEST, MIDDLE, NEWEST] {
        server.back_up(name, name).await;
    }
    server.sync().await;

    let (status, _) = archives::delete_archive(
        server.state(),
        server.user.clone(),
        TEST_CLIENT_IP,
        server.archive(doomed),
        query(json!({ "force": true })),
    )
    .await
    .unwrap();
    assert_eq!(status, StatusCode::ACCEPTED);
    server.idle().await;
    assert_eq!(server.listed().await, [NEWEST, MIDDLE, OLDEST]);

    maintenance::run(&server.state, server.repo_id, "test").await;
    let runs = db::append_only::list_recent_runs(pool, server.repo_id, 1)
        .await
        .unwrap();
    let run = runs.first().unwrap();
    assert_eq!(run.outcome, MaintenanceOutcome::Ok, "{run:?}");
    assert_eq!(run.archives_removed, 1, "{run:?}");
    assert!(run.bytes_freed > 0, "{run:?}");

    // What the console shows is what is left in the repository.
    let Json(console) = repos::exec_borg(
        server.state(),
        server.admin(),
        TEST_CLIENT_IP,
        Path(server.repo_id),
        ApiJson(ExecBorgRequest {
            args: vec!["list".to_owned(), "--short".to_owned()],
        }),
    )
    .await
    .unwrap();
    assert_eq!(
        console.stdout.lines().collect::<Vec<_>>(),
        [OLDEST, NEWEST],
        "{console:?}"
    );

    server.host.shutdown().await;
}

#[ignore = "requires DATABASE_URL and ASSIMILATE_TEST_BORG"]
#[sqlx::test(migrations = "./migrations")]
async fn an_incomplete_archive_is_set_aside(pool: sqlx::PgPool) {
    let server = Box::pin(Server::start(pool)).await;
    let pool = &server.state.pool;
    server.back_up(OLDEST, "one\n").await;
    server.sync().await;
    let started_at = "2026-01-02T10:00:00Z".parse().unwrap();
    // The sync made an agent of the host that borg says wrote the archive.
    for agent in db::list_agents(pool, true).await.unwrap() {
        let repo_id = server.repo_id;
        db::incomplete_archives::mark_run_incomplete(pool, agent.id, repo_id, None, started_at)
            .await
            .unwrap();
    }

    let renamed = incomplete::set_aside_unmarked(&server.state, server.repo_id).await;
    let set_aside = shared::archive_names::set_aside_name(OLDEST);
    assert_eq!(renamed, [set_aside.as_str()]);
    let Json(info) = archives::archive_info(
        server.state(),
        server.user.clone(),
        server.archive(&set_aside),
    )
    .await
    .unwrap();
    assert_eq!(info.nfiles, 1);

    server.host.shutdown().await;
}

#[ignore = "requires DATABASE_URL and ASSIMILATE_TEST_BORG"]
#[sqlx::test(migrations = "./migrations")]
async fn a_key_can_be_exported_changed_and_imported(pool: sqlx::PgPool) {
    let server = Box::pin(Server::start(pool)).await;
    let old_key = server.export_key().await;
    assert!(old_key.starts_with("BORG_KEY "));

    // Nothing but the new passphrase opens the repository afterwards.
    server.change_passphrase("correct horse").await;
    let refused = server.set_passphrase(PASSPHRASE).await;
    assert!(
        matches!(&refused, Err(ApiError::BadRequest(m)) if m.contains("passphrase")),
        "{refused:?}"
    );
    let new_key = server.export_key().await;
    assert_ne!(old_key, new_key);
    let imported = server.import_key(&new_key).await;
    assert_eq!(imported.status(), StatusCode::NO_CONTENT);

    // The old key brings its own passphrase back.
    let imported = server.import_key(&old_key).await;
    assert_eq!(imported.status(), StatusCode::OK);
    let warning: Value = serde_json::from_slice(&body(imported).await).unwrap();
    assert_eq!(warning.get("stored_passphrase"), Some(&json!("rejected")));
    assert_eq!(
        server.set_passphrase(PASSPHRASE).await.unwrap(),
        StatusCode::NO_CONTENT
    );

    server.host.shutdown().await;
}

#[ignore = "requires DATABASE_URL and ASSIMILATE_TEST_BORG"]
#[sqlx::test(migrations = "./migrations")]
async fn a_missing_archive_and_a_held_lock_are_recognised(pool: sqlx::PgPool) {
    let server = Box::pin(Server::start(pool)).await;
    server.back_up(OLDEST, "one\n").await;

    let missing =
        archives::archive_info(server.state(), server.user.clone(), server.archive(NEWEST)).await;
    assert!(matches!(missing, Err(ApiError::NotFound(_))), "{missing:?}");

    let repo = server.repo_path();
    // `cat` ends with its stdin, so it cannot outlive the test.
    // Borg complains at its end, since its lock is broken by then.
    let mut holder = server
        .host_borg(&["with-lock", &repo, "cat"])
        .stdin(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let lock = server.dir.path().join("repo/lock.exclusive");
    tokio::time::timeout(PATIENCE, async {
        while !tokio::fs::try_exists(&lock).await.unwrap() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    let locked = server.set_passphrase(PASSPHRASE).await;
    assert!(matches!(locked, Err(ApiError::Conflict(_))), "{locked:?}");

    let Json(broken) = repos::break_lock(
        server.state(),
        server.admin(),
        TEST_CLIENT_IP,
        Path(server.repo_id),
    )
    .await
    .unwrap();
    assert_eq!(broken.message, "lock broken on repository 'repo'");
    let opened = server.set_passphrase(PASSPHRASE).await;
    assert_eq!(opened.unwrap(), StatusCode::NO_CONTENT);

    // Closes its stdin first.
    holder.wait().await.unwrap();
    server.host.shutdown().await;
}
