// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Restoring a dump into the database server its source runs on now.
//!
//! The dump streams into the restore client's stdin; nothing is staged on
//! disk. A restore into a new database creates it first and drops it again
//! when the restore fails, so a failed restore leaves nothing behind. A
//! restore over the original database runs in one transaction, so a failed
//! one leaves it as it was. A dump that turns out to hold no data at all
//! fails the restore before the restore client runs, so the original is
//! never touched and a new database is dropped again.

use shared::database::{DatabaseEngine, DatabaseRestore, DatabaseRestoreTarget, DumpFormat};
use tokio::io::{AsyncRead, AsyncReadExt as _};
use tracing::{info, warn};

use super::{
    CommandExec, SourceCandidate, commands::FormatMismatch, exec::ExecError, sql_script::SqlOnly,
    stdin::Stdin, target::DumpTarget,
};
use crate::host_policy::PolicyRefusal;

/// Why a restore failed.
#[derive(Debug, thiserror::Error)]
pub enum RestoreError {
    #[error(transparent)]
    Format(#[from] FormatMismatch),
    #[error(transparent)]
    Refused(#[from] PolicyRefusal),
    #[error("a {engine} server restores into its own dataset only, not into a new database")]
    NewDatabaseUnsupported { engine: DatabaseEngine },
    /// The dump stream ended before it yielded a single byte: the archive
    /// lists the dump, but borg extracted nothing for it, as when the dump
    /// was never read while the archive was created.
    #[error(
        "the archive holds no data for the dump {archive_path}: it is empty, so nothing was \
         restored"
    )]
    EmptyDump { archive_path: String },
    #[error("could not read the dump from the archive: {0}")]
    ReadDump(#[source] std::io::Error),
    #[error("could not create the database {database}: {error}")]
    Create {
        database: String,
        #[source]
        error: Box<ExecError>,
    },
    #[error("restoring the database {database} failed: {error}")]
    Restore {
        database: String,
        #[source]
        error: Box<ExecError>,
    },
}

/// How much of the dump is read to see that it is not empty.
const FIRST_READ_BYTES: usize = 64 * 1024;

/// Restores the dump `dump` yields into `restore`'s target database on
/// `candidate`'s server.
///
/// # Errors
///
/// Returns an error when the dump is empty or cannot be read, the new
/// database cannot be created or the restore fails. A new database the
/// restore created is dropped again first.
pub async fn restore_dump<E: CommandExec>(
    exec: &E,
    candidate: &SourceCandidate,
    restore: &DatabaseRestore,
    dump: &mut (dyn AsyncRead + Unpin + Send),
) -> Result<(), RestoreError> {
    let target = &candidate.target;
    let client = candidate.client();
    let command = client.restore(restore)?;
    if matches!(restore.target, DatabaseRestoreTarget::NewDatabase { .. })
        && !candidate.engine.restores_into_new_database()
    {
        return Err(RestoreError::NewDatabaseUnsupported {
            engine: candidate.engine,
        });
    }
    let created = match &restore.target {
        DatabaseRestoreTarget::NewDatabase { name } => {
            let name = client.new_database(restore, name);
            run(exec, target, client.create_database(&name), Stdin::Closed)
                .await
                .map_err(|error| RestoreError::Create {
                    database: name.clone(),
                    error: Box::new(error),
                })?;
            info!("Created the database {name} in {target} to restore into");
            Some(name)
        }
        DatabaseRestoreTarget::Original => None,
    };
    let mut sql;
    let dump: &mut (dyn AsyncRead + Unpin + Send) = if restore.format == DumpFormat::SqliteSql {
        sql = SqlOnly::new(dump);
        &mut sql
    } else {
        dump
    };
    // Reads the start of the dump before the restore client runs: an empty
    // one must never reach a client, which would take it for a dump of
    // nothing and report success, or, for `SQLite`, copy an empty scratch
    // file over the original.
    let head = match first_read(dump, restore).await {
        Ok(head) => head,
        Err(error) => {
            if let Some(name) = created {
                drop_created(exec, candidate, &name).await;
            }
            return Err(error);
        }
    };
    let mut dump = head.as_slice().chain(dump);
    // The database the restore writes: for `SQLite` the file a new one
    // became, not the name it was asked for.
    let database = created
        .clone()
        .unwrap_or_else(|| restore.target_database().to_owned());
    info!(
        "Restoring database {} of {} into {database} in {target}",
        restore.database, restore.source
    );
    let Err(error) = run(exec, target, command, Stdin::From(&mut dump)).await else {
        info!("Restored database {database} in {target}");
        return Ok(());
    };
    if let Some(name) = created {
        drop_created(exec, candidate, &name).await;
    }
    Err(RestoreError::Restore {
        database,
        error: Box::new(error),
    })
}

/// The first bytes `dump` yields, or why it has none.
async fn first_read(
    dump: &mut (dyn AsyncRead + Unpin + Send),
    restore: &DatabaseRestore,
) -> Result<Vec<u8>, RestoreError> {
    let mut head = vec![0; FIRST_READ_BYTES];
    let read = dump.read(&mut head).await.map_err(RestoreError::ReadDump)?;
    if read == 0 {
        return Err(RestoreError::EmptyDump {
            archive_path: restore.archive_path.clone(),
        });
    }
    head.truncate(read);
    Ok(head)
}

/// Drops the database `name` a failed restore created. Best effort: a
/// failure is logged, and the restore's own error is what gets reported.
async fn drop_created<E: CommandExec>(exec: &E, candidate: &SourceCandidate, name: &str) {
    let command = candidate.client().drop_database(name);
    match run(exec, &candidate.target, command, Stdin::Closed).await {
        Ok(()) => info!("Dropped the database {name} the failed restore had created"),
        Err(e) => warn!("could not drop the database {name} the failed restore had created: {e}"),
    }
}

/// Runs `command`, discarding what it writes to stdout.
async fn run<E: CommandExec>(
    exec: &E,
    target: &DumpTarget,
    command: Vec<String>,
    input: Stdin<'_>,
) -> Result<(), ExecError> {
    exec.run(target, command, input, &mut tokio::io::sink())
        .await
}

#[cfg(all(test, unix))]
mod tests {
    use shared::database::{DatabaseEngine, DatabaseRuntime, DatabaseSourceId};

    use super::{
        super::{
            HostExec, PodTarget, RuntimeClients,
            docker::ContainerTarget,
            fake::{FakeExec, Script},
            host_source,
        },
        *,
    };
    use crate::tests::host_postgres::HostPostgres;

    const DUMP: &[u8] = b"PGDMP custom dump";

    fn restoring(target: DatabaseRestoreTarget) -> DatabaseRestore {
        DatabaseRestore {
            source: DatabaseSourceId {
                runtime: DatabaseRuntime::Host,
                namespace: String::new(),
                name: "postgresql".to_owned(),
            },
            database: "shop".to_owned(),
            archive_path: "dumps/host/postgresql/shop.pgdump".to_owned(),
            format: DumpFormat::PgCustom,
            target,
        }
    }

    fn into_new() -> DatabaseRestore {
        restoring(DatabaseRestoreTarget::NewDatabase {
            name: "shop_restored".to_owned(),
        })
    }

    /// Restores [`DUMP`] as `restore` into the host's server, whose client
    /// programs `pg` stands in for.
    async fn restore_on_host(
        pg: &HostPostgres,
        restore: &DatabaseRestore,
    ) -> Result<(), RestoreError> {
        let runtimes = pg.runtimes();
        let clients = RuntimeClients {
            host: Some(HostExec),
            ..RuntimeClients::default()
        };
        let mut dump = DUMP;
        restore_dump(&clients, &host_source(&runtimes), restore, &mut dump).await
    }

    #[tokio::test]
    async fn a_dump_is_restored_into_a_new_database_created_for_it() {
        let pg = HostPostgres::install(&[]).await;

        restore_on_host(&pg, &into_new()).await.unwrap();

        assert_eq!(pg.programs().await, ["createdb", "pg_restore"]);
        let log = pg.log().await;
        assert!(log.contains("--port=5433 --username="), "{log}");
        assert!(
            log.contains("--maintenance-db=postgres shop_restored"),
            "{log}"
        );
        assert!(log.contains("--dbname=shop_restored"), "{log}");
        assert_eq!(pg.restored().await, DUMP);
    }

    #[tokio::test]
    async fn a_failed_restore_drops_the_database_it_created() {
        let pg = HostPostgres::install(&["pg_restore"]).await;

        let (result, logs) =
            crate::tests::logs::logs_while(restore_on_host(&pg, &into_new())).await;

        let err = result.unwrap_err();
        assert!(matches!(err, RestoreError::Restore { .. }));
        let message = err.to_string();
        assert!(
            message.starts_with("restoring the database shop_restored failed"),
            "{message}"
        );
        assert!(message.contains("pg_restore: error: it broke"), "{message}");
        assert_eq!(pg.programs().await, ["createdb", "pg_restore", "dropdb"]);
        assert!(
            logs.contains("Dropped the database shop_restored"),
            "{logs}"
        );
    }

    #[tokio::test]
    async fn a_database_that_cannot_be_dropped_again_is_logged() {
        let pg = HostPostgres::install(&["pg_restore", "dropdb"]).await;

        let (result, logs) =
            crate::tests::logs::logs_while(restore_on_host(&pg, &into_new())).await;

        assert!(matches!(result, Err(RestoreError::Restore { .. })));
        assert!(
            logs.contains("could not drop the database shop_restored"),
            "{logs}"
        );
    }

    #[tokio::test]
    async fn a_new_database_that_cannot_be_created_is_never_restored_into() {
        let pg = HostPostgres::install(&["createdb"]).await;

        let err = restore_on_host(&pg, &into_new()).await.unwrap_err();

        assert!(matches!(err, RestoreError::Create { .. }));
        let message = err.to_string();
        assert!(
            message.starts_with("could not create the database shop_restored"),
            "{message}"
        );
        assert!(message.contains("createdb: error: it broke"), "{message}");
        assert_eq!(pg.programs().await, ["createdb"]);
    }

    #[tokio::test]
    async fn a_failed_restore_over_the_original_drops_nothing() {
        let pg = HostPostgres::install(&["pg_restore"]).await;

        let err = restore_on_host(&pg, &restoring(DatabaseRestoreTarget::Original))
            .await
            .unwrap_err();

        assert!(err.to_string().contains("database shop failed"), "{err}");
        assert_eq!(pg.programs().await, ["pg_restore"]);
    }

    #[tokio::test]
    async fn an_engine_with_one_dataset_is_never_restored_into_a_new_database() {
        let exec = FakeExec::default();
        let candidate = SourceCandidate {
            id: DatabaseSourceId {
                runtime: DatabaseRuntime::Kubernetes,
                namespace: "apps".to_owned(),
                name: "cache".to_owned(),
            },
            kind: shared::database::DatabaseSourceKind::Container,
            engine: DatabaseEngine::Redis,
            target: DumpTarget::Pod(PodTarget {
                namespace: "apps".to_owned(),
                pod: "cache-1".to_owned(),
                container: "redis".to_owned(),
            }),
            user: String::new(),
            password_env: None,
            databases: None,
        };
        let restore = DatabaseRestore {
            database: "instance".to_owned(),
            format: DumpFormat::RedisRdb,
            ..into_new()
        };
        let mut dump: &[u8] = b"REDIS0011";

        let err = restore_dump(&exec, &candidate, &restore, &mut dump)
            .await
            .unwrap_err();

        assert!(matches!(err, RestoreError::NewDatabaseUnsupported { .. }));
        assert_eq!(
            err.to_string(),
            "a redis server restores into its own dataset only, not into a new database"
        );
        assert!(exec.calls.lock().unwrap().is_empty(), "nothing was run");
    }

    #[tokio::test]
    async fn a_sqlite_restore_names_the_file_it_writes() {
        let exec = FakeExec::default();
        exec.script("app-1", "/data/copy.db", Script::Output(Vec::new()));
        let candidate = SourceCandidate {
            id: DatabaseSourceId {
                runtime: DatabaseRuntime::Kubernetes,
                namespace: "apps".to_owned(),
                name: "app".to_owned(),
            },
            kind: shared::database::DatabaseSourceKind::Container,
            engine: DatabaseEngine::Sqlite,
            target: DumpTarget::Pod(PodTarget {
                namespace: "apps".to_owned(),
                pod: "app-1".to_owned(),
                container: "app".to_owned(),
            }),
            user: String::new(),
            password_env: None,
            databases: Some(vec!["/data/app.db".to_owned()]),
        };
        let restore = DatabaseRestore {
            database: "/data/app.db".to_owned(),
            format: DumpFormat::SqliteSql,
            target: DatabaseRestoreTarget::NewDatabase {
                name: "copy".to_owned(),
            },
            ..into_new()
        };
        let mut dump: &[u8] = b"CREATE TABLE t(v TEXT);";

        let (result, logs) =
            crate::tests::logs::logs_while(restore_dump(&exec, &candidate, &restore, &mut dump))
                .await;

        result.unwrap();
        assert!(logs.contains("into /data/copy.db in"), "{logs}");
        assert!(logs.contains("Restored database /data/copy.db"), "{logs}");
    }

    #[tokio::test]
    async fn a_restore_over_the_original_in_a_pod_reads_the_dump() {
        let exec = FakeExec::default();
        exec.script("pg-1", "--dbname=shop", Script::Output(Vec::new()));
        let candidate = SourceCandidate {
            id: DatabaseSourceId {
                runtime: DatabaseRuntime::Kubernetes,
                namespace: "apps".to_owned(),
                name: "pg".to_owned(),
            },
            kind: shared::database::DatabaseSourceKind::CnpgCluster,
            engine: DatabaseEngine::Postgresql,
            target: DumpTarget::Pod(PodTarget {
                namespace: "apps".to_owned(),
                pod: "pg-1".to_owned(),
                container: "postgres".to_owned(),
            }),
            user: "postgres".to_owned(),
            password_env: None,
            databases: None,
        };
        let mut dump = DUMP;

        restore_dump(
            &exec,
            &candidate,
            &restoring(DatabaseRestoreTarget::Original),
            &mut dump,
        )
        .await
        .unwrap();

        assert_eq!(*exec.inputs.lock().unwrap(), [DUMP.to_vec()]);
        let commands = exec.commands.lock().unwrap();
        let command = commands.first().unwrap();
        assert_eq!(command.first().map(String::as_str), Some("pg_restore"));
        assert!(command.contains(&"--clean".to_owned()));
    }

    /// A source of `engine` in a pod.
    fn pod_candidate(engine: DatabaseEngine) -> SourceCandidate {
        SourceCandidate {
            id: DatabaseSourceId {
                runtime: DatabaseRuntime::Kubernetes,
                namespace: "apps".to_owned(),
                name: "db".to_owned(),
            },
            kind: shared::database::DatabaseSourceKind::Container,
            engine,
            target: DumpTarget::Pod(PodTarget {
                namespace: "apps".to_owned(),
                pod: "db-1".to_owned(),
                container: "db".to_owned(),
            }),
            user: String::new(),
            password_env: None,
            databases: (engine == DatabaseEngine::Sqlite).then(|| vec!["/data/app.db".to_owned()]),
        }
    }

    /// `engine`'s dump, restored to `target` from an archive that holds no
    /// data for it.
    fn empty_restore(engine: DatabaseEngine, target: DatabaseRestoreTarget) -> DatabaseRestore {
        DatabaseRestore {
            database: if engine == DatabaseEngine::Sqlite {
                "/data/app.db".to_owned()
            } else {
                "shop".to_owned()
            },
            format: engine.dump_format(),
            target,
            ..into_new()
        }
    }

    const EMPTY_DUMP: &str = "the archive holds no data for the dump \
                              dumps/host/postgresql/shop.pgdump: it is empty, so nothing was \
                              restored";

    #[tokio::test]
    async fn an_empty_dump_never_reaches_the_original() {
        for engine in [
            DatabaseEngine::Postgresql,
            DatabaseEngine::Mysql,
            DatabaseEngine::Mariadb,
            DatabaseEngine::Mongodb,
            DatabaseEngine::Sqlite,
            DatabaseEngine::Redis,
            DatabaseEngine::Valkey,
            DatabaseEngine::Influxdb,
            DatabaseEngine::Influxdb1,
        ] {
            let exec = FakeExec::default();
            let restore = empty_restore(engine, DatabaseRestoreTarget::Original);
            let mut dump: &[u8] = b"";

            let err = restore_dump(&exec, &pod_candidate(engine), &restore, &mut dump)
                .await
                .unwrap_err();

            assert!(
                matches!(err, RestoreError::EmptyDump { .. }),
                "{engine}: {err}"
            );
            assert_eq!(err.to_string(), EMPTY_DUMP, "{engine}");
            assert!(
                exec.calls.lock().unwrap().is_empty(),
                "{engine}: no client ran, so the original is untouched"
            );
        }
    }

    #[tokio::test]
    async fn an_empty_dump_drops_the_new_database_again_unrestored() {
        for engine in [
            DatabaseEngine::Postgresql,
            DatabaseEngine::Mysql,
            DatabaseEngine::Mariadb,
            DatabaseEngine::Mongodb,
            DatabaseEngine::Sqlite,
            DatabaseEngine::Influxdb1,
        ] {
            let exec = FakeExec::default();
            let candidate = pod_candidate(engine);
            let restore = empty_restore(
                engine,
                DatabaseRestoreTarget::NewDatabase {
                    name: "copy".to_owned(),
                },
            );
            let client = candidate.client();
            let name = client.new_database(&restore, "copy");
            let lasts: Vec<String> = [client.create_database(&name), client.drop_database(&name)]
                .into_iter()
                .map(|command| command.last().unwrap().clone())
                .collect();
            for last in &lasts {
                exec.script("db-1", last, Script::Output(Vec::new()));
            }
            let keys: Vec<String> = lasts.iter().map(|last| format!("db-1 {last}")).collect();
            let mut dump: &[u8] = b"";

            let err = restore_dump(&exec, &candidate, &restore, &mut dump)
                .await
                .unwrap_err();

            assert_eq!(err.to_string(), EMPTY_DUMP, "{engine}");
            assert_eq!(*exec.calls.lock().unwrap(), keys, "{engine}");
            assert!(
                exec.inputs.lock().unwrap().is_empty(),
                "{engine}: the restore client never ran"
            );
        }
    }

    #[tokio::test]
    async fn a_dump_that_cannot_be_read_fails_the_restore_before_anything_runs() {
        struct Broken;
        impl AsyncRead for Broken {
            fn poll_read(
                self: std::pin::Pin<&mut Self>,
                _: &mut std::task::Context<'_>,
                _: &mut tokio::io::ReadBuf<'_>,
            ) -> std::task::Poll<std::io::Result<()>> {
                std::task::Poll::Ready(Err(std::io::Error::other(
                    "borg extract exited with code 2",
                )))
            }
        }
        let exec = FakeExec::default();

        let err = restore_dump(
            &exec,
            &pod_candidate(DatabaseEngine::Mysql),
            &DatabaseRestore {
                format: DumpFormat::MysqlSql,
                ..restoring(DatabaseRestoreTarget::Original)
            },
            &mut Broken,
        )
        .await
        .unwrap_err();

        assert!(matches!(err, RestoreError::ReadDump(_)), "{err}");
        assert_eq!(
            err.to_string(),
            "could not read the dump from the archive: borg extract exited with code 2"
        );
        assert!(exec.calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_dump_longer_than_its_first_read_reaches_the_client_whole() {
        let exec = FakeExec::default();
        exec.script("db-1", "--dbname=shop", Script::Output(Vec::new()));
        let long: Vec<u8> = (0..=u8::MAX)
            .cycle()
            .take(FIRST_READ_BYTES * 3 + 7)
            .collect();
        let mut dump = long.as_slice();

        restore_dump(
            &exec,
            &pod_candidate(DatabaseEngine::Postgresql),
            &restoring(DatabaseRestoreTarget::Original),
            &mut dump,
        )
        .await
        .unwrap();

        assert_eq!(*exec.inputs.lock().unwrap(), [long]);
    }

    #[tokio::test]
    async fn a_command_in_an_sqlite_dump_never_reaches_sqlite3() {
        let exec = FakeExec::default();
        let candidate = SourceCandidate {
            id: DatabaseSourceId {
                runtime: DatabaseRuntime::Docker,
                namespace: String::new(),
                name: "app".to_owned(),
            },
            kind: shared::database::DatabaseSourceKind::Container,
            engine: DatabaseEngine::Sqlite,
            target: DumpTarget::Container(ContainerTarget {
                id: "c1".to_owned(),
                name: "app".to_owned(),
            }),
            user: String::new(),
            password_env: None,
            databases: Some(vec!["/data/app.db".to_owned()]),
        };
        let restore = DatabaseRestore {
            database: "/data/app.db".to_owned(),
            format: DumpFormat::SqliteSql,
            ..restoring(DatabaseRestoreTarget::Original)
        };
        let mut dump: &[u8] = b".shell touch /tmp/owned\n";

        let error = restore_dump(&exec, &candidate, &restore, &mut dump)
            .await
            .unwrap_err();

        assert!(matches!(error, RestoreError::ReadDump(_)));
        assert!(
            error.to_string().contains("a command for the sqlite3"),
            "{error}"
        );
    }
}
