// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The backup runs this agent process still holds, named in every `Hello` so
//! the server can close a run it thinks is going on but nothing here will
//! ever report.
//!
//! A run is held from the moment its `RunBackupNow` is queued until its
//! result is written to the server: a result that finished while the
//! connection was down waits in the outbound queue and is sent after the
//! next `Hello`, so the run must still be listed there.

use std::{
    collections::BTreeSet,
    sync::{Arc, Mutex, PoisonError},
};

use shared::protocol::AgentToServer;

/// The run ids this process holds. Cheap to clone; every clone shares them.
#[derive(Debug, Clone, Default)]
pub struct RunningBackups {
    ids: Arc<Mutex<BTreeSet<String>>>,
}

impl RunningBackups {
    /// Holds `run_id` until the returned guard is dropped, or, once
    /// [`RunHold::await_delivery`] was called on it, until its result is
    /// sent.
    #[must_use]
    pub fn hold(&self, run_id: String) -> RunHold {
        self.lock().insert(run_id.clone());
        RunHold {
            backups: self.clone(),
            run_id,
            until_delivered: false,
        }
    }

    /// The run ids held now, in order.
    #[must_use]
    pub fn snapshot(&self) -> Vec<String> {
        self.lock().iter().cloned().collect()
    }

    /// Lets go of the run whose result `message` carries, now that it was
    /// written to the server.
    pub fn sent(&self, message: &AgentToServer) {
        if let AgentToServer::BackupCompleted { report, .. } = message
            && let Some(run_id) = &report.run_id
        {
            self.lock().remove(run_id);
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeSet<String>> {
        // A set of strings cannot be left half-updated by a panic.
        self.ids.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Holds one run in [`RunningBackups`].
#[derive(Debug)]
pub struct RunHold {
    backups: RunningBackups,
    run_id: String,
    until_delivered: bool,
}

impl RunHold {
    /// Keeps the run held after this guard is dropped, until
    /// [`RunningBackups::sent`] sees its result go out. Called once the
    /// result is queued.
    pub fn await_delivery(mut self) {
        self.until_delivered = true;
    }
}

impl Drop for RunHold {
    fn drop(&mut self) {
        // A run that ended without a result (it was cancelled) is over at
        // once. One whose result is queued may already have been sent, and
        // let go of, before this ran.
        if !self.until_delivered {
            self.backups.lock().remove(&self.run_id);
        }
    }
}

#[cfg(test)]
mod tests {
    use shared::{time::Timestamp, types::RepoId};

    use super::*;
    use crate::executor::make_failed_report;

    fn completed(run_id: &str) -> AgentToServer {
        AgentToServer::BackupCompleted {
            report: make_failed_report(
                RepoId(1),
                None,
                Timestamp::now(),
                "failed".to_owned(),
                Some(run_id.to_owned()),
                None,
            ),
            warning_kind: shared::types::BackupWarningKind::General,
        }
    }

    #[test]
    fn a_run_is_held_until_its_guard_drops_without_a_result() {
        let backups = RunningBackups::default();
        let hold = backups.hold("run-a".to_owned());
        let other = backups.hold("run-b".to_owned());

        assert_eq!(backups.snapshot(), ["run-a", "run-b"]);
        drop(hold);
        assert_eq!(backups.snapshot(), ["run-b"]);
        drop(other);
        assert_eq!(backups.snapshot(), Vec::<String>::new());
    }

    #[test]
    fn a_finished_run_is_held_until_its_result_is_sent() {
        let backups = RunningBackups::default();
        backups.hold("run-a".to_owned()).await_delivery();

        assert_eq!(backups.snapshot(), ["run-a"]);
        backups.sent(&completed("other"));
        backups.sent(&AgentToServer::Pong);
        assert_eq!(backups.snapshot(), ["run-a"]);
        backups.sent(&completed("run-a"));
        assert_eq!(backups.snapshot(), Vec::<String>::new());
    }

    #[test]
    fn a_result_sent_before_the_run_marked_it_queued_is_not_held_again() {
        let backups = RunningBackups::default();
        let hold = backups.hold("run-a".to_owned());

        backups.sent(&completed("run-a"));
        hold.await_delivery();

        assert_eq!(backups.snapshot(), Vec::<String>::new());
    }
}
