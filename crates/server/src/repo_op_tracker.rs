// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use std::{
    collections::{BTreeMap, HashMap},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use shared::{
    protocol::{ActiveRepoOp, RepoOpKind},
    task_registry::TaskRegistry,
    time::Timestamp,
};
use tokio::sync::RwLock;

#[derive(Default)]
struct RepoOpState {
    active: Option<ActiveRepoOp>,
    queued: u32,
    /// Identifies which call last claimed `active` - `set`, `begin`, and
    /// `set_guarded` all stamp a fresh token whenever they do, so a guard's
    /// deferred clear (see `RepoOpGuard`) can tell whether it's still
    /// clearing its own operation or a later one that reused this `repo_id`.
    /// This has to be updated by every method that claims `active`, not just
    /// `set_guarded`: if a guarded operation's entry survives its own clear
    /// because something is still queued behind it (`clear_if_token` only
    /// removes the map entry, and the token with it, once `queued == 0`), a
    /// later plain `begin()`/`set()` call would otherwise leave the old
    /// token in place - letting the original guard's still-pending deferred
    /// clear match it and wipe out the new operation once it finally runs.
    /// Only ever compared for equality - a plain `u64` counter that survives
    /// the map entry being removed and recreated would work too, but a
    /// per-tracker monotonic token sidesteps having to reason about whether
    /// it could ever wrap back to a value a still-live guard remembers.
    token: u64,
    /// ID of the agent driving the active operation, if any (`None` for
    /// server-driven operations like `ServerSync`/`BreakLock`). `actor` is a
    /// display label and can't be used to identify a specific agent
    /// connection on its own, since more than one agent can share an OS
    /// hostname; `clear_for_agent` matches on this instead.
    agent_id: Option<i64>,
    /// Backups agents reported starting while `active` was someone else's
    /// operation, by agent ID. Kept beside it rather than replacing it, so
    /// neither end takes the other down; the first is shown once `active` is
    /// over.
    alongside: BTreeMap<i64, ActiveRepoOp>,
}

impl RepoOpState {
    /// The operation to show for the repository.
    fn current(&self) -> Option<&ActiveRepoOp> {
        self.active
            .as_ref()
            .or_else(|| self.alongside.values().next())
    }

    /// Whether nothing is running or queued, so the entry can be dropped.
    fn is_idle(&self) -> bool {
        self.current().is_none() && self.queued == 0
    }

    /// Whether `agent_id` drives the active operation.
    fn is_active_agent(&self, agent_id: i64) -> bool {
        self.active.is_some() && self.agent_id == Some(agent_id)
    }
}

/// Operation counts across every repository, as [`RepoOpTracker::totals`]
/// returns them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RepoOpTotals {
    /// Repositories with an operation running.
    pub running: u32,
    /// Operations waiting for the one running on their repository to finish.
    pub queued: u32,
}

/// Tracks the operation currently running against each repository, plus how many
/// further operations are queued behind it. Server-side borg operations are
/// serialised per repository (via `RepoLock`); this exposes that state to the UI.
#[derive(Clone, Default)]
pub struct RepoOpTracker {
    state: Arc<RwLock<HashMap<i64, RepoOpState>>>,
    next_token: Arc<AtomicU64>,
}

impl RepoOpTracker {
    /// Stamp a fresh token onto `state` and record `kind`/`actor` as its
    /// active operation, invalidating whatever token (and thus whichever
    /// guard's deferred clear) was previously associated with this entry.
    /// Shared by every method that claims an entry's active slot - see the
    /// `token` field's doc comment for why they all need to do this.
    fn claim(
        &self,
        state: &mut RepoOpState,
        kind: RepoOpKind,
        actor: String,
        agent_id: Option<i64>,
    ) -> u64 {
        let token = self.next_token.fetch_add(1, Ordering::SeqCst);
        state.token = token;
        state.agent_id = agent_id;
        if let Some(agent_id) = agent_id {
            state.alongside.remove(&agent_id);
        }
        state.active = Some(ActiveRepoOp {
            kind,
            actor,
            started_at: Timestamp::now(),
            queued: state.queued,
        });
        token
    }

    /// Record that an operation is waiting to run for this repository.
    pub async fn enqueue(&self, repo_id: i64) {
        let mut state = self.state.write().await;
        let entry = state.entry(repo_id).or_default();
        entry.queued = entry.queued.saturating_add(1);
    }

    /// Remove a previously enqueued operation that will no longer run.
    pub async fn dequeue(&self, repo_id: i64) {
        let mut map = self.state.write().await;
        if let Some(state) = map.get_mut(&repo_id) {
            state.queued = state.queued.saturating_sub(1);
            if state.is_idle() {
                map.remove(&repo_id);
            }
        }
    }

    /// Mark an operation as the one now running for this repository.
    /// `agent_id` identifies the connected agent driving the operation, if
    /// any (`None` for server-driven operations); [`Self::clear_for_agent`]
    /// matches on it, since `actor` alone can't identify a specific agent
    /// connection when a hostname is shared.
    pub async fn set(&self, repo_id: i64, kind: RepoOpKind, actor: String, agent_id: Option<i64>) {
        let mut map = self.state.write().await;
        let state = map.entry(repo_id).or_default();
        self.claim(state, kind, actor, agent_id);
    }

    /// Record that `agent_id` reported starting a backup of this repository.
    /// It becomes the active operation unless another agent or the server has
    /// one, which stays active; the backup is then tracked alongside it.
    pub async fn start_agent_backup(&self, repo_id: i64, agent_id: i64, actor: String) {
        let mut map = self.state.write().await;
        let state = map.entry(repo_id).or_default();
        if state.active.is_none() || state.is_active_agent(agent_id) {
            self.claim(state, RepoOpKind::AgentBackup, actor, Some(agent_id));
        } else {
            state.alongside.insert(
                agent_id,
                ActiveRepoOp {
                    kind: RepoOpKind::AgentBackup,
                    actor,
                    started_at: Timestamp::now(),
                    queued: 0,
                },
            );
        }
    }

    /// Transition a queued operation into the running slot. See
    /// [`Self::set`] for `agent_id`.
    pub async fn begin(
        &self,
        repo_id: i64,
        kind: RepoOpKind,
        actor: String,
        agent_id: Option<i64>,
    ) {
        let mut map = self.state.write().await;
        let state = map.entry(repo_id).or_default();
        state.queued = state.queued.saturating_sub(1);
        self.claim(state, kind, actor, agent_id);
    }

    /// Clear the active operation. The repository entry is dropped once nothing
    /// runs alongside it or is queued behind it.
    pub async fn clear(&self, repo_id: i64) {
        let mut map = self.state.write().await;
        if let Some(state) = map.get_mut(&repo_id) {
            state.active = None;
            if state.is_idle() {
                map.remove(&repo_id);
            }
        }
    }

    /// Number of operations waiting to run for this repository.
    pub async fn queued_count(&self, repo_id: i64) -> u32 {
        self.state
            .read()
            .await
            .get(&repo_id)
            .map_or(0, |state| state.queued)
    }

    /// Return the currently active operation for this repository, if any.
    pub async fn get(&self, repo_id: i64) -> Option<ActiveRepoOp> {
        let map = self.state.read().await;
        map.get(&repo_id).and_then(|state| {
            state.current().map(|op| ActiveRepoOp {
                queued: state.queued,
                ..op.clone()
            })
        })
    }

    /// How many repository operations are running and how many are waiting
    /// behind one, across every repository.
    pub async fn totals(&self) -> RepoOpTotals {
        self.state
            .read()
            .await
            .values()
            .fold(RepoOpTotals::default(), |totals, state| RepoOpTotals {
                running: totals
                    .running
                    .saturating_add(u32::from(state.current().is_some())),
                queued: totals.queued.saturating_add(state.queued),
            })
    }

    /// Whether any repository has an active or queued operation right now. Used by the
    /// health check so e2e coverage teardown can wait for background repo syncs
    /// (`scheduler.rs`'s spawned sync task) to finish before stopping containers,
    /// instead of racing a fixed timeout against a variable-duration operation.
    pub async fn any_active(&self) -> bool {
        !self.state.read().await.is_empty()
    }

    /// Whether `agent_id` drives an operation now, such as a backup, that
    /// restarting the agent would cut short.
    pub async fn agent_is_busy(&self, agent_id: i64) -> bool {
        self.state
            .read()
            .await
            .values()
            .any(|state| state.is_active_agent(agent_id) || state.alongside.contains_key(&agent_id))
    }

    /// Clear all active operations driven by `agent_id` and return the repo
    /// IDs that were affected, so callers can broadcast updates.
    pub async fn clear_for_agent(&self, agent_id: i64) -> Vec<i64> {
        let mut map = self.state.write().await;
        let mut cleared = Vec::new();
        for (&repo_id, state) in map.iter_mut() {
            let was_active = state.is_active_agent(agent_id);
            if was_active {
                state.active = None;
            }
            if state.alongside.remove(&agent_id).is_some() || was_active {
                cleared.push(repo_id);
            }
        }
        map.retain(|_, state| !state.is_idle());
        cleared
    }

    /// Clear `agent_id`'s backup of `repo_id`, whether it is the active
    /// operation or runs alongside it. Returns whether there was one. Any
    /// other operation on the repository, such as one that has since taken
    /// it, is left alone.
    pub async fn clear_agent_backup(&self, repo_id: i64, agent_id: i64) -> bool {
        let mut map = self.state.write().await;
        let Some(state) = map.get_mut(&repo_id) else {
            return false;
        };
        let is_active_backup = state.agent_id == Some(agent_id)
            && state
                .active
                .as_ref()
                .is_some_and(|op| matches!(op.kind, RepoOpKind::AgentBackup));
        if is_active_backup {
            state.active = None;
        }
        let was_alongside = state.alongside.remove(&agent_id).is_some();
        if state.is_idle() {
            map.remove(&repo_id);
        }
        is_active_backup || was_alongside
    }

    /// Forcibly clear all tracked operations and return the affected repo IDs
    /// so callers can broadcast UI updates. Used by the emergency system reset
    /// to unstick repos whose agents will never send a completion signal.
    pub async fn clear_all(&self) -> Vec<i64> {
        let mut map = self.state.write().await;
        let repo_ids: Vec<i64> = map.keys().copied().collect();
        map.clear();
        repo_ids
    }

    /// Like [`Self::set`], but returns a guard that clears this repo's entry
    /// when dropped, including during panic unwind. A task that calls this
    /// and then panics before reaching its own [`RepoOpGuard::clear_now`]
    /// would otherwise leave a permanently "active" entry behind - which
    /// wedges `/api/health`'s `background_ops_in_flight` forever and defeats
    /// the e2e teardown's drain wait (every subsequent poll sees this repo as
    /// busy, even though nothing is actually running).
    ///
    /// `Drop` can't await, so the guard's cleanup runs as a spawned task
    /// rather than inline; call [`RepoOpGuard::clear_now`] on the
    /// normal-completion path so the entry is gone by the time you return,
    /// instead of racing the spawned task. Both paths only ever clear the
    /// exact operation this guard was created for: if something else has
    /// since called `set`/`begin`/`set_guarded` again for the same `repo_id`
    /// (e.g. this operation's own explicit clear already ran, and a
    /// different operation claimed the slot before this guard got dropped),
    /// the stale clear is a no-op instead of wiping out the new operation's
    /// state.
    ///
    /// `task_registry` is registered with the guard's `Drop`-spawned cleanup
    /// task (mirroring `borg::GracefulChild`'s reaper) so shutdown can join it
    /// instead of abandoning it mid-flight when the process exits.
    #[must_use]
    pub async fn set_guarded(
        &self,
        repo_id: i64,
        kind: RepoOpKind,
        actor: String,
        task_registry: TaskRegistry,
    ) -> RepoOpGuard {
        let mut map = self.state.write().await;
        let state = map.entry(repo_id).or_default();
        let token = self.claim(state, kind, actor, None);
        RepoOpGuard {
            tracker: self.clone(),
            repo_id,
            token,
            task_registry,
        }
    }

    /// Clears `repo_id`'s entry only if it's still the one identified by
    /// `token` - see [`Self::set_guarded`].
    async fn clear_if_token(&self, repo_id: i64, token: u64) {
        let mut map = self.state.write().await;
        if let Some(state) = map.get_mut(&repo_id) {
            if state.token != token {
                return;
            }
            state.active = None;
            if state.is_idle() {
                map.remove(&repo_id);
            }
        }
    }
}

/// See [`RepoOpTracker::set_guarded`].
pub struct RepoOpGuard {
    tracker: RepoOpTracker,
    repo_id: i64,
    token: u64,
    task_registry: TaskRegistry,
}

impl RepoOpGuard {
    /// Clears this operation's entry immediately, awaiting the clear instead
    /// of leaving it to the guard's deferred `Drop` cleanup. Safe to call even
    /// if a later operation has already reclaimed this `repo_id` - only clears
    /// if the entry still matches this guard's token.
    pub async fn clear_now(&self) {
        self.tracker.clear_if_token(self.repo_id, self.token).await;
    }
}

impl Drop for RepoOpGuard {
    fn drop(&mut self) {
        let tracker = self.tracker.clone();
        let repo_id = self.repo_id;
        let token = self.token;
        let handle = tokio::spawn(async move {
            tracker.clear_if_token(repo_id, token).await;
        });
        self.task_registry.register(handle);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn clear_for_agent_removes_matching_ops() {
        let tracker = RepoOpTracker::default();
        tracker
            .set(1, RepoOpKind::AgentBackup, "gremlin".to_owned(), Some(1))
            .await;
        tracker
            .set(2, RepoOpKind::AgentBackup, "gremlin".to_owned(), Some(1))
            .await;
        tracker
            .set(3, RepoOpKind::AgentBackup, "other-host".to_owned(), Some(2))
            .await;

        let mut cleared = tracker.clear_for_agent(1).await;
        cleared.sort_unstable();

        assert_eq!(cleared, vec![1, 2]);
        assert!(tracker.get(1).await.is_none());
        assert!(tracker.get(2).await.is_none());
        assert!(tracker.get(3).await.is_some());
    }

    #[tokio::test]
    async fn clear_agent_backup_only_clears_that_agents_backup() {
        let tracker = RepoOpTracker::default();
        tracker
            .set(1, RepoOpKind::AgentBackup, "gremlin".to_owned(), Some(1))
            .await;
        tracker
            .set(2, RepoOpKind::AgentCheck, "gremlin".to_owned(), Some(1))
            .await;
        tracker
            .set(3, RepoOpKind::AgentBackup, "other-host".to_owned(), Some(2))
            .await;

        assert!(tracker.clear_agent_backup(1, 1).await);
        assert!(!tracker.clear_agent_backup(2, 1).await);
        assert!(!tracker.clear_agent_backup(3, 1).await);
        assert!(!tracker.clear_agent_backup(4, 1).await);

        assert!(tracker.get(1).await.is_none());
        assert!(tracker.get(2).await.is_some());
        assert!(tracker.get(3).await.is_some());
    }

    /// An agent that starts a backup while someone else's operation is
    /// running neither replaces it nor is lost: it counts as busy, and is
    /// shown once the other is over.
    #[tokio::test]
    async fn an_agent_backup_does_not_replace_a_foreign_operation() {
        let tracker = RepoOpTracker::default();
        tracker
            .set(1, RepoOpKind::ServerSync, "server".to_owned(), None)
            .await;

        tracker.start_agent_backup(1, 7, "gremlin".to_owned()).await;

        assert_eq!(tracker.get(1).await.unwrap().kind, RepoOpKind::ServerSync);
        assert!(tracker.agent_is_busy(7).await);
        tracker.clear(1).await;
        let shown = tracker.get(1).await.unwrap();
        assert_eq!(
            (shown.kind, shown.actor.as_str()),
            (RepoOpKind::AgentBackup, "gremlin")
        );
        assert_eq!(
            tracker.totals().await,
            RepoOpTotals {
                running: 1,
                queued: 0
            }
        );
        assert!(tracker.clear_agent_backup(1, 7).await);
        assert!(!tracker.any_active().await);
    }

    /// Of two agents backing up into one repository, each ends only its own
    /// backup, whichever way it ends.
    #[tokio::test]
    async fn agents_sharing_a_repository_end_only_their_own_backup() {
        let tracker = RepoOpTracker::default();
        for repo_id in [1, 2] {
            tracker
                .start_agent_backup(repo_id, 7, "first".to_owned())
                .await;
            tracker
                .start_agent_backup(repo_id, 8, "second".to_owned())
                .await;
        }

        assert!(tracker.clear_agent_backup(1, 8).await);
        assert_eq!(tracker.get(1).await.unwrap().actor, "first");
        assert_eq!(tracker.clear_for_agent(8).await, vec![2]);
        assert_eq!(tracker.get(2).await.unwrap().actor, "first");
        assert!(!tracker.agent_is_busy(8).await);
        assert!(tracker.agent_is_busy(7).await);
    }

    /// The backup an agent reports starting is the one the server dispatched
    /// to it, in either order, so it is tracked once.
    #[tokio::test]
    async fn a_dispatched_backup_is_tracked_once() {
        let tracker = RepoOpTracker::default();
        let dispatched = || tracker.set(1, RepoOpKind::AgentBackup, "own".to_owned(), Some(7));
        dispatched().await;
        tracker.start_agent_backup(1, 7, "own".to_owned()).await;
        tracker.clear(1).await;
        assert!(tracker.get(1).await.is_none());

        tracker
            .set(1, RepoOpKind::AgentBackup, "other".to_owned(), Some(8))
            .await;
        tracker.start_agent_backup(1, 7, "own".to_owned()).await;
        dispatched().await;
        tracker.clear(1).await;
        assert!(tracker.get(1).await.is_none());
    }

    #[tokio::test]
    async fn clear_agent_backup_keeps_queued_entry() {
        let tracker = RepoOpTracker::default();
        tracker.enqueue(1).await;
        tracker
            .set(1, RepoOpKind::AgentBackup, "gremlin".to_owned(), Some(1))
            .await;

        assert!(tracker.clear_agent_backup(1, 1).await);
        assert!(tracker.get(1).await.is_none());
        assert_eq!(tracker.queued_count(1).await, 1);
    }

    #[tokio::test]
    async fn clear_for_agent_preserves_queued_entries() {
        let tracker = RepoOpTracker::default();
        tracker.enqueue(1).await;
        tracker
            .set(1, RepoOpKind::AgentBackup, "gremlin".to_owned(), Some(1))
            .await;

        let cleared = tracker.clear_for_agent(1).await;
        assert_eq!(cleared, vec![1]);
        assert!(tracker.get(1).await.is_none());
        assert_eq!(tracker.queued_count(1).await, 1);
    }

    #[tokio::test]
    async fn clear_for_agent_is_idempotent_on_no_match() {
        let tracker = RepoOpTracker::default();
        tracker
            .set(1, RepoOpKind::AgentBackup, "some-host".to_owned(), Some(2))
            .await;

        let cleared = tracker.clear_for_agent(1).await;
        assert_eq!(cleared.len(), 0);
        assert!(tracker.get(1).await.is_some());
    }

    #[tokio::test]
    async fn clear_for_agent_does_not_clear_a_second_agent_sharing_the_actor_label() {
        // Regression test: before matching moved from `actor` (a display
        // label) to `agent_id`, two agents reporting the same hostname
        // would clobber each other's tracked operation on reconnect.
        let tracker = RepoOpTracker::default();
        tracker
            .set(
                1,
                RepoOpKind::AgentBackup,
                "shared-hostname".to_owned(),
                Some(1),
            )
            .await;
        tracker
            .set(
                2,
                RepoOpKind::AgentBackup,
                "shared-hostname".to_owned(),
                Some(2),
            )
            .await;

        let cleared = tracker.clear_for_agent(1).await;

        assert_eq!(cleared, vec![1]);
        assert!(tracker.get(1).await.is_none());
        assert!(tracker.get(2).await.is_some());
    }

    #[tokio::test]
    async fn totals_count_running_and_queued_operations_across_repositories() {
        let tracker = RepoOpTracker::default();
        assert_eq!(tracker.totals().await, RepoOpTotals::default());

        tracker
            .set(1, RepoOpKind::AgentBackup, "host-a".to_owned(), None)
            .await;
        tracker.enqueue(1).await;
        tracker.enqueue(1).await;
        tracker.enqueue(2).await;
        tracker
            .set(3, RepoOpKind::ServerSync, "server".to_owned(), None)
            .await;

        assert_eq!(
            tracker.totals().await,
            RepoOpTotals {
                running: 2,
                queued: 3
            }
        );
    }

    #[tokio::test]
    async fn any_active_reflects_active_and_queued_operations() {
        let tracker = RepoOpTracker::default();
        assert!(!tracker.any_active().await);

        tracker
            .set(1, RepoOpKind::AgentBackup, "some-host".to_owned(), None)
            .await;
        assert!(tracker.any_active().await);

        tracker.clear(1).await;
        assert!(!tracker.any_active().await);

        tracker.enqueue(2).await;
        assert!(tracker.any_active().await);

        tracker.dequeue(2).await;
        assert!(!tracker.any_active().await);
    }

    /// The guard's cleanup runs as a spawned task (`Drop` can't await), so
    /// tests observe it by polling instead of asserting immediately after drop.
    async fn wait_until_cleared(tracker: &RepoOpTracker, repo_id: i64) {
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while tracker.get(repo_id).await.is_some() {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("guard's spawned cleanup never cleared the entry");
    }

    #[tokio::test]
    async fn guard_clears_entry_when_dropped_without_an_explicit_clear() {
        let tracker = RepoOpTracker::default();
        let guard = tracker
            .set_guarded(
                1,
                RepoOpKind::AgentBackup,
                "some-host".to_owned(),
                TaskRegistry::default(),
            )
            .await;
        assert!(tracker.any_active().await);

        drop(guard);
        wait_until_cleared(&tracker, 1).await;
    }

    #[tokio::test]
    async fn guard_cleanup_is_a_harmless_no_op_after_clear_now() {
        let tracker = RepoOpTracker::default();
        let guard = tracker
            .set_guarded(
                1,
                RepoOpKind::AgentBackup,
                "some-host".to_owned(),
                TaskRegistry::default(),
            )
            .await;

        guard.clear_now().await;
        assert!(tracker.get(1).await.is_none());

        drop(guard);
        wait_until_cleared(&tracker, 1).await;
    }

    /// The exact race a review on this PR flagged: a guard's deferred `Drop`
    /// cleanup must not clobber a *different*, later operation that reused the
    /// same `repo_id` after this guard's own operation already cleared itself.
    #[tokio::test]
    async fn guard_drop_does_not_clobber_a_newer_operation_on_the_same_repo() {
        let tracker = RepoOpTracker::default();
        let first = tracker
            .set_guarded(
                1,
                RepoOpKind::ServerSync,
                "server".to_owned(),
                TaskRegistry::default(),
            )
            .await;
        first.clear_now().await;
        assert!(tracker.get(1).await.is_none());

        // A different operation claims the same repo_id before the old guard
        // gets dropped - e.g. a manual break-lock racing a scheduled sync's
        // task teardown.
        let second = tracker
            .set_guarded(
                1,
                RepoOpKind::BreakLock,
                "admin".to_owned(),
                TaskRegistry::default(),
            )
            .await;
        assert_eq!(
            tracker.get(1).await.map(|op| op.kind),
            Some(RepoOpKind::BreakLock)
        );

        // The first guard's deferred cleanup must not wipe out the second
        // operation's still-active entry.
        drop(first);
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert_eq!(
            tracker.get(1).await.map(|op| op.kind),
            Some(RepoOpKind::BreakLock),
            "a stale guard's deferred clear wiped out a newer operation's entry"
        );

        drop(second);
        wait_until_cleared(&tracker, 1).await;
    }

    /// The exact interleaving a follow-up review flagged: a guarded
    /// operation's entry survives its own `clear_now()` because something is
    /// queued behind it, so a later plain `begin()` (the path
    /// `run_archive_deletion` uses) must stamp a fresh token - otherwise the
    /// original guard's still-pending deferred `Drop` cleanup would match the
    /// unchanged stale token and wipe out the new operation once it runs.
    #[tokio::test]
    async fn plain_begin_after_guarded_clear_is_immune_to_the_stale_guards_deferred_clear() {
        let tracker = RepoOpTracker::default();
        let guard = tracker
            .set_guarded(
                1,
                RepoOpKind::ServerSync,
                "server".to_owned(),
                TaskRegistry::default(),
            )
            .await;

        // A second operation queues behind the guarded one before it finishes.
        tracker.enqueue(1).await;

        // The guarded operation finishes and clears itself explicitly - but
        // the entry (and its now-stale token) survives because something is
        // still queued.
        guard.clear_now().await;
        assert!(tracker.get(1).await.is_none());

        // The queued operation transitions into the running slot via the
        // plain, non-guarded `begin()`.
        tracker
            .begin(1, RepoOpKind::DeleteArchive, "user".to_owned(), None)
            .await;
        assert_eq!(
            tracker.get(1).await.map(|op| op.kind),
            Some(RepoOpKind::DeleteArchive)
        );

        // The stale guard's deferred Drop cleanup fires with its now-stale
        // token and must not clobber the new operation.
        drop(guard);
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert_eq!(
            tracker.get(1).await.map(|op| op.kind),
            Some(RepoOpKind::DeleteArchive),
            "a stale guard's deferred clear wiped out a plain begin()'s active operation"
        );
    }

    /// Same interleaving as above but through `set()` - the path
    /// `break_lock` uses instead of `begin()`.
    #[tokio::test]
    async fn plain_set_after_guarded_clear_is_immune_to_the_stale_guards_deferred_clear() {
        let tracker = RepoOpTracker::default();
        let guard = tracker
            .set_guarded(
                1,
                RepoOpKind::ServerSync,
                "server".to_owned(),
                TaskRegistry::default(),
            )
            .await;
        tracker.enqueue(1).await;
        guard.clear_now().await;
        assert!(tracker.get(1).await.is_none());

        tracker
            .set(1, RepoOpKind::BreakLock, "admin".to_owned(), None)
            .await;
        assert_eq!(
            tracker.get(1).await.map(|op| op.kind),
            Some(RepoOpKind::BreakLock)
        );

        drop(guard);
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert_eq!(
            tracker.get(1).await.map(|op| op.kind),
            Some(RepoOpKind::BreakLock),
            "a stale guard's deferred clear wiped out a plain set()'s active operation"
        );
    }

    /// Mirrors `borg::GracefulChild`'s reaper registration: the guard's
    /// `Drop`-spawned cleanup task must be joinable via `task_registry`
    /// instead of being silently abandoned if the process exits right after
    /// `Drop` fires.
    #[tokio::test]
    async fn guard_drop_registers_its_cleanup_task_with_task_registry() {
        let tracker = RepoOpTracker::default();
        let task_registry = TaskRegistry::default();
        let guard = tracker
            .set_guarded(
                1,
                RepoOpKind::AgentBackup,
                "some-host".to_owned(),
                task_registry.clone(),
            )
            .await;

        drop(guard);

        let outstanding = task_registry
            .shutdown(std::time::Duration::from_secs(5))
            .await;
        assert_eq!(outstanding, 0);
        assert!(tracker.get(1).await.is_none());
    }

    /// Only an operation the agent itself drives makes it busy: a queued one
    /// has not started, and another agent's backup is not its own.
    #[tokio::test]
    async fn an_agent_is_busy_only_while_it_drives_an_operation() {
        let tracker = RepoOpTracker::default();
        tracker.enqueue(1).await;
        tracker
            .set(2, RepoOpKind::AgentBackup, "other-host".to_owned(), Some(2))
            .await;
        assert!(!tracker.agent_is_busy(1).await);

        tracker
            .set(1, RepoOpKind::AgentBackup, "gremlin".to_owned(), Some(1))
            .await;
        assert!(tracker.agent_is_busy(1).await);
        assert!(tracker.agent_is_busy(2).await);

        tracker.clear(1).await;
        assert!(!tracker.agent_is_busy(1).await);
    }
}
