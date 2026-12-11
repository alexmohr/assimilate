// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Undoing a backup job whose run ends before the chain records it.
//!
//! `backup-begin` creates the run's checkpoint the moment the job starts, but
//! the images the job writes only join the chain once it has completed. A run
//! that fails or is dropped in between - a cancelled backup, the snapshot
//! timeout, an agent shutting down - would otherwise leave libvirt with a
//! checkpoint the chain knows nothing about. The next increment is taken from
//! the newest checkpoint, so it would carry only what changed since this one,
//! and every block that changed before it would be missing from the chain
//! without any error at restore time.

use std::path::PathBuf;

use futures_util::future::OptionFuture;

use super::tool::Virsh;

/// A started backup job, undone unless [`Self::finished`] is called: the job
/// is aborted, its checkpoint deleted and the files it wrote removed. That
/// brings libvirt back to the checkpoint the chain ends at, so the next run
/// can continue the chain from there.
///
/// An undo that does not get to run, or does not fully succeed - the agent
/// was killed, libvirt would not delete the checkpoint - is caught by the
/// next run instead, which only continues a chain whose recorded checkpoint
/// is still the newest one.
pub(super) struct UnfinishedJob {
    work: Option<Undo>,
}

/// What undoing a job takes, owned so it can run after the run is gone.
struct Undo {
    virsh: Virsh,
    domain: String,
    checkpoint: String,
    files: Vec<PathBuf>,
}

impl Undo {
    async fn run(self) {
        // A job that already ended makes this fail, which is fine: there is
        // nothing left to stop.
        let _ = self.virsh.call(&["domjobabort", &self.domain]).await;
        self.virsh
            .delete_checkpoint(&self.domain, &self.checkpoint)
            .await;
        for file in &self.files {
            let _ = tokio::fs::remove_file(file).await;
        }
    }
}

impl UnfinishedJob {
    /// Tracks the job that created `checkpoint` on `domain` and writes
    /// `files`: its images and the XML it was started from.
    pub(super) fn new(virsh: Virsh, domain: &str, checkpoint: &str, files: Vec<PathBuf>) -> Self {
        Self {
            work: Some(Undo {
                virsh,
                domain: domain.to_owned(),
                checkpoint: checkpoint.to_owned(),
                files,
            }),
        }
    }

    /// Undoes the job now, for a run that failed on its own terms.
    pub(super) async fn discard(mut self) {
        OptionFuture::from(self.work.take().map(Undo::run)).await;
    }

    /// Leaves the job's checkpoint and files alone: they are about to be
    /// recorded, or no job started that could have written them.
    pub(super) fn finished(mut self) {
        self.work = None;
    }
}

impl Drop for UnfinishedJob {
    fn drop(&mut self) {
        let Some(work) = self.work.take() else {
            return;
        };
        // Only a dropped run gets here. Without a runtime nothing can be
        // undone, and the next run's check of the recorded checkpoint is what
        // keeps the chain whole.
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let registry = work.virsh.task_registry.clone();
        registry.register(handle.spawn(work.run()));
    }
}

#[cfg(test)]
mod tests {
    use shared::task_registry::TaskRegistry;

    use super::*;

    /// A job dropped once its runtime is gone cannot be undone from there:
    /// its files stay, and the next run's check of the recorded checkpoint
    /// is what keeps the chain whole.
    #[test]
    fn a_job_dropped_without_a_runtime_is_left_for_the_next_run() {
        // Only for the file system: the job is dropped outside `block_on`,
        // where no runtime is current.
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("runtime");
        let dir = tempfile::tempdir().expect("tempdir");
        let image = dir.path().join("vda.20260914T104620633Z.qcow2");
        runtime
            .block_on(tokio::fs::write(&image, b"partial"))
            .expect("image");
        let registry = TaskRegistry::default();

        drop(UnfinishedJob::new(
            Virsh {
                binary: PathBuf::from("virsh"),
                extra_env: Vec::new(),
                task_registry: registry.clone(),
            },
            "web01",
            "assimilate-20260914T104620633Z",
            vec![image.clone()],
        ));

        assert!(
            runtime
                .block_on(tokio::fs::try_exists(&image))
                .expect("stat"),
            "nothing can be undone without a runtime"
        );
        assert_eq!(registry.pending_count(), 0);
    }
}
