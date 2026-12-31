// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! What becomes of a file whose data a real repository lost in everything
//! that restores: the test, a file restore and a database restore. `borg
//! check --repair` filled the gap with zeros, so the file still has its size.

use shared::database::{
    DatabaseRestore, DatabaseRestoreTarget, DatabaseRuntime, DatabaseSourceId, DumpFormat,
};

use super::*;
use crate::{
    executor::{
        RestoreTaskParams,
        archives::run_restore_task,
        database_restore::{DatabaseRestoreTaskParams, run_database_restore_task},
    },
    host_policy::DatabaseRules,
    tests::host_postgres::HostPostgres,
};

/// A repository whose large file is damaged, and that was repaired since.
struct Damaged {
    host: Host,
    repo: Repo,
    small: String,
    large: String,
}

/// What a restore ended with.
#[derive(Debug)]
struct Restored {
    success: bool,
    files: u64,
    error: String,
}

impl Damaged {
    async fn create() -> Self {
        let host = Host::new().await;
        let repo = Repo::create(&host).await;
        repo.corrupt_a_chunk().await;
        let sure = [(
            "BORG_CHECK_I_KNOW_WHAT_I_AM_DOING".to_owned(),
            "YES".to_owned(),
        )];
        let repair = repo.borg.run(&["check", "--repair"], &sure).await.unwrap();
        assert!(repair.status.success(), "{repair:?}");
        let paths: Vec<String> = repo.files.iter().map(|file| file.path.clone()).collect();
        let [small, large] = paths.try_into().unwrap();
        Self {
            host,
            repo,
            small,
            large,
        }
    }

    fn destination(&self) -> PathBuf {
        self.host.root.join("restored")
    }

    fn ctx<'a>(&'a self, outbound_tx: &'a mpsc::Sender<AgentToServer>) -> FreeTaskContext<'a> {
        FreeTaskContext {
            hostname: "web-01",
            server: &self.host.server,
            outbound_tx,
        }
    }

    async fn restore(&self, paths: &[&str]) -> Restored {
        let (outbound_tx, mut outbound_rx) = mpsc::channel(4);
        run_restore_task(
            RestoreTaskParams {
                rules: RestoreRules::Anywhere,
                repo_id: RepoId(1),
                target: BackupTarget::default(),
                archive_name: "monday".to_owned(),
                paths: paths.iter().map(|&path| path.to_owned()).collect(),
                target_path: self.destination().display().to_string(),
                request_id: "req-1".to_owned(),
            },
            self.ctx(&outbound_tx),
            &self.repo.borg,
        )
        .await;
        restored(outbound_rx.recv().await)
    }

    /// Restores the file at `path` as if it were a dump of a database.
    async fn restore_database(&self, pg: &HostPostgres, path: &str) -> Restored {
        let (outbound_tx, mut outbound_rx) = mpsc::channel(4);
        Box::pin(run_database_restore_task(
            DatabaseRestoreTaskParams {
                repo_id: RepoId(1),
                target: BackupTarget::default(),
                archive_name: "monday".to_owned(),
                restore: DatabaseRestore {
                    source: DatabaseSourceId {
                        runtime: DatabaseRuntime::Host,
                        namespace: String::new(),
                        name: "postgresql".to_owned(),
                    },
                    database: "orders".to_owned(),
                    archive_path: path.to_owned(),
                    format: DumpFormat::PgCustom,
                    target: DatabaseRestoreTarget::Original,
                },
                runtimes: pg.runtimes(),
                request_id: "req-1".to_owned(),
                rules: DatabaseRules::Any,
            },
            self.ctx(&outbound_tx),
            &self.repo.borg,
        ))
        .await;
        restored(outbound_rx.recv().await)
    }
}

fn restored(answer: Option<AgentToServer>) -> Restored {
    match answer {
        Some(AgentToServer::RestoreCompleted {
            success,
            files_restored,
            error_message,
            ..
        }) => Restored {
            success,
            files: files_restored,
            error: error_message.unwrap_or_default(),
        },
        other => panic!("expected a finished restore, got {other:?}"),
    }
}

#[tokio::test]
async fn a_damaged_file_fails_the_test_and_is_named() {
    let damaged = Damaged::create().await;
    let request = request(damaged.repo.files.clone());

    let report = damaged
        .host
        .report(damaged.host.job(request), &damaged.repo.borg)
        .await;

    assert_eq!(report.files_verified, 1);
    let failure = report.failure.unwrap();
    assert!(
        failure.starts_with(&format!(
            "{} has parts borg check could not repair",
            damaged.large
        )),
        "{failure}"
    );
    assert!(!failure.contains(&damaged.small), "{failure}");
}

#[tokio::test]
async fn a_restore_with_a_damaged_file_is_incomplete_but_brings_back_the_rest() {
    let damaged = Damaged::create().await;

    for paths in [&[][..], &[damaged.small.as_str(), &damaged.large]] {
        let restored = damaged.restore(paths).await;

        assert!(!restored.success);
        assert_eq!(restored.files, 1);
        assert_eq!(
            restored.error,
            format!(
                "the restore is incomplete: borg could not read 1 of the files, they are damaged \
                 in the archive and their restored copies lack data: {}\nFiles restored whole: 1",
                damaged.large
            )
        );
        let small = tokio::fs::read_to_string(damaged.destination().join(&damaged.small)).await;
        assert_eq!(small.unwrap(), "hello\n");
    }

    let restored = damaged.restore(&[&damaged.small]).await;
    assert!(restored.success, "{restored:?}");
    assert_eq!(restored.files, 1);
}

#[tokio::test]
async fn a_path_the_archive_does_not_hold_is_not_restored() {
    let damaged = Damaged::create().await;

    let restored = damaged.restore(&[&damaged.small, "etc/gone"]).await;

    assert!(!restored.success);
    assert_eq!(restored.files, 1);
    assert_eq!(
        restored.error,
        "the restore is incomplete: not restored at all: etc/gone (not in the archive)\nFiles \
         restored whole: 1"
    );
}

#[tokio::test]
async fn a_damaged_dump_never_reaches_the_database() {
    let damaged = Damaged::create().await;
    let pg = HostPostgres::install(&[]).await;

    let refused = damaged.restore_database(&pg, &damaged.large).await;

    assert!(!refused.success);
    assert_eq!(refused.files, 0);
    assert_eq!(
        refused.error,
        format!(
            "borg cannot read all of the dump {}, it is damaged in the archive, so nothing was \
             restored",
            damaged.large
        )
    );
    assert_eq!(pg.programs().await, [] as [String; 0]);

    // Another dump of the same archive is not affected.
    let restored = damaged.restore_database(&pg, &damaged.small).await;
    assert!(restored.success, "{restored:?}");
    assert_eq!(pg.restored().await, b"hello\n");
}
