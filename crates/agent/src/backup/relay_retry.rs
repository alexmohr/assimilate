// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Telling a borg step that failed because the server's SSH relay went away
//! from one that failed on its own, and trying the step again once the agent
//! is back in touch with the server.
//!
//! borg logs in to the repository host with the server's key, which ssh
//! borrows through the relay over the agent's connection. When that
//! connection drops (the server or its reverse proxy restarts), a login in
//! progress finds no key and fails with `Permission denied (publickey)`.
//! Nothing is wrong with the key, so the step is tried again once the agent
//! has reconnected, rather than the whole run failing until the next
//! schedule.

use std::{fmt, future::Future, time::Duration};

use tracing::{info, warn};

use super::{BackupEngine, BackupError, BackupTarget};
use crate::ssh_forward::RelayLosses;

/// A borg command of a backup run that logs in to the repository host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BorgStep {
    Create,
    SetAside,
    CanaryCheck,
    Prune,
    Compact,
}

impl fmt::Display for BorgStep {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Create => "create",
            Self::SetAside => "rename (incomplete archive)",
            Self::CanaryCheck => "extract (canary check)",
            Self::Prune => "prune",
            Self::Compact => "compact",
        })
    }
}

/// How often, and after how long, a step the relay failed is tried again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RelayRetry {
    /// How many times a step is tried again.
    pub retries: u32,
    /// How long to wait before the first retry, and how much longer before
    /// each one after it. The agent may not have noticed its connection
    /// dropping yet, so it is not enough to see it connected.
    pub settle: Duration,
    /// How long to wait for the agent to reconnect before each retry.
    pub reconnect_timeout: Duration,
}

impl Default for RelayRetry {
    fn default() -> Self {
        Self {
            retries: 3,
            settle: Duration::from_secs(5),
            reconnect_timeout: Duration::from_mins(10),
        }
    }
}

/// What to do once a step has run.
pub(super) enum Next<T> {
    /// It is over: this is its outcome.
    Done(Result<T, BackupError>),
    /// The relay failed it and the agent is back in touch: run it again.
    Retry,
}

/// The tries of one step, telling whether a failed one is tried again.
pub(super) struct RelayAttempts<'a> {
    engine: &'a BackupEngine,
    losses: Option<&'a RelayLosses>,
    step: BorgStep,
    retries: u32,
}

/// Relay losses counted before a try, to tell whether any happened during it.
#[derive(Debug, Clone, Copy)]
pub(super) struct Mark(u64);

impl RelayAttempts<'_> {
    /// Marks the start of a try.
    pub(super) fn mark(&self) -> Mark {
        Mark(self.losses.map_or(0, RelayLosses::count))
    }

    /// Whether the try started at `mark` lost a relay connection.
    fn lost_since(&self, mark: Mark) -> bool {
        self.losses.is_some_and(|losses| losses.count() > mark.0)
    }

    /// Settles the try started at `mark` that ended with `result`: a borg
    /// failure while a relay connection was lost is tried again once the
    /// agent has reconnected, as long as retries are left; one that cannot
    /// be tried again reads as [`BackupError::RelayLost`], whatever borg
    /// itself said.
    pub(super) async fn next<T>(&mut self, result: Result<T, BackupError>, mark: Mark) -> Next<T> {
        let error = match result {
            Ok(value) => return Next::Done(Ok(value)),
            Err(error) => error,
        };
        if !matches!(error, BackupError::BorgFailed(_)) || !self.lost_since(mark) {
            return Next::Done(Err(error));
        }
        let step = self.step;
        let tries = self.retries.saturating_add(1);
        // borg's own message blames the key, so it stays out of the report.
        warn!(
            %step,
            borg_error = %error,
            "borg {step} failed: the connection to the server's SSH relay was lost while it \
             logged in"
        );
        let policy = self.engine.relay_retry;
        if self.retries >= policy.retries {
            return Next::Done(Err(BackupError::RelayLost { step, tries }));
        }
        self.retries = tries;
        tokio::time::sleep(policy.settle.saturating_mul(tries)).await;
        if let Some(link) = &self.engine.server_link
            && !link.wait_up(policy.reconnect_timeout).await
        {
            warn!(%step, "the agent did not reconnect to the server in time; not retrying");
            return Next::Done(Err(BackupError::RelayLost { step, tries }));
        }
        info!(%step, retry = tries, of = policy.retries, "retrying borg {step}");
        Next::Retry
    }
}

impl BackupEngine {
    /// The tries of `step` against `target`'s repository.
    pub(super) fn relay_attempts<'a>(
        &'a self,
        target: &'a BackupTarget,
        step: BorgStep,
    ) -> RelayAttempts<'a> {
        RelayAttempts {
            engine: self,
            losses: target.relay_losses.as_ref(),
            step,
            retries: 0,
        }
    }

    /// Runs `step`, trying it again as long as the relay fails it.
    pub(super) async fn retrying_relay_losses<T, F, Fut>(
        &self,
        target: &BackupTarget,
        step: BorgStep,
        run: F,
    ) -> Result<T, BackupError>
    where
        F: Fn() -> Fut,
        Fut: Future<Output = Result<T, BackupError>>,
    {
        let mut attempts = self.relay_attempts(target, step);
        loop {
            let mark = attempts.mark();
            let result = run().await;
            match attempts.next(result, mark).await {
                Next::Done(result) => return result,
                Next::Retry => {}
            }
        }
    }
}
