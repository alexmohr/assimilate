// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Which schedules have a run that a tick started but that has not yet
//! attempted its first target.
//!
//! A run only moves its schedule's `next_run_at` on once its first target has
//! been attempted, and getting there can take hours: it may wait for a host to
//! wake, or for another run to release the repository lock. Each run is its own
//! task, so the tick that started it does not wait for that; instead the run
//! holds an [`InFlightClaim`] until then, and later ticks leave a schedule with
//! a claim alone rather than starting its still-due occurrence a second time.

use std::{
    collections::HashSet,
    sync::{Arc, Mutex, PoisonError},
};

use tokio::sync::oneshot;

/// The schedules that currently hold an [`InFlightClaim`].
#[derive(Clone, Debug, Default)]
pub struct InFlightSchedules(Arc<Mutex<HashSet<i64>>>);

impl InFlightSchedules {
    /// Claims `schedule_id` for a run that is about to start, or `None` if a
    /// run of it already holds the claim.
    pub(super) fn claim(&self, schedule_id: i64) -> Option<InFlightClaim> {
        self.ids().insert(schedule_id).then(|| InFlightClaim {
            schedules: self.clone(),
            schedule_id,
        })
    }

    /// Whether a run of `schedule_id` holds the claim right now.
    #[cfg(test)]
    pub(super) fn is_claimed(&self, schedule_id: i64) -> bool {
        self.ids().contains(&schedule_id)
    }

    fn ids(&self) -> std::sync::MutexGuard<'_, HashSet<i64>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// One schedule's claim; dropping it - whichever way the run ends - frees the
/// schedule for the next tick.
#[derive(Debug)]
pub(super) struct InFlightClaim {
    schedules: InFlightSchedules,
    schedule_id: i64,
}

impl Drop for InFlightClaim {
    fn drop(&mut self) {
        self.schedules.ids().remove(&self.schedule_id);
    }
}

/// Held by a run until its first target has been attempted: [`Self::signal`]
/// releases the run's claim, then tells whoever waits on the paired receiver.
#[derive(Debug)]
pub(super) struct FirstAttempt {
    claim: InFlightClaim,
    attempted: oneshot::Sender<()>,
}

impl FirstAttempt {
    pub(super) fn new(claim: InFlightClaim) -> (Self, oneshot::Receiver<()>) {
        let (attempted, rx) = oneshot::channel();
        (Self { claim, attempted }, rx)
    }

    /// Released before the receiver hears of it, so a caller woken by the
    /// signal already sees the schedule free.
    pub(super) fn signal(self) {
        let Self { claim, attempted } = self;
        drop(claim);
        // The receiver is gone once nobody waits for this run; nothing to tell.
        let _ = attempted.send(());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_schedule_cannot_be_claimed_twice() {
        let schedules = InFlightSchedules::default();
        let claim = schedules.claim(1).unwrap();

        assert!(schedules.claim(1).is_none());
        assert!(
            schedules.claim(2).is_some(),
            "another schedule is unaffected"
        );
        drop(claim);
    }

    #[test]
    fn dropping_the_claim_frees_the_schedule() {
        let schedules = InFlightSchedules::default();
        drop(schedules.claim(1).unwrap());

        assert!(!schedules.is_claimed(1));
        assert!(schedules.claim(1).is_some());
    }

    #[tokio::test]
    async fn the_signal_frees_the_schedule_before_it_is_heard() {
        let schedules = InFlightSchedules::default();
        let (first_attempt, rx) = FirstAttempt::new(schedules.claim(1).unwrap());
        assert!(schedules.is_claimed(1));

        first_attempt.signal();

        rx.await.unwrap();
        assert!(!schedules.is_claimed(1));
    }

    #[tokio::test]
    async fn a_run_that_ends_without_signalling_frees_the_schedule() {
        let schedules = InFlightSchedules::default();
        let (first_attempt, rx) = FirstAttempt::new(schedules.claim(1).unwrap());

        drop(first_attempt);

        assert!(rx.await.is_err(), "the waiter hears that the run is gone");
        assert!(!schedules.is_claimed(1));
    }

    #[test]
    fn a_signal_nobody_waits_for_still_frees_the_schedule() {
        let schedules = InFlightSchedules::default();
        let (first_attempt, rx) = FirstAttempt::new(schedules.claim(1).unwrap());
        drop(rx);

        first_attempt.signal();

        assert!(!schedules.is_claimed(1));
    }
}
