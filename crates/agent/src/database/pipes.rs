// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Named pipes that carry database dumps into `borg create`.
//!
//! borg opens the pipes one at a time, in whatever order it walks the
//! directory, so every pipe gets a writer that waits for borg to open it and
//! only then starts its dump. A dump that fails keeps its pipe open while borg
//! is stopped: closing it would hand borg an end of file, and borg would
//! commit the truncated dump.

use std::{
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    time::Duration,
};

use futures_util::{Stream, StreamExt as _, stream::FuturesUnordered};
use nix::{fcntl::OFlag, sys::stat::Mode};
use shared::database::MANIFEST_FILE_NAME;
use tokio::sync::watch;

use super::{
    CommandExec, DumpFailure, DumpJob, DumpMonitor, ExecError, Stdin, StreamOutcome, manifest,
    progress::RunningDump,
};

/// How often writers that still wait for borg are woken once it is gone.
const RELEASE_EVERY: Duration = Duration::from_millis(100);

/// The dump pipes of one backup, below one schedule's dump directory.
#[derive(Debug)]
pub(super) struct DumpPipes {
    pipes: Vec<(DumpJob, PathBuf)>,
}

enum Fed {
    Dumped,
    Unread(String),
}

impl Fed {
    fn unread(self) -> Option<String> {
        match self {
            Self::Unread(path) => Some(path),
            Self::Dumped => None,
        }
    }
}

/// A failed dump, with its pipe still open so borg never sees the dump end.
type HeldFailure = Box<(DumpFailure, Option<tokio::fs::File>)>;

impl DumpPipes {
    /// Creates `dir` afresh with the manifest and one pipe per job. Anything
    /// already there is left over from an earlier run and removed first.
    ///
    /// # Errors
    ///
    /// Returns an error when the directory, the manifest or a pipe cannot be
    /// created.
    pub async fn create(dir: PathBuf, jobs: Vec<DumpJob>) -> std::io::Result<Self> {
        match tokio::fs::remove_dir_all(&dir).await {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
            Ok(()) | Err(_) => {}
        }
        create_private_dir(&dir).await?;
        let manifest =
            serde_json::to_vec_pretty(&manifest(&jobs)).map_err(std::io::Error::other)?;
        tokio::fs::write(dir.join(MANIFEST_FILE_NAME), manifest).await?;

        let mut pipes = Vec::with_capacity(jobs.len());
        for job in jobs {
            let path = dir.join(&job.entry.path);
            // Every entry lies below `dir`, so it always has a parent.
            create_private_dir(path.parent().unwrap_or(&dir)).await?;
            let fifo = path.clone();
            tokio::task::spawn_blocking(move || {
                nix::unistd::mkfifo(&fifo, Mode::S_IRUSR | Mode::S_IWUSR)
            })
            .await
            .map_err(std::io::Error::other)?
            .map_err(std::io::Error::from)?;
            pipes.push((job, path));
        }
        Ok(Self { pipes })
    }

    /// [`Self::stream_watched`] with nobody told about the dumps.
    #[cfg(test)]
    async fn stream<E: CommandExec, F: Future>(
        &self,
        exec: &E,
        borg: F,
        hold: Duration,
    ) -> Result<StreamOutcome<F::Output>, Box<DumpFailure>> {
        self.stream_watched(exec, &DumpMonitor::default(), borg, hold)
            .await
    }

    /// Runs `borg` while feeding every pipe from its dump, each watched by
    /// `monitor`.
    ///
    /// When a dump fails, `borg` is dropped while the failed dump's pipe is
    /// still open, which stops borg through its graceful termination, and the
    /// pipe is only closed `hold` later, once borg is gone.
    ///
    /// # Errors
    ///
    /// Returns the first dump that failed. borg was stopped before it could
    /// commit the archive.
    pub async fn stream_watched<E, F>(
        &self,
        exec: &E,
        monitor: &DumpMonitor,
        borg: F,
        hold: Duration,
    ) -> Result<StreamOutcome<F::Output>, Box<DumpFailure>>
    where
        E: CommandExec,
        F: Future,
    {
        let (done_tx, done_rx) = watch::channel(false);
        let mut feeders: FuturesUnordered<_> = self
            .pipes
            .iter()
            .map(|(job, path)| feed(exec, job, path, done_rx.clone(), monitor))
            .collect();
        let mut borg = Box::pin(borg);
        let mut settled = Vec::new();

        let first = loop {
            tokio::select! {
                result = &mut borg => break Ok(result),
                Some(fed) = feeders.next() => match fed {
                    Ok(fed) => settled.push(fed),
                    Err(failure) => break Err(failure),
                },
            }
        };

        match first {
            Ok(result) => {
                let _ = done_tx.send(true);
                while let Some(fed) = self.next_released(&mut feeders).await {
                    match fed {
                        Ok(fed) => settled.push(fed),
                        // borg is done, so the archive is decided either way;
                        // a dump that broke off after it ended changes nothing.
                        Err(held) => tracing::warn!("{}", held.0),
                    }
                }
                Ok(StreamOutcome {
                    borg: result,
                    unread: settled.into_iter().filter_map(Fed::unread).collect(),
                })
            }
            Err(held) => {
                let (failure, held_pipe) = *held;
                tracing::error!("{failure}; stopping borg before it commits the archive");
                drop(borg);
                let _ = done_tx.send(true);
                tokio::time::sleep(hold).await;
                drop(held_pipe);
                // The run fails on the first failure; any later one is still
                // logged, the way the successful branch above logs it.
                while let Some(fed) = self.next_released(&mut feeders).await {
                    if let Err(later) = fed {
                        tracing::warn!("{}", later.0);
                    }
                }
                Err(Box::new(failure))
            }
        }
    }

    /// The next of `feeders` to end once borg is gone, waking the ones that
    /// still wait for it. A writer that had not reached its pipe yet misses
    /// that, so it is repeated until one ends.
    async fn next_released<S: Stream + Unpin>(&self, feeders: &mut S) -> Option<S::Item> {
        loop {
            self.release_waiting_writers().await;
            if let Ok(next) = tokio::time::timeout(RELEASE_EVERY, feeders.next()).await {
                return next;
            }
        }
    }

    /// Opens, and at once closes, the read end of every pipe, so a writer
    /// still waiting for borg wakes up, sees the backup is over and leaves.
    /// A pipe that cannot be opened has no writer waiting on it.
    async fn release_waiting_writers(&self) {
        for (_, path) in &self.pipes {
            drop(
                tokio::fs::OpenOptions::new()
                    .read(true)
                    .custom_flags(OFlag::O_NONBLOCK.bits())
                    .open(path)
                    .await,
            );
        }
    }
}

/// Waits for borg to open `path`, then streams `job`'s dump into it until it
/// ends, or `monitor` finds it stuck.
async fn feed<E: CommandExec>(
    exec: &E,
    job: &DumpJob,
    path: &Path,
    done: watch::Receiver<bool>,
    monitor: &DumpMonitor,
) -> Result<Fed, HeldFailure> {
    let failure = |error: ExecError| DumpFailure {
        source: job.entry.source.to_string(),
        database: job.entry.database.clone(),
        error,
    };
    let mut pipe = tokio::fs::OpenOptions::new()
        .write(true)
        .open(path)
        .await
        .map_err(|e| Box::new((failure(ExecError::Io(e)), None)))?;
    if *done.borrow() {
        return Ok(Fed::Unread(job.entry.path.clone()));
    }
    tracing::info!(
        "Dumping database {} of {} into the archive",
        job.entry.database,
        job.entry.source
    );
    let dump = RunningDump::start(monitor, &job.entry);
    let result = {
        let mut out = dump.metered(&mut pipe);
        tokio::select! {
            result = exec.run(&job.target, job.command(), Stdin::Closed, &mut out) => result,
            stuck = dump.overdue() => Err(stuck),
        }
    };
    dump.finish(&result);
    match result {
        Ok(()) => Ok(Fed::Dumped),
        Err(e) => Err(Box::new((failure(e), Some(pipe)))),
    }
}

async fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    tokio::fs::create_dir_all(dir).await?;
    tokio::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).await
}

#[cfg(test)]
mod tests {
    use shared::database::{DatabaseManifest, DumpPhase};
    use tokio::io::AsyncReadExt as _;

    use super::{
        super::fake::{FakeExec, Script, pg_job as job},
        *,
    };

    const HOLD: Duration = Duration::from_millis(50);

    /// Reads `paths` the way borg would: one after another, each to its end.
    async fn read_like_borg(paths: Vec<PathBuf>) -> Vec<Vec<u8>> {
        let mut contents = Vec::new();
        for path in paths {
            let mut file = tokio::fs::File::open(&path).await.unwrap();
            let mut buf = Vec::new();
            file.read_to_end(&mut buf).await.unwrap();
            contents.push(buf);
        }
        contents
    }

    #[tokio::test]
    async fn every_dump_reaches_borg_and_the_manifest_lists_them() {
        let root = tempfile::tempdir().unwrap();
        let exec = FakeExec::default();
        exec.script("pg-1", "--dbname=app", Script::Output(b"app dump".to_vec()));
        exec.script(
            "pg-1",
            "--dbname=shop",
            Script::Output(b"shop dump".to_vec()),
        );
        let dir = root.path().join("schedule-1");
        let pipes = DumpPipes::create(dir.clone(), vec![job("app"), job("shop")])
            .await
            .unwrap();
        assert_eq!(pipes.pipes.len(), 2);

        let manifest: DatabaseManifest =
            serde_json::from_slice(&tokio::fs::read(dir.join(MANIFEST_FILE_NAME)).await.unwrap())
                .unwrap();
        assert_eq!(manifest.dumps.len(), 2);

        // borg walks the directory in its own order, not the job order.
        let borg = read_like_borg(vec![
            dir.join("apps/pg/shop.pgdump"),
            dir.join("apps/pg/app.pgdump"),
        ]);
        let outcome = pipes.stream(&exec, borg, HOLD).await.unwrap();
        assert_eq!(outcome.borg, [b"shop dump".to_vec(), b"app dump".to_vec()]);
        assert_eq!(outcome.unread.len(), 0);
    }

    #[tokio::test]
    async fn a_dump_borg_never_opens_is_reported_and_never_runs() {
        let root = tempfile::tempdir().unwrap();
        let exec = FakeExec::default();
        exec.script("pg-1", "--dbname=app", Script::Output(b"app".to_vec()));
        let dir = root.path().join("s");
        let pipes = DumpPipes::create(dir.clone(), vec![job("app"), job("excluded")])
            .await
            .unwrap();
        let borg = read_like_borg(vec![dir.join("apps/pg/app.pgdump")]);
        let outcome = pipes.stream(&exec, borg, HOLD).await.unwrap();
        assert_eq!(outcome.unread, ["apps/pg/excluded.pgdump"]);
        assert_eq!(*exec.calls.lock().unwrap(), ["pg-1 --dbname=app"]);
    }

    #[tokio::test]
    async fn a_failed_dump_stops_borg_before_it_sees_the_end() {
        let root = tempfile::tempdir().unwrap();
        let exec = FakeExec::default();
        exec.script(
            "pg-1",
            "--dbname=app",
            Script::FailAfter(b"half a dump".to_vec()),
        );
        let dir = root.path().join("s");
        let pipes = DumpPipes::create(dir.clone(), vec![job("app"), job("other")])
            .await
            .unwrap();
        // borg reads the pipe to its end and would then commit; an error
        // back means it was stopped before it ever saw that end.
        let borg = read_like_borg(vec![dir.join("apps/pg/app.pgdump")]);
        let failure = pipes.stream(&exec, borg, HOLD).await.unwrap_err();
        assert_eq!(failure.database, "app");
        assert_eq!(failure.source, "apps/pg");
        assert!(failure.to_string().contains("exit status 1"));
        // The other dump never started.
        assert_eq!(*exec.calls.lock().unwrap(), ["pg-1 --dbname=app"]);
    }

    fn seconds(secs: f64) -> Duration {
        Duration::from_secs_f64(secs)
    }

    /// Streams the dump `script` of database app into a borg that reads it to
    /// its end, watched with the limits `sending` and `reading`. Returns how
    /// that went, and every report on the dump.
    async fn stream_reported<F: Future>(
        script: Script,
        sending: Duration,
        borg_reads: impl FnOnce(PathBuf) -> F,
        reading: Duration,
    ) -> (
        Option<Box<DumpFailure>>,
        Vec<shared::database::DumpProgress>,
    ) {
        let root = tempfile::tempdir().unwrap();
        let exec = FakeExec::default();
        exec.script("pg-1", "--dbname=app", script);
        let dir = root.path().join("s");
        let pipes = DumpPipes::create(dir.clone(), vec![job("app")])
            .await
            .unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let report: super::super::ReportDump = Box::new(move |dump| tx.send(dump).unwrap());
        let monitor = DumpMonitor::new(sending, reading, Some(report));
        let borg = borg_reads(dir.join("apps/pg/app.pgdump"));

        let failure = pipes
            .stream_watched(&exec, &monitor, borg, HOLD)
            .await
            .err();

        assert_eq!(*monitor.running().borrow(), 0, "no dump runs any more");
        let reports = std::iter::from_fn(|| rx.try_recv().ok()).collect();
        (failure, reports)
    }

    fn phases(reports: &[shared::database::DumpProgress]) -> Vec<(DumpPhase, u64)> {
        reports
            .iter()
            .map(|report| (report.phase, report.bytes))
            .collect()
    }

    async fn read_to_end(pipe: PathBuf) {
        read_like_borg(vec![pipe]).await;
    }

    #[tokio::test]
    async fn a_dump_reports_its_start_its_first_byte_and_its_end() {
        let script = Script::Paced(vec![
            (seconds(0.1), b"first ".to_vec()),
            (seconds(0.0), b"second".to_vec()),
        ]);
        let (failure, reports) =
            stream_reported(script, seconds(60.0), read_to_end, seconds(60.0)).await;
        assert!(failure.is_none());
        assert_eq!(
            phases(&reports),
            [
                (DumpPhase::Preparing, 0),
                (DumpPhase::Sending, 6),
                (DumpPhase::Finished, 12),
            ]
        );
        assert!(reports.iter().all(|report| report.database == "app"));
    }

    #[tokio::test]
    async fn a_dump_that_sends_nothing_past_its_limit_is_stopped_and_named() {
        let script = Script::Paced(vec![(seconds(600.0), b"too late".to_vec())]);
        let (failure, reports) =
            stream_reported(script, seconds(1.0), read_to_end, seconds(60.0)).await;
        assert_eq!(
            failure.unwrap().to_string(),
            "dumping database app of apps/pg failed: it sent no data for 1 seconds and was \
             stopped; raise the stalled dump limit on the System page if it only needs longer to \
             prepare"
        );
        assert_eq!(phases(&reports).last(), Some(&(DumpPhase::Failed, 0)));
    }

    /// A writer that reaches its pipe only after borg is gone is let go too.
    #[tokio::test]
    async fn a_writer_that_comes_late_is_released() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("s");
        let pipes = DumpPipes::create(dir.clone(), vec![job("app")])
            .await
            .unwrap();
        let mut late = FuturesUnordered::from_iter([async {
            tokio::time::sleep(RELEASE_EVERY.saturating_mul(2)).await;
            let pipe = dir.join("apps/pg/app.pgdump");
            tokio::fs::OpenOptions::new().write(true).open(pipe).await
        }]);

        let released = pipes.next_released(&mut late).await;

        assert!(released.unwrap().is_ok());
    }

    /// borg hangs, for example on a repository that no longer answers, while
    /// the dump has data for it. That is timed like any borg that hangs.
    #[tokio::test]
    async fn a_dump_borg_stops_reading_ends_after_borgs_limit() {
        let script = Script::Paced(vec![(seconds(0.0), vec![b'x'; 1 << 20])]);
        let opens_only = |pipe| {
            futures_util::future::join(tokio::fs::File::open(pipe), std::future::pending::<()>())
        };
        let (failure, _) = stream_reported(script, seconds(600.0), opens_only, seconds(1.0)).await;
        let message = failure.unwrap().to_string();
        assert!(
            message.starts_with(
                "dumping database app of apps/pg failed: borg read none of its data for 1 seconds"
            ),
            "{message}"
        );
    }

    #[tokio::test]
    async fn a_second_failed_dump_is_logged_after_the_first_fails_the_run() {
        let root = tempfile::tempdir().unwrap();
        let exec = FakeExec::default();
        // Far more than a pipe holds, so each dump waits on borg to read it.
        let big = vec![b'x'; 1 << 20];
        exec.script("pg-1", "--dbname=app", Script::FailAfter(big.clone()));
        exec.script("pg-1", "--dbname=shop", Script::FailAfter(big));
        let dir = root.path().join("s");
        let pipes = DumpPipes::create(dir.clone(), vec![job("app"), job("shop")])
            .await
            .unwrap();
        let (app, shop) = (
            dir.join("apps/pg/app.pgdump"),
            dir.join("apps/pg/shop.pgdump"),
        );
        // borg opens both pipes, so both dumps start, but reads only app's:
        // app fails first, and shop breaks off once borg is stopped. borg never
        // reaches the end of app's dump, which its failure holds open.
        let borg =
            futures_util::future::join(read_like_borg(vec![app]), tokio::fs::File::open(shop));
        let (result, logs) = crate::tests::logs::logs_while(pipes.stream(&exec, borg, HOLD)).await;
        assert_eq!(result.unwrap_err().database, "app");
        assert!(
            logs.contains("dumping database shop of apps/pg failed"),
            "{logs}"
        );
    }

    #[tokio::test]
    async fn a_dump_directory_that_cannot_be_cleared_is_an_error() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("file");
        tokio::fs::write(&file, b"not a directory").await.unwrap();
        assert!(
            DumpPipes::create(file.join("s"), vec![job("app")])
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn a_dump_cut_off_by_borg_ending_early_is_only_logged() {
        let root = tempfile::tempdir().unwrap();
        let exec = FakeExec::default();
        // Far more than a pipe holds, so writing it outlasts the reader.
        exec.script("pg-1", "--dbname=app", Script::Output(vec![b'x'; 1 << 20]));
        let dir = root.path().join("s");
        let pipes = DumpPipes::create(dir.clone(), vec![job("app")])
            .await
            .unwrap();
        let path = dir.join("apps/pg/app.pgdump");
        // borg opens the pipe, reads a little and gives up.
        let borg = async move {
            let mut file = tokio::fs::File::open(&path).await.unwrap();
            let mut first = [0u8; 16];
            file.read_exact(&mut first).await.unwrap();
        };
        let (outcome, logs) = crate::tests::logs::logs_while(pipes.stream(&exec, borg, HOLD)).await;
        assert!(outcome.is_ok(), "borg's own result decides the backup");
        assert!(
            logs.contains("dumping database app of apps/pg failed"),
            "{logs}"
        );
    }

    #[tokio::test]
    async fn leftovers_from_an_earlier_run_are_replaced() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("s");
        tokio::fs::create_dir_all(dir.join("stale")).await.unwrap();
        let pipes = DumpPipes::create(dir.clone(), vec![job("app")])
            .await
            .unwrap();
        assert_eq!(pipes.pipes.len(), 1);
        assert!(tokio::fs::metadata(dir.join("stale")).await.is_err());
        let mode = tokio::fs::metadata(&dir)
            .await
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o700);
        let fifo = tokio::fs::metadata(dir.join("apps/pg/app.pgdump"))
            .await
            .unwrap();
        assert!(std::os::unix::fs::FileTypeExt::is_fifo(&fifo.file_type()));
    }

    #[tokio::test]
    async fn a_backup_without_dumps_just_runs_borg() {
        let root = tempfile::tempdir().unwrap();
        let pipes = DumpPipes::create(root.path().join("s"), Vec::new())
            .await
            .unwrap();
        assert_eq!(pipes.pipes.len(), 0);
        let outcome = pipes
            .stream(&FakeExec::default(), async { 7 }, HOLD)
            .await
            .unwrap();
        assert_eq!(outcome.borg, 7);
    }
}
