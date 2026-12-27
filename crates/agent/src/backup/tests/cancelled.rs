// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! What a cancelled backup leaves to be done: the checkpoint archive borg
//! wrote may hold a truncated database dump.

use std::{os::unix::fs::PermissionsExt as _, sync::Arc};

use shared::borg::RepoHold;
use tokio::sync::Semaphore;

use super::*;
use crate::{
    backup::checkpoint::CheckpointCleanup,
    database::{
        PreparedDumps,
        fake::{FakeExec, Script, pg_job},
    },
    executor::setup_ssh_forward,
};

/// A cancelled run's directory, with a borg that logs what it does to `log`.
struct Cancelled {
    dir: tempfile::TempDir,
    engine: BackupEngine,
    target: BackupTarget,
}

impl Cancelled {
    /// `create` reads the start of `read` and goes on until SIGTERM, on which
    /// it takes a moment to exit. `delete` logs whether it can log in.
    async fn new(read: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let borg = dir.path().join("borg");
        let script = format!(
            "#!/bin/bash\ncd '{}'\nlog() {{ echo \"$*\" >> log; }}\ncase $1 in\n  create)\n    \
             trap 'sleep 0.3; log stopped; exit 143' TERM\n    exec 3< {read}\n    read -r -n 1 \
             -u 3 _\n    log reading\n    while :; do sleep 0.05; done;;\n  *)\n    [ -S \
             \"$SSH_AUTH_SOCK\" ] && key=key || key='no key'\n    log \"$key\" \"$@\";;\nesac\n",
            dir.path().display()
        );
        tokio::fs::write(&borg, script).await.unwrap();
        tokio::fs::set_permissions(&borg, std::fs::Permissions::from_mode(0o755))
            .await
            .unwrap();
        let source = dir.path().join("source");
        tokio::fs::create_dir(&source).await.unwrap();
        tokio::fs::write(source.join("file"), "data").await.unwrap();
        let mut target = BackupTarget {
            backup_sources: vec![source.display().to_string()],
            ..test_target()
        };
        let server = crate::endpoint::test_support::endpoint("ws://127.0.0.1:9");
        let transport = setup_ssh_forward(&mut target, "test-host", &server).await;
        target.transport = Some(Arc::new(transport));
        Self {
            engine: BackupEngine::with_config(borg, Vec::new()),
            dir,
            target,
        }
    }

    /// The dumps of one database, larger than its pipe holds.
    async fn dumps(&self) -> PreparedDumps<FakeExec> {
        let exec = FakeExec::default();
        exec.script("pg-1", "--dbname=app", Script::Output(vec![b'x'; 1 << 20]));
        PreparedDumps::create(exec, self.dir.path().join("dumps"), vec![pg_job("app")])
            .await
            .unwrap()
    }

    /// Runs the backup in a repository queue of its own, cancels it while
    /// borg reads, and returns what borg had logged once the queue opened.
    async fn cancel(self, dumps: Option<PreparedDumps<FakeExec>>) -> Vec<String> {
        let queue = Arc::new(Semaphore::new(1));
        let permit = Arc::clone(&queue).acquire_owned().await.unwrap();
        let log = self.dir.path().join("log");
        let (engine, target) = (self.engine, self.target);
        let run = tokio::spawn(RepoHold::new(permit).scope(async move {
            engine
                .run_backup_with_dumps(&target, None, None, dumps.as_ref())
                .await
        }));
        let reading = async {
            while !tokio::fs::try_exists(&log).await.unwrap() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(30), reading)
            .await
            .expect("borg starts reading");
        run.abort();
        assert!(run.await.unwrap_err().is_cancelled());

        let next = tokio::time::timeout(Duration::from_secs(30), queue.acquire()).await;
        let _permit = next.expect("the queue opens again").unwrap();
        let log = tokio::fs::read_to_string(&log).await.unwrap();
        log.lines().map(str::to_owned).collect()
    }
}

/// The checkpoint goes once borg has exited, with the SSH key the cancelled
/// run had, and before anything else gets to use the repository.
#[tokio::test]
async fn a_cancelled_dump_leaves_no_checkpoint() {
    let run = Cancelled::new("dumps/apps/pg/app.pgdump").await;
    let dumps = run.dumps().await;

    let log = run.cancel(Some(dumps)).await;

    let [reading, stopped, delete] = log.as_slice() else {
        panic!("one delete, after borg stopped: {log:?}");
    };
    assert_eq!([reading, stopped], ["reading", "stopped"]);
    assert!(
        delete.starts_with("key delete --lock-wait 600 ::test-host-"),
        "{delete}"
    );
    assert!(delete.ends_with(".checkpoint"), "{delete}");
}

/// Without a dump no file in the checkpoint was cut short by the cancel, and
/// the next run gains from the data it holds.
#[tokio::test]
async fn a_cancelled_run_without_dumps_keeps_its_checkpoint() {
    let run = Cancelled::new("source/file").await;

    assert_eq!(run.cancel(None).await, ["reading", "stopped"]);
}

#[tokio::test]
async fn a_cleanup_outside_a_repository_queue_still_runs() {
    let run = Cancelled::new("source/file").await;
    let (cleanup, hold) = CheckpointCleanup::new(&run.engine, &run.target, "a-1", true);
    drop(cleanup);
    drop(hold);

    let registry = run.engine.task_registry();
    assert_eq!(registry.shutdown(Duration::from_secs(30)).await, 0);

    let log = std::fs::read_to_string(run.dir.path().join("log")).unwrap();
    assert_eq!(log, "key delete --lock-wait 600 ::a-1.checkpoint\n");
}

/// Dropped with the runtime when the agent exits, there is nothing left to
/// run the cleanup on.
#[test]
fn a_cleanup_dropped_without_a_runtime_does_nothing() {
    let (engine, _log) = engine_with_mock_log();
    let target = test_target();
    let (cleanup, _hold) = CheckpointCleanup::new(&engine, &target, "a-1", true);

    drop(cleanup);

    assert_eq!(engine.task_registry().pending_count(), 0);
}

/// A cancel drops the run where it stands, so its canary goes with it.
#[tokio::test]
async fn a_cancelled_run_leaves_no_canary_in_the_source() {
    let Cancelled {
        dir,
        engine,
        target,
    } = Cancelled::new("source/file").await;
    let (source, log) = (dir.path().join("source"), dir.path().join("log"));
    let registry = engine.task_registry().clone();
    let run = tokio::spawn(async move {
        let mut canary = RunCanary::new(engine.task_registry().clone());
        engine
            .run_backup_with_dumps::<crate::database::RuntimeClients>(
                &target,
                Some(&mut canary),
                None,
                None,
            )
            .await
    });
    let canary_is_there = || {
        let mut names = std::fs::read_dir(&source).unwrap();
        names.any(|entry| entry.unwrap().file_name() != "file")
    };
    let reading = async {
        while !tokio::fs::try_exists(&log).await.unwrap() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(30), reading)
        .await
        .expect("borg starts reading");
    assert!(canary_is_there());

    run.abort();
    assert!(run.await.unwrap_err().is_cancelled());

    assert_eq!(registry.shutdown(Duration::from_secs(30)).await, 0);
    assert!(!canary_is_there());
}
