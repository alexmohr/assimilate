// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use std::{path::PathBuf, time::Duration};

use shared::{
    database::{ANNOTATION_DATABASE, ANNOTATION_DATABASES, DatabaseBackupConfig, DumpFormat},
    task_registry::TaskRegistry,
    types::AgentConfig,
};
use tokio::io::AsyncReadExt as _;

use super::*;
use crate::{
    executor::{ExecutorCommand, OwnedTaskContext},
    tests::{
        fake_kube::{FakeKube, Reply},
        host_postgres::HostPostgres,
    },
};

/// What the mock borg's `extract --stdout` writes.
const PAYLOAD: &[u8] = b"mock-file-content-from-borg-extract\n";

fn mock_borg() -> PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/mock-borg/borg")
}

fn host_source_id() -> DatabaseSourceId {
    DatabaseSourceId {
        runtime: DatabaseRuntime::Host,
        namespace: String::new(),
        name: "postgresql".to_owned(),
    }
}

fn restoring(source: DatabaseSourceId, target: DatabaseRestoreTarget) -> DatabaseRestore {
    DatabaseRestore {
        source,
        database: "orders".to_owned(),
        archive_path: "var/lib/assimilate/database-dumps/schedule-1/orders.pgdump".to_owned(),
        format: DumpFormat::PgCustom,
        target,
    }
}

fn into_new() -> DatabaseRestore {
    restoring(
        host_source_id(),
        DatabaseRestoreTarget::NewDatabase {
            name: "orders_restored".to_owned(),
        },
    )
}

/// Runs the restore task with the mock borg, whose environment `borg_env`
/// adds to, and returns what it reported, as JSON.
async fn run_task(
    restore: DatabaseRestore,
    runtimes: DatabaseRuntimes,
    borg: Borg,
) -> serde_json::Value {
    run_task_under(DatabaseRules::Any, restore, runtimes, borg).await
}

/// Runs the restore task on a host that holds the server to `rules`.
async fn run_task_under(
    rules: DatabaseRules,
    restore: DatabaseRestore,
    runtimes: DatabaseRuntimes,
    borg: Borg,
) -> serde_json::Value {
    let (tx, mut rx) = mpsc::channel(8);
    let ctx = OwnedTaskContext {
        hostname: "hostname".to_owned(),
        server: crate::endpoint::test_support::endpoint("ws://127.0.0.1:9"),
        outbound_tx: tx,
        borg,
    };
    run_database_restore_task(
        DatabaseRestoreTaskParams {
            repo_id: RepoId(1),
            target: BackupTarget::default(),
            archive_name: "host-2026-10-16".to_owned(),
            restore,
            runtimes,
            request_id: "req-db".to_owned(),
            rules,
        },
        ctx.borrowed(),
        &ctx.borg,
    )
    .await;
    serde_json::to_value(rx.recv().await.unwrap()).unwrap()
}

fn with_mock_borg(env: &[(&str, &str)]) -> Borg {
    let env = env
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    Borg::with_extra_env(mock_borg(), env)
}

fn kind(reply: &serde_json::Value) -> &str {
    reply
        .pointer("/type")
        .and_then(serde_json::Value::as_str)
        .unwrap()
}

/// The error a failed restore reported, either way it can be reported.
fn error(reply: &serde_json::Value) -> String {
    ["/payload/error", "/payload/error_message"]
        .into_iter()
        .find_map(|pointer| reply.pointer(pointer).and_then(serde_json::Value::as_str))
        .unwrap()
        .to_owned()
}

#[tokio::test]
async fn a_dump_is_streamed_from_borg_into_a_new_database() {
    let pg = HostPostgres::install(&[]).await;

    let reply = run_task(into_new(), pg.runtimes(), with_mock_borg(&[])).await;

    assert_eq!(kind(&reply), "RestoreCompleted");
    assert_eq!(
        reply.pointer("/payload/success"),
        Some(&serde_json::json!(true))
    );
    assert_eq!(
        reply.pointer("/payload/files_restored"),
        Some(&serde_json::json!(1))
    );
    assert_eq!(
        reply.pointer("/payload/request_id"),
        Some(&serde_json::json!("req-db"))
    );
    assert_eq!(pg.programs().await, ["createdb", "pg_restore"]);
    assert_eq!(pg.restored().await, PAYLOAD);
}

#[tokio::test]
async fn a_dump_restored_over_the_original_cleans_it_first() {
    let pg = HostPostgres::install(&[]).await;

    let restore = restoring(host_source_id(), DatabaseRestoreTarget::Original);
    let reply = run_task(restore, pg.runtimes(), with_mock_borg(&[])).await;

    assert_eq!(
        reply.pointer("/payload/success"),
        Some(&serde_json::json!(true))
    );
    assert_eq!(pg.programs().await, ["pg_restore"]);
    let log = pg.log().await;
    assert!(log.contains("--clean --if-exists"), "{log}");
    assert!(log.contains("--dbname=orders"), "{log}");
}

#[tokio::test]
async fn a_dump_is_restored_into_the_pod_its_source_runs_in_now() {
    let dir = tempfile::tempdir().unwrap();
    let pod = serde_json::from_value(serde_json::json!({
        "metadata": {
            "name": "db-1",
            "namespace": "shop",
            "annotations": {
                ANNOTATION_DATABASE: "postgresql",
                ANNOTATION_DATABASES: "orders",
            },
            "ownerReferences": [{
                "apiVersion": "apps/v1", "kind": "StatefulSet", "name": "db",
                "uid": "1", "controller": true,
            }],
        },
        "spec": { "containers": [{ "name": "postgres" }] },
        "status": { "phase": "Running" },
    }))
    .unwrap();
    let kube = FakeKube::start(vec![pod]).await;
    kube.reply(
        "shop",
        "db-1",
        "postgres",
        "--dbname=orders",
        Reply::ok(b""),
    );
    let runtimes = DatabaseRuntimes {
        kubernetes: true,
        kubeconfig_path: Some(
            kube.kubeconfig(dir.path())
                .await
                .to_string_lossy()
                .into_owned(),
        ),
        ..DatabaseRuntimes::default()
    };
    let source = DatabaseSourceId {
        runtime: DatabaseRuntime::Kubernetes,
        namespace: "shop".to_owned(),
        name: "db".to_owned(),
    };

    let restore = restoring(source, DatabaseRestoreTarget::Original);
    let reply = run_task(restore, runtimes, with_mock_borg(&[])).await;

    assert_eq!(
        reply.pointer("/payload/success"),
        Some(&serde_json::json!(true)),
        "{reply}"
    );
    assert_eq!(kube.calls(), ["shop/db-1 postgres --dbname=orders"]);
    assert_eq!(kube.inputs(), [PAYLOAD.to_vec()]);
}

#[tokio::test]
async fn a_source_that_is_not_running_here_is_refused() {
    let pg = HostPostgres::install(&[]).await;
    let mut restore = into_new();
    restore.source.name = "elsewhere".to_owned();

    let reply = run_task(restore, pg.runtimes(), with_mock_borg(&[])).await;

    assert_eq!(kind(&reply), "OperationFailed");
    assert_eq!(error(&reply), "host:elsewhere is not running on this host");
    assert_eq!(pg.programs().await.len(), 0);
}

#[tokio::test]
async fn a_source_whose_runtime_is_off_is_refused() {
    let pg = HostPostgres::install(&[]).await;
    let mut restore = into_new();
    restore.source.runtime = DatabaseRuntime::Docker;

    let reply = run_task(restore, pg.runtimes(), with_mock_borg(&[])).await;

    assert_eq!(kind(&reply), "OperationFailed");
    assert!(
        error(&reply).ends_with("this host does not search docker for databases"),
        "{reply}"
    );
}

#[tokio::test]
async fn a_runtime_that_cannot_be_reached_is_reported() {
    let mut restore = into_new();
    restore.source = DatabaseSourceId {
        runtime: DatabaseRuntime::Kubernetes,
        namespace: "shop".to_owned(),
        name: "db".to_owned(),
    };
    let runtimes = DatabaseRuntimes {
        kubernetes: true,
        kubeconfig_path: Some("/nonexistent/kubeconfig".to_owned()),
        // Turned on, but not searched for a source in the cluster.
        docker: true,
        docker_socket: Some("/nonexistent/docker.sock".to_owned()),
        ..DatabaseRuntimes::default()
    };

    let reply = run_task(restore, runtimes, with_mock_borg(&[])).await;

    assert_eq!(kind(&reply), "OperationFailed");
    let error = error(&reply);
    assert!(
        error.starts_with("could not reach the Kubernetes cluster"),
        "{error}"
    );
    assert!(!error.contains("container engine"), "{error}");
    assert!(error.ends_with("cannot restore into shop/db"), "{error}");
}

#[tokio::test]
async fn a_new_database_that_cannot_be_created_fails_the_restore() {
    let pg = HostPostgres::install(&["createdb"]).await;

    let reply = run_task(into_new(), pg.runtimes(), with_mock_borg(&[])).await;

    assert_eq!(kind(&reply), "RestoreCompleted");
    assert_eq!(
        reply.pointer("/payload/success"),
        Some(&serde_json::json!(false))
    );
    assert_eq!(
        reply.pointer("/payload/files_restored"),
        Some(&serde_json::json!(0))
    );
    let error = error(&reply);
    assert!(
        error.starts_with("could not create the database orders_restored"),
        "{error}"
    );
    assert!(error.contains("createdb: error: it broke"), "{error}");
    assert_eq!(pg.programs().await, ["createdb"]);
}

#[tokio::test]
async fn a_failed_restore_drops_the_new_database_again() {
    let pg = HostPostgres::install(&["pg_restore"]).await;

    let reply = run_task(into_new(), pg.runtimes(), with_mock_borg(&[])).await;

    assert_eq!(
        reply.pointer("/payload/success"),
        Some(&serde_json::json!(false))
    );
    let error = error(&reply);
    assert!(error.contains("pg_restore: error: it broke"), "{error}");
    assert_eq!(pg.programs().await, ["createdb", "pg_restore", "dropdb"]);
}

#[tokio::test]
async fn a_failing_borg_is_what_the_restore_reports() {
    let pg = HostPostgres::install(&[]).await;

    let reply = run_task(
        into_new(),
        pg.runtimes(),
        with_mock_borg(&[("MOCK_BORG_FAIL", "1")]),
    )
    .await;

    assert_eq!(
        reply.pointer("/payload/success"),
        Some(&serde_json::json!(false))
    );
    let error = error(&reply);
    assert!(
        error.starts_with("borg extract failed (exit 2): borg: Remote Exception"),
        "{error}"
    );
    let programs = pg.programs().await;
    assert_eq!(programs.first().map(String::as_str), Some("createdb"));
    assert_eq!(programs.last().map(String::as_str), Some("dropdb"));
    assert!(
        !pg.log().await.contains("pg_restore"),
        "pg_restore was stopped before it saw the end of its input"
    );
}

#[tokio::test]
async fn a_borg_warning_restores_the_dump_and_is_logged() {
    let pg = HostPostgres::install(&[]).await;

    let (reply, logs) = crate::tests::logs::logs_while(Box::pin(run_task(
        into_new(),
        pg.runtimes(),
        with_mock_borg(&[("MOCK_BORG_SIMULATE_WARNING", "1")]),
    )))
    .await;

    assert_eq!(
        reply.pointer("/payload/success"),
        Some(&serde_json::json!(true))
    );
    assert_eq!(pg.restored().await, PAYLOAD);
    assert!(logs.contains("WARN"), "{logs}");
    assert!(logs.contains("borg extract"), "{logs}");
    assert!(
        logs.contains("file changed while we backed it up"),
        "{logs}"
    );
}

/// Damage that borg's listing does not know of only shows once borg has read
/// the whole dump.
#[tokio::test]
async fn a_dump_borg_could_not_read_in_full_is_not_reported_as_restored() {
    use std::os::unix::fs::PermissionsExt as _;

    let pg = HostPostgres::install(&[]).await;
    let restore = into_new();
    let dir = tempfile::tempdir().unwrap();
    let binary = dir.path().join("borg");
    let script = format!(
        "#!/bin/sh\n[ \"$1\" = extract ] || exit 0\necho dump\necho '{}: backup error' >&2\nexit \
         1\n",
        restore.archive_path
    );
    tokio::fs::write(&binary, script).await.unwrap();
    tokio::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755))
        .await
        .unwrap();

    let reply = run_task(
        restore,
        pg.runtimes(),
        Borg::with_extra_env(binary, Vec::new()),
    )
    .await;

    assert_eq!(
        reply.pointer("/payload/success"),
        Some(&serde_json::json!(false))
    );
    let error = error(&reply);
    assert!(
        error.starts_with(
            "the database orders_restored was restored from a damaged dump and lacks data: "
        ),
        "{error}"
    );
}

#[tokio::test]
async fn a_borg_that_cannot_start_is_an_operation_failure() {
    let pg = HostPostgres::install(&[]).await;
    let borg = Borg::with_extra_env(PathBuf::from("/nonexistent/borg"), Vec::new());

    let reply = run_task(into_new(), pg.runtimes(), borg).await;

    assert_eq!(kind(&reply), "OperationFailed");
    assert!(
        error(&reply).starts_with("failed to execute borg"),
        "{reply}"
    );
    assert_eq!(pg.programs().await.len(), 0);
}

/// The mock borg's environment for an extract that writes nothing to stdout
/// and exits with `code`.
fn empty_extract(code: &str) -> Borg {
    with_mock_borg(&[
        ("MOCK_BORG_EXIT_SUBCOMMAND", "extract"),
        ("MOCK_BORG_EXIT_CODE", code),
    ])
}

/// What a restore of an empty dump at [`restoring`]'s path reports.
const EMPTY_DUMP: &str = "the archive holds no data for the dump \
                          var/lib/assimilate/database-dumps/schedule-1/orders.pgdump: it is \
                          empty, so nothing was restored";

#[tokio::test]
async fn a_dump_borg_never_matched_fails_the_restore_with_borgs_warning() {
    let pg = HostPostgres::install(&[]).await;

    let reply = run_task(into_new(), pg.runtimes(), empty_extract("1")).await;

    assert_eq!(kind(&reply), "RestoreCompleted");
    assert_eq!(
        reply.pointer("/payload/success"),
        Some(&serde_json::json!(false))
    );
    assert_eq!(
        reply.pointer("/payload/files_restored"),
        Some(&serde_json::json!(0))
    );
    assert_eq!(
        error(&reply),
        format!("{EMPTY_DUMP} (borg: mock-borg: extract ended with status 1)")
    );
    assert_eq!(
        pg.programs().await,
        ["createdb", "dropdb"],
        "the new database is dropped again, never restored into"
    );
}

#[tokio::test]
async fn an_empty_dump_fails_the_restore_even_when_borg_succeeded() {
    let pg = HostPostgres::install(&[]).await;
    let borg = empty_extract("0");

    let reply = run_task(
        restoring(host_source_id(), DatabaseRestoreTarget::Original),
        pg.runtimes(),
        borg,
    )
    .await;

    assert_eq!(
        reply.pointer("/payload/success"),
        Some(&serde_json::json!(false))
    );
    assert!(error(&reply).starts_with(EMPTY_DUMP), "{reply}");
    assert!(pg.programs().await.is_empty(), "pg_restore never ran");
}

/// A stand-in `sqlite3` in `dir` that logs its calls to `dir/log`, loads
/// its stdin into the file it is given, and copies the file `.restore`
/// names over it, the way the real one does.
async fn install_sqlite3(dir: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt as _;
    let script = dir.join("sqlite3");
    let body = format!(
        "#!/bin/sh\necho \"sqlite3 $*\" >> {}\nif [ $# -eq 3 ]; then cp -- \"${{3#.restore }}\" \
         \"$2\"; else cat > \"$2\"; fi\n",
        dir.join("log").display()
    );
    tokio::fs::write(&script, body).await.unwrap();
    tokio::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
        .await
        .unwrap();
}

#[tokio::test]
async fn an_empty_dump_never_replaces_a_live_sqlite_database() {
    let bin = tempfile::tempdir().unwrap();
    install_sqlite3(bin.path()).await;
    let data = tempfile::tempdir().unwrap();
    let live = data.path().join("app.db");
    tokio::fs::write(&live, b"live database").await.unwrap();
    let live_path = live.to_string_lossy().into_owned();
    let me = nix::unistd::User::from_uid(nix::unistd::getuid())
        .unwrap()
        .unwrap()
        .name;
    let runtimes = DatabaseRuntimes {
        host_sqlite: shared::database::HostSqlite {
            enabled: true,
            os_user: Some(me),
            files: vec![live_path.clone()],
            bin_dir: Some(bin.path().to_string_lossy().into_owned()),
        },
        ..DatabaseRuntimes::default()
    };
    let restore = DatabaseRestore {
        source: DatabaseSourceId {
            runtime: DatabaseRuntime::Host,
            namespace: String::new(),
            name: "sqlite".to_owned(),
        },
        database: live_path,
        format: DumpFormat::SqliteSql,
        ..restoring(host_source_id(), DatabaseRestoreTarget::Original)
    };

    let reply = run_task(restore, runtimes, empty_extract("1")).await;

    assert_eq!(
        reply.pointer("/payload/success"),
        Some(&serde_json::json!(false))
    );
    assert!(error(&reply).starts_with(EMPTY_DUMP), "{reply}");
    assert_eq!(tokio::fs::read(&live).await.unwrap(), b"live database");
    assert!(
        !tokio::fs::try_exists(bin.path().join("log")).await.unwrap(),
        "sqlite3 never ran"
    );
}

#[test]
fn the_dump_is_extracted_to_stdout_by_its_path() {
    assert_eq!(
        extract_dump_args("host-1", "-odd/orders.pgdump"),
        [
            "extract",
            "--stdout",
            "--lock-wait",
            "600",
            "::host-1",
            "--",
            "-odd/orders.pgdump"
        ]
    );
}

#[test]
fn only_the_sources_own_runtime_is_searched() {
    let all = DatabaseRuntimes {
        kubernetes: true,
        docker: true,
        host: true,
        host_port: Some(5433),
        ..DatabaseRuntimes::default()
    };
    for runtime in [
        DatabaseRuntime::Kubernetes,
        DatabaseRuntime::Docker,
        DatabaseRuntime::Host,
    ] {
        let only = only_runtime(&all, runtime).unwrap();
        let on = [only.kubernetes, only.docker, only.host];
        assert_eq!(on.iter().filter(|on| **on).count(), 1, "{runtime}");
        assert_eq!(only.host_port, Some(5433));
        assert_eq!(only_runtime(&DatabaseRuntimes::default(), runtime), None);
    }
    assert!(only_runtime(&all, DatabaseRuntime::Docker).unwrap().docker);
}

#[test]
fn a_new_database_needs_a_plain_name() {
    let mut restore = into_new();
    assert_eq!(rejection(&restore), None);
    restore.target = DatabaseRestoreTarget::NewDatabase {
        name: "-orders".to_owned(),
    };
    let reason = rejection(&restore).unwrap();
    assert!(reason.contains("\"-orders\""), "{reason}");
}

#[test]
fn a_database_name_from_an_archive_is_checked() {
    let mut restore = into_new();
    restore.database = "shop\n\\! id".to_owned();
    let reason = rejection(&restore).unwrap();
    assert!(reason.contains("control characters"), "{reason}");

    for connection in ["host=evil", "postgres://evil/x", "postgresql://evil/x"] {
        restore.database = connection.to_owned();
        let reason = rejection(&restore).unwrap();
        assert!(reason.contains("connection settings"), "{reason}");
    }
    restore.format = DumpFormat::MysqlSql;
    assert_eq!(rejection(&restore), None);
    restore.format = DumpFormat::SqliteSql;
    let reason = rejection(&restore).unwrap();
    assert!(reason.contains("absolute path"), "{reason}");
    restore.database = "/data/app.db".to_owned();
    assert_eq!(rejection(&restore), None);
}

/// A restore into the SQLite file `file` of a host whose settings list
/// `listed`.
fn restoring_sqlite(file: &str, listed: &str) -> (DatabaseRestore, DatabaseRuntimes) {
    let restore = DatabaseRestore {
        source: DatabaseSourceId {
            name: "sqlite".to_owned(),
            ..host_source_id()
        },
        database: file.to_owned(),
        format: DumpFormat::SqliteSql,
        ..restoring(host_source_id(), DatabaseRestoreTarget::Original)
    };
    let runtimes = DatabaseRuntimes {
        host_sqlite: shared::database::HostSqlite {
            enabled: true,
            files: vec![listed.to_owned()],
            ..shared::database::HostSqlite::default()
        },
        ..DatabaseRuntimes::default()
    };
    (restore, runtimes)
}

#[tokio::test]
async fn an_sqlite_file_only_the_archive_names_is_not_written() {
    let (restore, runtimes) = restoring_sqlite("/etc/cron.d/job", "/srv/app.db");

    let reply = run_task(restore, runtimes, with_mock_borg(&[])).await;

    assert_eq!(kind(&reply), "OperationFailed");
    let error = error(&reply);
    assert!(
        error.contains("does not list it among its SQLite databases"),
        "{error}"
    );
}

#[tokio::test]
async fn a_host_that_limits_hooks_checks_where_a_restore_goes() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("app.db").to_string_lossy().into_owned();
    let (restore, mut runtimes) = restoring_sqlite(&file, &file);
    let guarded = || DatabaseRules::Guarded(crate::host_policy::Guard::below(dir.path()));

    let missing = run_task_under(
        guarded(),
        restore.clone(),
        runtimes.clone(),
        with_mock_borg(&[]),
    )
    .await;
    assert!(error(&missing).contains("cannot be read"), "{missing}");

    // Whether a file the settings do not list is there stays untold.
    let (unlisted, _) = restoring_sqlite("/etc/shadow", &file);
    let untold = run_task_under(guarded(), unlisted, runtimes.clone(), with_mock_borg(&[])).await;
    assert!(error(&untold).contains("does not list it"), "{untold}");

    runtimes.host_sqlite.bin_dir = Some("bin".to_owned());
    let programs = run_task_under(guarded(), restore, runtimes, with_mock_borg(&[])).await;
    assert!(
        error(&programs).contains("the SQLite programs directory"),
        "{programs}"
    );
}

/// Whoever may write to the database's directory can put a link there after the
/// restore was let through.
#[tokio::test]
async fn a_file_replaced_with_a_link_while_borg_reads_is_not_written() {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("bin");
    tokio::fs::create_dir(&bin).await.unwrap();
    install_sqlite3(&bin).await;
    let file = dir.path().join("app.db").to_string_lossy().into_owned();
    let other = dir.path().join("other");
    for database in [file.as_ref(), other.as_path()] {
        tokio::fs::write(database, b"SQLite format 3\0")
            .await
            .unwrap();
    }
    let borg = dir.path().join("borg");
    let script = format!(
        "#!/bin/sh\ncase $1 in extract) ln -sf '{}' '{file}'; echo 'SELECT 1;';; esac\n",
        other.display()
    );
    tokio::fs::write(&borg, script).await.unwrap();
    tokio::fs::set_permissions(&borg, std::fs::Permissions::from_mode(0o755))
        .await
        .unwrap();
    let (restore, mut runtimes) = restoring_sqlite(&file, &file);
    runtimes.host_sqlite.bin_dir = Some(bin.to_string_lossy().into_owned());
    let guard = crate::host_policy::Guard::below(dir.path());

    let reply = run_task_under(
        DatabaseRules::Guarded(guard),
        restore,
        runtimes,
        Borg::with_extra_env(borg, Vec::new()),
    )
    .await;

    assert!(error(&reply).contains("is a symbolic link"), "{reply}");
    assert!(
        !tokio::fs::try_exists(bin.join("log")).await.unwrap(),
        "sqlite3 never ran"
    );
}

#[tokio::test]
async fn the_dump_stays_ended_once_borg_has() {
    let StreamingBorg { child, stdout, .. } = Borg::with_extra_env(PathBuf::from("sh"), Vec::new())
        .spawn(&["-c", "printf dump"], &[])
        .unwrap();
    let (exit_tx, exit_rx) = oneshot::channel();
    let mut dump = DumpStream::new(stdout, child, exit_tx);
    let mut read = Vec::new();
    dump.read_to_end(&mut read).await.unwrap();
    assert_eq!(read, b"dump");
    assert_eq!(dump.read(&mut [0u8; 8]).await.unwrap(), 0);
    assert_eq!(exit_rx.await.unwrap(), 0);
}

mod requests {
    use super::*;

    fn request(restore: DatabaseRestore) -> RestoreDatabaseRequest {
        RestoreDatabaseRequest {
            request_id: "req-db".to_owned(),
            repo_id: RepoId(1),
            archive_name: "host-2026-10-16".to_owned(),
            restore,
        }
    }

    async fn handle(executor: &Executor, restore: DatabaseRestore) -> serde_json::Value {
        let (tx, mut rx) = mpsc::channel(4);
        executor
            .dispatch(ExecutorCommand::RestoreDatabase(request(restore)), &tx)
            .await;
        executor
            .task_registry
            .shutdown(Duration::from_secs(10))
            .await;
        serde_json::to_value(rx.try_recv().unwrap()).unwrap()
    }

    fn configured() -> Executor {
        Executor::new(
            crate::endpoint::test_support::endpoint("ws://127.0.0.1:9"),
            TaskRegistry::default(),
        )
    }

    async fn configure(executor: &Executor) {
        let repo = shared::types::RepoConfig {
            repo_id: RepoId(1),
            name: "daily".to_owned(),
            repo_path: "/backups/daily".to_owned(),
            ssh_user: "borg".to_owned(),
            ssh_host: "storage.example.com".to_owned(),
            ssh_port: 22,
            ssh_host_key: String::new(),
            passphrase: "secret".to_owned(),
            compression: shared::types::Compression::Lz4,
            enabled: true,
            accept_relocation: false,
            append_only: false,
            rollback: None,
            remote_borg: None,
            borg_stall_timeout_secs: None,
            incomplete_archives: shared::types::IncompleteArchives::None,
            schedules: Vec::new(),
        };
        *executor.current_config.lock().await = Some(AgentConfig {
            agent_hostname: "hostname".to_owned(),
            vm_snapshot: shared::vm::VmSnapshotConfig::default(),
            database_backup: DatabaseBackupConfig::default(),
            skip_targets: Vec::new(),
            repos: vec![repo],
        });
    }

    #[tokio::test]
    async fn an_invalid_new_database_name_is_refused_before_anything_queues() {
        let executor = configured();
        configure(&executor).await;
        let mut restore = into_new();
        restore.target = DatabaseRestoreTarget::NewDatabase {
            name: "pg_catalog".to_owned(),
        };

        let reply = handle(&executor, restore).await;

        assert_eq!(kind(&reply), "OperationFailed");
        assert!(error(&reply).contains("\"pg_catalog\""), "{reply}");
        assert_eq!(executor.task_registry.pending_count(), 0);
    }

    #[tokio::test]
    async fn a_restore_without_a_config_is_refused() {
        let reply = handle(&configured(), into_new()).await;

        assert_eq!(kind(&reply), "OperationFailed");
        assert_eq!(error(&reply), "agent has no config yet");
    }

    #[tokio::test]
    async fn a_restore_is_queued_on_its_repository_and_searches_the_hosts_runtimes() {
        let executor = configured();
        configure(&executor).await;

        let reply = handle(&executor, into_new()).await;

        // The host's settings turn no runtime on.
        assert_eq!(kind(&reply), "OperationFailed");
        assert!(
            error(&reply).ends_with("this host does not search host for databases"),
            "{reply}"
        );
    }
}
