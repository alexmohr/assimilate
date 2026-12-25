// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Watches the database dumps a backup streams into its archive: reports
//! where each one is to the server, stops one that no longer moves, and tells
//! the watchdog over borg when a dump runs.
//!
//! While borg reads a dump's pipe it reports no progress of its own, and some
//! engines write the whole dump to disk before they send its first byte. That
//! is not a borg that hangs, so the dump has a limit of its own.

use std::time::Duration;

use shared::database::DumpProgress;
use tokio::sync::watch;

/// Tells how many dumps run right now.
pub type RunningDumps = watch::Receiver<usize>;

/// Takes a report on where a dump is.
pub type ReportDump = Box<dyn Fn(DumpProgress) + Send + Sync>;

/// How long a dump may go without sending data in a backup whose borg may
/// stall for `stall_timeout`, with the limit the server sent, if it did. A
/// dump is never stopped sooner than borg would be.
#[must_use]
pub fn dump_limit(stall_timeout: Duration, dump_stall_timeout_secs: Option<u64>) -> Duration {
    shared::borg::dump_stall_timeout(dump_stall_timeout_secs).max(stall_timeout)
}

/// Watches the dumps of one backup.
pub struct DumpMonitor {
    /// How long a dump may send nothing.
    #[cfg(unix)]
    sending: Duration,
    /// How long borg may read nothing of what a dump sent.
    #[cfg(unix)]
    reading: Duration,
    #[cfg(unix)]
    report: Option<ReportDump>,
    running: watch::Sender<usize>,
}

impl DumpMonitor {
    /// Watches dumps that may send nothing for `sending`, and that borg may
    /// leave unread for `reading`. Tells `report`, if there is one, where each
    /// of them is.
    #[must_use]
    pub fn new(sending: Duration, reading: Duration, report: Option<ReportDump>) -> Self {
        // A platform without named pipes has no dumps to watch.
        #[cfg(not(unix))]
        drop((sending, reading, report));
        Self {
            #[cfg(unix)]
            sending,
            #[cfg(unix)]
            reading,
            #[cfg(unix)]
            report,
            running: watch::Sender::new(0),
        }
    }

    /// The number of dumps that run, as it changes.
    #[must_use]
    pub fn running(&self) -> RunningDumps {
        self.running.subscribe()
    }
}

#[cfg(unix)]
impl Default for DumpMonitor {
    fn default() -> Self {
        let reading = shared::borg::stall_timeout(None);
        Self::new(dump_limit(reading, None), reading, None)
    }
}

#[cfg(unix)]
pub(super) use self::running_dump::RunningDump;

#[cfg(unix)]
mod running_dump {
    use std::{
        pin::Pin,
        sync::{Mutex, MutexGuard, PoisonError},
        task::{Context, Poll},
        time::Duration,
    };

    use shared::database::{DatabaseManifestEntry, DumpPhase, DumpProgress};
    use tokio::{io::AsyncWrite, time::Instant};

    use super::{super::ExecError, DumpMonitor};

    /// How often a running dump is reported again. It moves the byte count,
    /// and tells a server that restarted, or a browser that just opened the
    /// page, what runs.
    pub(super) const REPORT_EVERY: Duration = Duration::from_secs(5);

    /// Whom a dump that moves no data waits for.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum WaitingFor {
        /// The database, to send more.
        Dump,
        /// borg, to read what was sent.
        Borg,
    }

    #[derive(Debug, Clone, Copy)]
    struct Flow {
        bytes: u64,
        waiting_for: WaitingFor,
        /// When data last moved, or the side waited for changed.
        since: Instant,
    }

    /// A dump that runs. Counts as running until it is dropped.
    pub struct RunningDump<'a> {
        monitor: &'a DumpMonitor,
        entry: &'a DatabaseManifestEntry,
        started: Instant,
        flow: Mutex<Flow>,
    }

    impl<'a> RunningDump<'a> {
        /// Marks `entry`'s dump as running and reports its start.
        pub fn start(monitor: &'a DumpMonitor, entry: &'a DatabaseManifestEntry) -> Self {
            monitor
                .running
                .send_modify(|running| *running = running.saturating_add(1));
            let started = Instant::now();
            let dump = Self {
                monitor,
                entry,
                started,
                flow: Mutex::new(Flow {
                    bytes: 0,
                    waiting_for: WaitingFor::Dump,
                    since: started,
                }),
            };
            dump.report(DumpPhase::Preparing);
            dump
        }

        fn flow(&self) -> MutexGuard<'_, Flow> {
            self.flow.lock().unwrap_or_else(PoisonError::into_inner)
        }

        /// `out`, counting what is written to it as this dump's data.
        pub fn metered<W>(&'a self, out: &'a mut W) -> Metered<'a, W> {
            Metered { dump: self, out }
        }

        /// Reports the running dump every few seconds, and returns why it has
        /// to stop once it has moved no data for as long as it may.
        pub async fn overdue(&self) -> ExecError {
            loop {
                let flow = *self.flow();
                let (limit, stalled): (_, fn(u64) -> ExecError) = match flow.waiting_for {
                    WaitingFor::Dump => (self.monitor.sending, ExecError::DumpStalled),
                    WaitingFor::Borg => (self.monitor.reading, ExecError::DumpNotRead),
                };
                let left = limit.saturating_sub(flow.since.elapsed());
                if left.is_zero() {
                    return stalled(limit.as_secs());
                }
                tokio::time::sleep(left.min(REPORT_EVERY)).await;
                // Taken first: reporting reads the flow as well.
                let bytes = self.flow().bytes;
                self.report(if bytes == 0 {
                    DumpPhase::Preparing
                } else {
                    DumpPhase::Sending
                });
            }
        }

        /// Reports how the dump ended.
        pub fn finish<T, E>(self, result: &Result<T, E>) {
            self.report(match result {
                Ok(_) => DumpPhase::Finished,
                Err(_) => DumpPhase::Failed,
            });
        }

        fn report(&self, phase: DumpPhase) {
            let Some(report) = &self.monitor.report else {
                return;
            };
            let bytes = self.flow().bytes;
            report(DumpProgress {
                source: self.entry.source.clone(),
                database: self.entry.database.clone(),
                phase,
                elapsed_secs: self.started.elapsed().as_secs(),
                bytes,
            });
        }

        /// Takes in how a write or flush went: `bytes` says how many bytes it
        /// moved, and one still pending waits for borg to read some first.
        fn observe<T>(&self, done: &Poll<std::io::Result<T>>, bytes: impl Fn(&T) -> usize) {
            let first = {
                let mut flow = self.flow();
                let before = *flow;
                flow.waiting_for = if done.is_pending() {
                    WaitingFor::Borg
                } else {
                    WaitingFor::Dump
                };
                if let Poll::Ready(Ok(moved)) = done {
                    let moved = u64::try_from(bytes(moved)).unwrap_or(u64::MAX);
                    flow.bytes = flow.bytes.saturating_add(moved);
                }
                if (flow.bytes, flow.waiting_for) != (before.bytes, before.waiting_for) {
                    flow.since = Instant::now();
                }
                before.bytes == 0 && flow.bytes > 0
            };
            if first {
                self.report(DumpPhase::Sending);
            }
        }
    }

    impl Drop for RunningDump<'_> {
        fn drop(&mut self) {
            self.monitor
                .running
                .send_modify(|running| *running = running.saturating_sub(1));
        }
    }

    /// The pipe a dump is written to, telling the dump about every write.
    pub struct Metered<'a, W> {
        dump: &'a RunningDump<'a>,
        out: &'a mut W,
    }

    impl<W: AsyncWrite + Unpin> AsyncWrite for Metered<'_, W> {
        fn poll_write(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<std::io::Result<usize>> {
            let written = Pin::new(&mut *self.out).poll_write(cx, buf);
            self.dump.observe(&written, |bytes| *bytes);
            written
        }

        fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            let flushed = Pin::new(&mut *self.out).poll_flush(cx);
            self.dump.observe(&flushed, |()| 0);
            flushed
        }

        fn poll_shutdown(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
        ) -> Poll<std::io::Result<()>> {
            Pin::new(&mut *self.out).poll_shutdown(cx)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dump_is_never_stopped_sooner_than_borg() {
        let hour = Duration::from_hours(1);
        assert_eq!(dump_limit(hour, None), 6 * hour);
        assert_eq!(dump_limit(hour, Some(7200)), 2 * hour);
        assert_eq!(dump_limit(12 * hour, Some(7200)), 12 * hour);
    }

    /// The pipe is passed on whole: what a dump writes, and that it is done.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_metered_pipe_counts_what_it_passes_on() {
        use tokio::io::AsyncWriteExt as _;

        let job = crate::database::fake::pg_job("app");
        let monitor = DumpMonitor::default();
        let dump = RunningDump::start(&monitor, &job.entry);
        let mut pipe = Vec::new();
        let mut metered = dump.metered(&mut pipe);
        metered.write_all(b"dump").await.unwrap();
        metered.shutdown().await.unwrap();
        assert_eq!(pipe, b"dump");
    }

    /// The reports repeat while a dump sends nothing, so one that was lost,
    /// or a server that restarted, is made up for within seconds.
    #[cfg(unix)]
    #[tokio::test(start_paused = true)]
    async fn a_dump_that_sends_nothing_is_reported_again_and_again() {
        let job = crate::database::fake::pg_job("app");
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let hour = Duration::from_hours(1);
        let report: ReportDump = Box::new(move |dump| tx.send(dump).unwrap());
        let monitor = DumpMonitor::new(hour, hour, Some(report));
        let dump = RunningDump::start(&monitor, &job.entry);
        assert_eq!(*monitor.running().borrow(), 1);

        let stopped = tokio::time::timeout(Duration::from_secs(12), dump.overdue()).await;

        assert!(stopped.is_err());
        drop(dump);
        assert_eq!(*monitor.running().borrow(), 0);
        let elapsed: Vec<_> =
            std::iter::from_fn(|| rx.try_recv().ok().map(|dump| dump.elapsed_secs)).collect();
        assert_eq!(elapsed, [0, 5, 10]);
    }
}
