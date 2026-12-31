// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! How many run completions one agent connection may report. A completion
//! costs the server database work before it can even tell whether it matches
//! a run it is waiting for, so an agent that sends them in a loop is slowed
//! to a steady trickle; a real agent reports one per backup, check or verify
//! it was asked to run, plus a backup's canary, far below this.
//!
//! A backup's rejection or cancellation ends its run as well, and wakes every
//! caller that waits for one, so it is charged like a result.

use std::{fmt, time::Duration};

use tokio::time::Instant;

use crate::ws::registry::AwaitedResult;

/// Completions a connection may report in a burst.
pub(super) const COMPLETION_BURST: u32 = 30;

/// How often a connection earns room for one more completion once its burst
/// is used up.
pub(super) const COMPLETION_REFILL_INTERVAL: Duration = Duration::from_secs(2);

/// The kind of run a completion reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CompletionKind {
    /// A `BackupCompleted`.
    Backup,
    /// A `CheckCompleted`.
    Check,
    /// A `VerifyCompleted`.
    Verify,
    /// A `CanaryVerified`.
    Canary,
    /// A `BackupRejected`.
    Rejection,
    /// A `BackupCancelled`.
    Cancellation,
}

impl From<AwaitedResult> for CompletionKind {
    fn from(kind: AwaitedResult) -> Self {
        match kind {
            AwaitedResult::Check => Self::Check,
            AwaitedResult::Verify => Self::Verify,
            AwaitedResult::Canary => Self::Canary,
        }
    }
}

impl fmt::Display for CompletionKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Backup => f.write_str("backup"),
            Self::Check => f.write_str("check"),
            Self::Verify => f.write_str("verify"),
            Self::Canary => f.write_str("canary"),
            Self::Rejection => f.write_str("rejection"),
            Self::Cancellation => f.write_str("cancellation"),
        }
    }
}

/// Whether a completion is handled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Admission {
    /// Within the connection's budget: handle it.
    Admitted,
    /// Over the connection's budget: drop it.
    Throttled,
}

/// The completions one agent connection has room for: a token bucket of
/// [`COMPLETION_BURST`] that refills one every [`COMPLETION_REFILL_INTERVAL`].
#[derive(Debug)]
pub(super) struct CompletionBudget {
    available: u32,
    refilled_at: Instant,
    throttling: bool,
}

impl CompletionBudget {
    /// A full budget, for a connection that has just been opened.
    pub(super) fn new() -> Self {
        Self {
            available: COMPLETION_BURST,
            refilled_at: Instant::now(),
            throttling: false,
        }
    }

    /// Takes room for one completion of `kind`, if there is any. The first
    /// completion dropped after one was admitted is logged with the agent's
    /// id and hostname; the rest of that run of drops are not, so the log is
    /// not flooded either.
    pub(super) fn admit(
        &mut self,
        kind: CompletionKind,
        agent_id: i64,
        hostname: &str,
    ) -> Admission {
        self.refill();
        if let Some(left) = self.available.checked_sub(1) {
            self.available = left;
            self.throttling = false;
            return Admission::Admitted;
        }
        if !self.throttling {
            tracing::warn!(
                agent_id,
                hostname = %hostname,
                %kind,
                "agent is reporting completions faster than allowed; dropping them"
            );
        }
        self.throttling = true;
        Admission::Throttled
    }

    /// Adds the room earned since the last refill. Time that earned no whole
    /// completion is carried over, unless the budget is full again.
    fn refill(&mut self) {
        let now = Instant::now();
        let earned = now
            .duration_since(self.refilled_at)
            .as_nanos()
            .checked_div(COMPLETION_REFILL_INTERVAL.as_nanos())
            .map_or(0, |earned| u32::try_from(earned).unwrap_or(u32::MAX));
        if earned == 0 {
            return;
        }
        self.available = self.available.saturating_add(earned).min(COMPLETION_BURST);
        self.refilled_at = COMPLETION_REFILL_INTERVAL
            .checked_mul(earned)
            .and_then(|spent| self.refilled_at.checked_add(spent))
            .filter(|_| self.available < COMPLETION_BURST)
            .unwrap_or(now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn admit_all(budget: &mut CompletionBudget, count: u32) -> Vec<Admission> {
        (0..count)
            .map(|_| budget.admit(CompletionKind::Backup, 1, "host"))
            .collect()
    }

    #[tokio::test(start_paused = true)]
    async fn a_burst_is_admitted_and_the_next_completion_is_throttled() {
        let mut budget = CompletionBudget::new();
        assert!(
            admit_all(&mut budget, COMPLETION_BURST)
                .iter()
                .all(|admission| *admission == Admission::Admitted)
        );
        assert_eq!(
            budget.admit(CompletionKind::Check, 1, "host"),
            Admission::Throttled
        );
    }

    #[tokio::test(start_paused = true)]
    async fn room_comes_back_one_completion_per_interval() {
        let mut budget = CompletionBudget::new();
        admit_all(&mut budget, COMPLETION_BURST);

        tokio::time::advance(COMPLETION_REFILL_INTERVAL * 3).await;
        assert_eq!(
            admit_all(&mut budget, 4),
            vec![
                Admission::Admitted,
                Admission::Admitted,
                Admission::Admitted,
                Admission::Throttled
            ]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn an_idle_connection_saves_up_no_more_than_one_burst() {
        let mut budget = CompletionBudget::new();
        tokio::time::advance(COMPLETION_REFILL_INTERVAL * (COMPLETION_BURST * 10)).await;
        let admitted = admit_all(&mut budget, COMPLETION_BURST * 2)
            .into_iter()
            .filter(|admission| *admission == Admission::Admitted)
            .count();
        assert_eq!(admitted, usize::try_from(COMPLETION_BURST).unwrap());
    }

    #[tokio::test(start_paused = true)]
    async fn only_the_first_dropped_completion_of_a_run_is_logged() {
        let mut budget = CompletionBudget::new();
        admit_all(&mut budget, COMPLETION_BURST);
        let ((), logs) = crate::test_support::formatted_logs_while(async {
            admit_all(&mut budget, 3);
        })
        .await;
        assert_eq!(
            logs.matches("faster than allowed").count(),
            1,
            "logs: {logs}"
        );
        assert!(
            logs.contains("agent_id=1") && logs.contains("kind=backup"),
            "logs: {logs}"
        );
    }

    #[test]
    fn completion_kinds_read_as_the_run_they_report() {
        assert_eq!(CompletionKind::Backup.to_string(), "backup");
        assert_eq!(CompletionKind::Check.to_string(), "check");
        assert_eq!(CompletionKind::Verify.to_string(), "verify");
        assert_eq!(CompletionKind::Canary.to_string(), "canary");
        assert_eq!(CompletionKind::Rejection.to_string(), "rejection");
        assert_eq!(CompletionKind::Cancellation.to_string(), "cancellation");
    }

    #[test]
    fn an_awaited_result_is_charged_as_its_own_kind() {
        assert_eq!(
            CompletionKind::from(AwaitedResult::Check),
            CompletionKind::Check
        );
        assert_eq!(
            CompletionKind::from(AwaitedResult::Verify),
            CompletionKind::Verify
        );
        assert_eq!(
            CompletionKind::from(AwaitedResult::Canary),
            CompletionKind::Canary
        );
    }

    #[tokio::test(start_paused = true)]
    async fn verify_and_canary_results_draw_on_the_same_budget() {
        let mut budget = CompletionBudget::new();
        admit_all(&mut budget, COMPLETION_BURST);
        assert_eq!(
            budget.admit(CompletionKind::Verify, 1, "host"),
            Admission::Throttled
        );
        assert_eq!(
            budget.admit(CompletionKind::Canary, 1, "host"),
            Admission::Throttled
        );
    }
}
