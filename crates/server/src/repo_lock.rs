// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use std::{
    collections::{HashMap, HashSet},
    fmt,
    sync::{
        Arc, PoisonError,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use tokio::{
    sync::{Mutex, OwnedMutexGuard},
    time::Instant,
};

use crate::job_queue::JobQueue;

/// How long a caller may wait before its wait is first reported.
const FIRST_LONG_WAIT_REPORT: Duration = Duration::from_mins(10);

/// How often a caller that is still waiting is reported again.
const LONG_WAIT_REPORT_INTERVAL: Duration = Duration::from_hours(1);

/// When a caller still waiting for a repository's lock gets reported.
#[derive(Debug, Clone, Copy)]
struct LongWaitPolicy {
    first_report: Duration,
    report_every: Duration,
}

impl Default for LongWaitPolicy {
    fn default() -> Self {
        Self {
            first_report: FIRST_LONG_WAIT_REPORT,
            report_every: LONG_WAIT_REPORT_INTERVAL,
        }
    }
}

/// A caller that has been queued behind a repository's lock for a long time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LongWait {
    repo_id: i64,
    waited: Duration,
    /// How long the current holder has had the lock, if it's known.
    held_for: Option<Duration>,
    /// Callers waiting for the lock, this one included.
    queued: usize,
}

/// Formats a duration as whole minutes, the resolution a long wait is reported at.
struct Minutes(Duration);

impl fmt::Display for Minutes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}m", self.0.as_secs() / 60)
    }
}

impl fmt::Display for LongWait {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "an operation on repository {} has been waiting {} for another operation on it to \
             finish ({} queued",
            self.repo_id,
            Minutes(self.waited),
            self.queued
        )?;
        if let Some(held_for) = self.held_for {
            write!(f, ", current one running for {}", Minutes(held_for))?;
        }
        write!(
            f,
            "); this is expected behind a long-running backup, but if the running operation is \
             stuck, use Reset under Cancel all running backups on the System page to release it"
        )
    }
}

#[derive(Default)]
struct RepoLockEntry {
    mutex: Arc<Mutex<()>>,
    /// When the current holder acquired `mutex`. Only read while waiting for
    /// `mutex`, i.e. while someone holds it, so it never needs clearing.
    held_since: std::sync::Mutex<Option<Instant>>,
    waiting: AtomicUsize,
}

impl RepoLockEntry {
    fn mark_held(&self) {
        *self
            .held_since
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(Instant::now());
    }

    fn held_for(&self) -> Option<Duration> {
        self.held_since
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .map(|since| since.elapsed())
    }
}

/// Counts a caller as waiting for the lock until it's dropped, so a caller
/// that gives up (e.g. an `acquire` wrapped in a timeout) stops being counted.
struct Waiting<'a>(&'a AtomicUsize);

impl<'a> Waiting<'a> {
    fn start(count: &'a AtomicUsize) -> Self {
        count.fetch_add(1, Ordering::SeqCst);
        Self(count)
    }
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Per-repository mutex that serialises borg operations on the same repo.
///
/// Waiting for it is deliberately unbounded: an operation holding it can
/// legitimately run for many hours (e.g. a large backup to a remote host), and
/// whatever is queued behind it must still run afterwards. A caller that has
/// been waiting unusually long is logged as a warning instead, so a stuck
/// holder is visible and can be released with the System page's reset (see
/// [`Self::force_reset`]).
#[derive(Clone, Default)]
pub struct RepoLock {
    locks: Arc<Mutex<HashMap<i64, Arc<RepoLockEntry>>>>,
    policy: LongWaitPolicy,
    /// Kept with the lock because every job goes through both: its turn here
    /// first, then its repository's lock.
    jobs: JobQueue,
    copies: RunningCopies,
}

/// The repositories whose archives are being copied to another one.
type RunningCopies = Arc<std::sync::Mutex<HashSet<i64>>>;

/// Keeps a second copy of the same repository from starting until dropped.
pub struct CopyClaim {
    copies: RunningCopies,
    repo_id: i64,
}

impl Drop for CopyClaim {
    fn drop(&mut self) {
        self.copies
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.repo_id);
    }
}

impl RepoLock {
    /// The queue jobs wait in for their turn before they take a repository's
    /// lock.
    #[must_use]
    pub fn jobs(&self) -> &JobQueue {
        &self.jobs
    }

    /// Acquire the per-repo lock, waiting until the current holder releases
    /// it. A long wait is logged periodically but never gives up.
    pub async fn acquire(&self, repo_id: i64) -> OwnedMutexGuard<()> {
        self.acquire_reporting(repo_id, |wait| tracing::warn!(repo_id, "{wait}"))
            .await
    }

    /// Takes the per-repo lock if nobody holds it, without waiting.
    pub async fn try_acquire(&self, repo_id: i64) -> Option<OwnedMutexGuard<()>> {
        let entry = Arc::clone(self.locks.lock().await.entry(repo_id).or_default());
        let guard = Arc::clone(&entry.mutex).try_lock_owned().ok()?;
        entry.mark_held();
        Some(guard)
    }

    /// Locks two repositories, for work that reads one and writes the other.
    ///
    /// Neither is ever kept while waiting for the other: if the second one is
    /// in use, the first is let go until the second is free. Two callers that
    /// want the same pair therefore cannot block each other, and a long
    /// backup to one repository does not hold up the backups to the other.
    pub async fn acquire_both(
        &self,
        first: i64,
        second: i64,
    ) -> (OwnedMutexGuard<()>, OwnedMutexGuard<()>) {
        loop {
            let first_guard = self.acquire(first).await;
            if let Some(second_guard) = self.try_acquire(second).await {
                return (first_guard, second_guard);
            }
            drop(first_guard);
            drop(self.acquire(second).await);
        }
    }

    /// Claims the copying of `repo_id`'s archives, or returns `None` while a
    /// copy of it runs.
    #[must_use]
    pub fn claim_copy(&self, repo_id: i64) -> Option<CopyClaim> {
        self.copies
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(repo_id)
            .then(|| CopyClaim {
                copies: Arc::clone(&self.copies),
                repo_id,
            })
    }

    /// Whether `repo_id`'s archives are being copied.
    #[must_use]
    pub fn is_copying(&self, repo_id: i64) -> bool {
        self.copies
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(&repo_id)
    }

    async fn acquire_reporting(
        &self,
        repo_id: i64,
        mut report: impl FnMut(LongWait),
    ) -> OwnedMutexGuard<()> {
        let entry = Arc::clone(self.locks.lock().await.entry(repo_id).or_default());
        let started = Instant::now();
        let waiting = Waiting::start(&entry.waiting);
        let lock = Arc::clone(&entry.mutex).lock_owned();
        tokio::pin!(lock);

        let mut next_report = started.checked_add(self.policy.first_report);
        let guard = loop {
            let Some(deadline) = next_report else {
                break lock.await;
            };
            if let Ok(guard) = tokio::time::timeout_at(deadline, &mut lock).await {
                break guard;
            }
            report(LongWait {
                repo_id,
                waited: started.elapsed(),
                held_for: entry.held_for(),
                queued: entry.waiting.load(Ordering::SeqCst),
            });
            next_report = deadline.checked_add(self.policy.report_every);
        };
        drop(waiting);
        entry.mark_held();
        guard
    }

    /// Whether anyone holds `repo_id`'s lock, or is about to.
    pub async fn is_held(&self, repo_id: i64) -> bool {
        // Whoever holds it or waits for it has a share of the mutex. Trying to
        // lock it instead could turn a caller of `try_acquire` away.
        self.locks
            .lock()
            .await
            .get(&repo_id)
            .is_some_and(|entry| Arc::strong_count(&entry.mutex) > 1)
    }

    /// How many callers are currently waiting for `repo_id`'s lock, not
    /// counting the one holding it.
    pub async fn queued(&self, repo_id: i64) -> usize {
        self.locks
            .lock()
            .await
            .get(&repo_id)
            .map_or(0, |entry| entry.waiting.load(Ordering::SeqCst))
    }

    /// Drop all per-repo mutex entries so subsequent `acquire` calls get fresh,
    /// unlocked mutexes. Stuck tasks that hold an `OwnedMutexGuard` from before
    /// this call continue to own their (now orphaned) guard; they cannot block
    /// any new operations because new callers will receive a different `Arc`.
    /// The job queue is emptied with them, so no turn stays taken either, and
    /// a repository whose copy is stuck can be copied again.
    pub async fn force_reset(&self) {
        self.locks.lock().await.clear();
        self.jobs.reset();
        self.copies
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex as StdMutex;

    use super::*;

    fn fast_lock() -> RepoLock {
        RepoLock {
            policy: LongWaitPolicy {
                first_report: Duration::from_millis(50),
                report_every: Duration::from_millis(50),
            },
            ..RepoLock::default()
        }
    }

    type Reports = Arc<StdMutex<Vec<LongWait>>>;

    /// Spawns a caller waiting for `repo_id`'s lock that records every long-wait report.
    fn spawn_reporting_waiter(
        lock: &RepoLock,
        repo_id: i64,
    ) -> (tokio::task::JoinHandle<OwnedMutexGuard<()>>, Reports) {
        let reports = Reports::default();
        let waiter = tokio::spawn({
            let lock = lock.clone();
            let reports = Arc::clone(&reports);
            async move {
                lock.acquire_reporting(repo_id, |wait| reports.lock().unwrap().push(wait))
                    .await
            }
        });
        (waiter, reports)
    }

    #[tokio::test]
    async fn try_acquire_takes_a_free_lock_and_gives_up_on_a_held_one() {
        let lock = fast_lock();

        let held = lock.try_acquire(1).await.expect("nobody holds it");
        assert!(lock.try_acquire(1).await.is_none(), "held by the first");
        assert!(lock.is_held(1).await);
        assert!(!lock.is_held(2).await);
        assert!(
            lock.try_acquire(2).await.is_some(),
            "other repositories are independent"
        );

        drop(held);
        assert!(lock.try_acquire(1).await.is_some(), "free again");
    }

    #[tokio::test]
    async fn uncontended_acquire_reports_nothing() {
        let lock = fast_lock();
        let reports = StdMutex::new(Vec::new());
        let guard = lock
            .acquire_reporting(1, |wait| reports.lock().unwrap().push(wait))
            .await;
        drop(guard);
        assert!(reports.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn long_wait_is_reported_repeatedly_and_still_acquires() {
        let lock = fast_lock();
        let held = lock.acquire(1).await;
        let (waiter, reports) = spawn_reporting_waiter(&lock, 1);

        tokio::time::sleep(Duration::from_millis(180)).await;
        assert!(
            !waiter.is_finished(),
            "waiter must keep waiting, not time out"
        );
        drop(held);
        let guard = waiter.await.unwrap();
        drop(guard);

        let reports = reports.lock().unwrap();
        assert!(
            reports.len() >= 2,
            "expected repeated reports, got {reports:?}"
        );
        assert!(
            reports
                .iter()
                .all(|wait| wait.repo_id == 1 && wait.queued == 1)
        );
        assert!(reports.iter().all(|wait| wait.held_for.is_some()));
        assert!(
            reports
                .iter()
                .zip(reports.iter().skip(1))
                .all(|(earlier, later)| earlier.waited < later.waited)
        );
        assert!(
            reports
                .first()
                .is_some_and(|first| first.waited >= Duration::from_millis(50))
        );
    }

    #[tokio::test]
    async fn waiting_on_another_repo_is_not_blocked() {
        let lock = fast_lock();
        let _held = lock.acquire(1).await;
        let reports = StdMutex::new(Vec::new());
        let guard = tokio::time::timeout(
            Duration::from_secs(1),
            lock.acquire_reporting(2, |wait| reports.lock().unwrap().push(wait)),
        )
        .await;
        assert!(guard.is_ok());
        assert!(reports.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn abandoned_waiter_stops_counting_as_queued() {
        let lock = fast_lock();
        let held = lock.acquire(1).await;

        let gave_up = tokio::time::timeout(Duration::from_millis(10), lock.acquire(1)).await;
        assert!(gave_up.is_err());

        let (waiter, reports) = spawn_reporting_waiter(&lock, 1);
        tokio::time::sleep(Duration::from_millis(80)).await;
        drop(held);
        drop(waiter.await.unwrap());

        let reports = reports.lock().unwrap();
        assert!(!reports.is_empty());
        assert!(reports.iter().all(|wait| wait.queued == 1));
    }

    #[tokio::test]
    async fn queued_counts_only_the_callers_still_waiting() {
        let lock = fast_lock();
        assert_eq!(
            lock.queued(1).await,
            0,
            "an unknown repository has no queue"
        );

        let held = lock.acquire(1).await;
        assert_eq!(lock.queued(1).await, 0, "the holder is not queued");

        let (waiter, _reports) = spawn_reporting_waiter(&lock, 1);
        while lock.queued(1).await == 0 {
            tokio::task::yield_now().await;
        }
        assert_eq!(
            lock.queued(2).await,
            0,
            "other repositories have their own queue"
        );

        drop(held);
        drop(waiter.await.unwrap());
        assert_eq!(lock.queued(1).await, 0);
    }

    #[tokio::test]
    async fn force_reset_unblocks_new_callers() {
        let lock = fast_lock();
        let _stuck = lock.acquire(1).await;
        lock.force_reset().await;
        let fresh = tokio::time::timeout(Duration::from_secs(1), lock.acquire(1)).await;
        assert!(fresh.is_ok());
    }

    #[tokio::test]
    async fn two_repositories_are_locked_without_keeping_one_while_waiting() {
        let lock = fast_lock();
        let busy = lock.acquire(2).await;
        let pair = tokio::spawn({
            let lock = lock.clone();
            async move { lock.acquire_both(1, 2).await }
        });
        while lock.queued(2).await == 0 {
            tokio::task::yield_now().await;
        }
        let first = lock.try_acquire(1).await;
        assert!(first.is_some(), "not kept while the second is in use");

        drop(first);
        drop(busy);
        let pair = pair.await.unwrap();
        assert!(lock.try_acquire(1).await.is_none());
        assert!(lock.try_acquire(2).await.is_none());
        drop(pair);
        assert!(lock.try_acquire(1).await.is_some());
    }

    #[tokio::test]
    async fn opposite_pairs_do_not_block_each_other() {
        let lock = fast_lock();
        let take = |first, second| {
            let lock = lock.clone();
            tokio::spawn(async move {
                for _ in 0..200 {
                    let _pair = lock.acquire_both(first, second).await;
                    tokio::task::yield_now().await;
                }
            })
        };
        let both = async { tokio::try_join!(take(1, 2), take(2, 1)) };
        tokio::time::timeout(Duration::from_secs(30), both)
            .await
            .expect("no deadlock")
            .unwrap();
    }

    #[tokio::test]
    async fn a_repository_is_copied_once_at_a_time() {
        let lock = fast_lock();
        let claim = lock.claim_copy(1).expect("nothing copies it");
        assert!(lock.claim_copy(1).is_none());
        assert!(lock.claim_copy(2).is_some());
        assert!(lock.is_copying(1) && !lock.is_copying(2));

        drop(claim);
        let stuck = lock.claim_copy(1);
        assert!(stuck.is_some());
        lock.force_reset().await;
        assert!(!lock.is_copying(1));
    }

    #[test]
    fn long_wait_message_names_repo_durations_and_reset() {
        let wait = LongWait {
            repo_id: 7,
            waited: Duration::from_mins(125),
            held_for: Some(Duration::from_hours(12)),
            queued: 3,
        };
        let message = wait.to_string();
        assert!(message.contains("repository 7"));
        assert!(message.contains("waiting 125m"));
        assert!(message.contains("3 queued"));
        assert!(message.contains("running for 720m"));
        assert!(message.contains("Cancel all running backups"));
    }

    #[test]
    fn long_wait_message_without_known_holder_duration() {
        let wait = LongWait {
            repo_id: 7,
            waited: Duration::from_mins(10),
            held_for: None,
            queued: 1,
        };
        assert!(!wait.to_string().contains("running for"));
    }
}
