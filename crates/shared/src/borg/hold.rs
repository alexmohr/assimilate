// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! A repository's place in the agent's operation queue, kept until the last
//! borg an operation started there has exited.

use std::{convert::Infallible, sync::Arc};

use tokio::sync::{OwnedSemaphorePermit, oneshot};

tokio::task_local! {
    static HOLD: RepoHold;
}

/// The permit of a repository's operation queue, shared between the
/// operation that took it and every borg child the operation starts.
///
/// A cancelled or timed-out operation ends at once, while the borg it started
/// may need until [`super::kill_escalation_delay`] and longer to stop, and
/// holds the repository lock until it does. Each [`super::GracefulChild`]
/// started inside [`Self::scope`] keeps a clone until its reaper has seen
/// borg exit, so the permit returns to the queue only then: the next queued
/// operation never races a dying borg for the lock.
#[derive(Clone)]
pub struct RepoHold {
    /// Only kept: it is let go of when the last clone drops.
    _held: Arc<Held>,
}

/// What a [`RepoHold`] keeps from the next operation, or from whoever waits.
enum Held {
    /// The permits of the queues the operation counts against.
    Queue { _permits: Vec<OwnedSemaphorePermit> },
    /// The hold it was made from, if any, and the other end of a
    /// [`HoldReleased`].
    Watched {
        _outer: Option<RepoHold>,
        _released: oneshot::Sender<Infallible>,
    },
}

/// Tells when every clone of a [`RepoHold::watched`] hold is gone.
pub struct HoldReleased(oneshot::Receiver<Infallible>);

impl HoldReleased {
    /// Waits until the hold is gone, and with it every borg that kept it.
    pub async fn wait(self) {
        // Nothing is ever sent: this ends when the sender is dropped.
        let _ = self.0.await;
    }
}

impl RepoHold {
    /// Shares `permit` with the borg children of the operation holding it.
    #[must_use]
    pub fn new(permit: OwnedSemaphorePermit) -> Self {
        Self::of_all(vec![permit])
    }

    /// Like [`Self::new`], for an operation counted against several limits:
    /// all of `permits` are kept, and returned, together.
    #[must_use]
    pub fn of_all(permits: Vec<OwnedSemaphorePermit>) -> Self {
        Self {
            _held: Arc::new(Held::Queue { _permits: permits }),
        }
    }

    /// A hold for a part of the current operation, which keeps the current
    /// hold too, and what tells when the part's last borg has exited.
    #[must_use]
    pub fn watched() -> (Self, HoldReleased) {
        let (sender, receiver) = oneshot::channel();
        let hold = Self {
            _held: Arc::new(Held::Watched {
                _outer: Self::current(),
                _released: sender,
            }),
        };
        (hold, HoldReleased(receiver))
    }

    /// Runs `operation` so that every [`super::GracefulChild`] it starts
    /// keeps this hold until that child has exited.
    pub async fn scope<F: Future>(self, operation: F) -> F::Output {
        HOLD.scope(self, operation).await
    }

    /// The hold of the operation running on this task, if it has one.
    #[must_use]
    pub fn current() -> Option<Self> {
        HOLD.try_with(Self::clone).ok()
    }
}

#[cfg(test)]
mod tests {
    use tokio::sync::Semaphore;

    use super::*;

    #[tokio::test]
    async fn the_permit_returns_once_every_clone_is_gone() {
        let queue = Arc::new(Semaphore::new(1));
        let hold = RepoHold::new(Arc::clone(&queue).acquire_owned().await.unwrap());

        let kept = hold
            .scope(async {
                assert_eq!(queue.available_permits(), 0);
                RepoHold::current()
            })
            .await
            .expect("the scope makes the hold current");
        assert_eq!(queue.available_permits(), 0, "a child still keeps it");

        drop(kept);
        assert_eq!(queue.available_permits(), 1);
    }

    #[tokio::test]
    async fn a_watched_hold_keeps_the_queue_closed_and_tells_when_it_is_gone() {
        let queue = Arc::new(Semaphore::new(1));
        let hold = RepoHold::new(Arc::clone(&queue).acquire_owned().await.unwrap());

        let (watched, released) = hold.scope(async { RepoHold::watched() }).await;
        let kept = watched.scope(async { RepoHold::current() }).await;
        let released = tokio::spawn(released.wait());
        tokio::task::yield_now().await;
        assert!(!released.is_finished(), "a child still keeps it");
        assert_eq!(queue.available_permits(), 0);

        drop(kept);
        released.await.unwrap();
        assert_eq!(queue.available_permits(), 1);
    }

    #[tokio::test]
    async fn outside_a_scope_there_is_no_hold() {
        assert!(RepoHold::current().is_none());
    }
}
