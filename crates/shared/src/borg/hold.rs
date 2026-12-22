// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! A repository's place in the agent's operation queue, kept until the last
//! borg an operation started there has exited.

use std::sync::Arc;

use tokio::sync::OwnedSemaphorePermit;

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
    /// Only held: the permit returns to the queue when the last clone drops.
    _permit: Arc<OwnedSemaphorePermit>,
}

impl RepoHold {
    /// Shares `permit` with the borg children of the operation holding it.
    #[must_use]
    pub fn new(permit: OwnedSemaphorePermit) -> Self {
        Self {
            _permit: Arc::new(permit),
        }
    }

    /// Runs `operation` so that every [`super::GracefulChild`] it starts
    /// keeps this hold until that child has exited.
    pub async fn scope<F: Future>(self, operation: F) -> F::Output {
        HOLD.scope(self, operation).await
    }

    /// The hold of the operation running on this task, if it has one.
    pub(super) fn current() -> Option<Self> {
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
    async fn outside_a_scope_there_is_no_hold() {
        assert!(RepoHold::current().is_none());
    }
}
