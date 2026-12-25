// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Lets one server backup run at a time, and lets it be stopped.

use std::sync::{Arc, Mutex, PoisonError};

use tokio_util::sync::CancellationToken;

/// The one server backup that may be running.
#[derive(Clone, Debug, Default)]
pub struct RunSlot {
    running: Arc<Mutex<Option<CancellationToken>>>,
}

/// A running server backup. The slot is free again once this is dropped.
#[derive(Debug)]
pub struct RunHandle {
    slot: RunSlot,
    token: CancellationToken,
}

impl RunSlot {
    fn lock(&self) -> std::sync::MutexGuard<'_, Option<CancellationToken>> {
        self.running.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes the slot, unless a backup is running. The run stops along with
    /// `shutdown`.
    #[must_use]
    pub fn try_start(&self, shutdown: &CancellationToken) -> Option<RunHandle> {
        let mut running = self.lock();
        if running.is_some() {
            return None;
        }
        let token = shutdown.child_token();
        *running = Some(token.clone());
        Some(RunHandle {
            slot: self.clone(),
            token,
        })
    }

    /// Whether a backup is running.
    #[must_use]
    pub fn is_running(&self) -> bool {
        self.lock().is_some()
    }

    /// Stops the running backup. Returns whether there was one.
    #[must_use]
    pub fn cancel(&self) -> bool {
        self.lock()
            .as_ref()
            .inspect(|token| token.cancel())
            .is_some()
    }
}

impl RunHandle {
    /// Fires once the backup should stop.
    #[must_use]
    pub const fn token(&self) -> &CancellationToken {
        &self.token
    }
}

impl Drop for RunHandle {
    fn drop(&mut self) {
        *self.slot.lock() = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_backup_runs_at_a_time_and_can_be_stopped() {
        let slot = RunSlot::default();
        let shutdown = CancellationToken::new();
        assert!(!slot.cancel(), "nothing to stop");

        let run = slot.try_start(&shutdown).unwrap();
        assert!(slot.is_running());
        assert!(slot.try_start(&shutdown).is_none());
        assert!(slot.cancel());
        assert!(run.token().is_cancelled());
        assert!(!shutdown.is_cancelled());

        drop(run);
        assert!(!slot.is_running());
        let next = slot.try_start(&shutdown).unwrap();
        assert!(!next.token().is_cancelled());
        shutdown.cancel();
        assert!(next.token().is_cancelled());
    }
}
