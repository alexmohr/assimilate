// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Deleting the checkpoint archive of a cancelled `borg create` that streamed
//! database dumps.
//!
//! A cancel drops the backup where it stands. borg gets SIGTERM and the dumps
//! end with it, but a checkpoint borg committed earlier stays in the
//! repository, maybe holding a truncated dump. Nothing is left running to
//! delete it, so [`CheckpointCleanup`] does when it is dropped.

use shared::borg::{HoldReleased, RepoHold};

use super::{BackupEngine, BackupTarget};

/// Deletes the checkpoint of an archive in the background when dropped while
/// armed, once the borg that wrote it has exited and let go of its lock.
pub(super) struct CheckpointCleanup<'a> {
    engine: &'a BackupEngine,
    target: &'a BackupTarget,
    archive_name: &'a str,
    /// The backup's place in the repository's queue: the next operation there
    /// waits for the cleanup too.
    queue: Option<RepoHold>,
    /// Tells when borg has exited; `None` when not armed.
    borg_gone: Option<HoldReleased>,
}

impl<'a> CheckpointCleanup<'a> {
    /// The cleanup for `archive_name`, armed if it `holds_dumps`, and the hold
    /// to run its `borg create` in the scope of.
    pub(super) fn new(
        engine: &'a BackupEngine,
        target: &'a BackupTarget,
        archive_name: &'a str,
        holds_dumps: bool,
    ) -> (Self, RepoHold) {
        let (hold, borg_gone) = RepoHold::watched();
        let cleanup = Self {
            engine,
            target,
            archive_name,
            queue: RepoHold::current(),
            borg_gone: holds_dumps.then_some(borg_gone),
        };
        (cleanup, hold)
    }

    /// The backup was not cancelled: whoever saw how it ended does the rest.
    pub(super) fn disarm(mut self) {
        self.borg_gone = None;
    }
}

impl Drop for CheckpointCleanup<'_> {
    fn drop(&mut self) {
        let Some(borg_gone) = self.borg_gone.take() else {
            return;
        };
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            tracing::warn!(
                "the agent stopped during the backup; the repository may hold {}.checkpoint with \
                 a truncated database dump",
                self.archive_name
            );
            return;
        };
        let engine = self.engine.clone();
        let target = self.target.clone();
        let archive_name = self.archive_name.to_owned();
        let queue = self.queue.take();
        let cleanup = async move {
            borg_gone.wait().await;
            let delete = engine.delete_checkpoint(&target, &archive_name);
            match queue {
                Some(queue) => queue.scope(delete).await,
                None => delete.await,
            }
        };
        self.engine.task_registry.register(runtime.spawn(cleanup));
    }
}
