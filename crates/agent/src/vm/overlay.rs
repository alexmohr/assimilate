// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The temporary external snapshot a fallback copy of a running domain is
//! taken from, and getting the domain off it again.
//!
//! While the snapshot exists the guest writes to an overlay beside the image
//! being copied. Everything it writes from then on is only in that overlay, so
//! two things must hold however the run ends: the overlay is merged back with
//! `blockcommit`, and its file is never deleted before libvirt confirms that
//! nothing uses it any more.
//!
//! The snapshot therefore belongs to a task of its own rather than to the run.
//! A cancelled backup, the snapshot timeout and a stopping agent all drop the
//! run's future, and a dropped future cannot await anything. The task notices
//! the drop and merges the overlays all the same. It also sees a
//! `snapshot-create-as` through to its end: killing the `virsh` that waits for
//! one does not stop libvirt from taking it, and a snapshot taken after the
//! clean-up had looked would strand the domain.

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    str::FromStr,
    sync::Arc,
};

use shared::task_registry::TaskRegistry;
use tokio::sync::{OwnedMutexGuard, oneshot};
use tracing::{info, warn};

use super::{BlockDevice, OWNED_PREFIX, VmError, parse_block_devices, tool::Virsh};

/// Keeps every other run away from one domain. The task that owns a snapshot
/// holds one too, so the next run waits for an interrupted one's clean-up
/// instead of racing it.
pub(super) type DomainHold = Arc<OwnedMutexGuard<()>>;

/// The name of the snapshot a run started at `stamp` takes. The overlay files
/// end in it, which is how a later run recognises one left behind.
pub(super) fn snapshot_name(stamp: &str) -> String {
    format!("{OWNED_PREFIX}-tmp-{stamp}")
}

/// Whether `path` is an overlay of a snapshot this agent took. Matches the
/// names libvirt generated for the snapshots of older agents
/// (`vm.assimilate-tmp-<stamp>` for `vm.qcow2`) as well as the ones the agent
/// picks itself.
pub(super) fn is_overlay(path: &Path) -> bool {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    name.rsplit_once(&format!(".{}", snapshot_name("")))
        .is_some_and(|(image, stamp)| {
            !image.is_empty()
                && !stamp.is_empty()
                && stamp.chars().all(|c| c.is_ascii_alphanumeric())
        })
}

/// Which definition of a domain `domblklist` reads.
#[derive(Debug, Clone, Copy)]
enum Definition {
    /// The one in effect: the running one for a running domain.
    Current,
    /// The one the domain starts from next time.
    Persistent,
}

/// The kind of block job `virsh blockjob --raw` reports for a disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BlockJob {
    /// An active layer being merged into the image below it.
    ActiveCommit,
    /// No job, or one of another kind.
    Other,
}

impl BlockJob {
    /// Reads the kind out of `virsh blockjob --raw`, which prints nothing for
    /// a disk without a job. `--info` is no use here: it prints to the
    /// standard error, as progress.
    fn of(raw: &str) -> Self {
        raw.lines()
            .find_map(|line| line.trim().strip_prefix("type="))
            .and_then(|kind| Self::from_str(kind).ok())
            .unwrap_or(Self::Other)
    }
}

impl FromStr for BlockJob {
    type Err = std::convert::Infallible;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Ok(match text.trim() {
            "Active Block Commit" => Self::ActiveCommit,
            _ => Self::Other,
        })
    }
}

/// The disks a snapshot covers.
pub(super) struct SnapshotPlan {
    /// The snapshot's name.
    pub(super) name: String,
    /// The target of each disk to snapshot, and the overlay file it moves to.
    pub(super) overlays: Vec<(String, PathBuf)>,
    /// The targets libvirt must leave out. Without saying so it would
    /// snapshot every writable device, including ones this run neither copies
    /// nor knows it has to merge.
    pub(super) excluded: Vec<String>,
}

impl SnapshotPlan {
    /// The `--diskspec` values libvirt reads. A comma separates the options in
    /// one, and virsh reads a doubled comma as a comma in the value.
    fn diskspecs(&self) -> Vec<String> {
        self.overlays
            .iter()
            .map(|(target, overlay)| {
                let file = overlay.to_string_lossy().replace(',', ",,");
                format!("{target},snapshot=external,file={file}")
            })
            .chain(
                self.excluded
                    .iter()
                    .map(|target| format!("{target},snapshot=no")),
            )
            .collect()
    }
}

/// One domain and the `virsh` to reach it with.
struct Overlays {
    virsh: Virsh,
    domain: String,
}

impl Overlays {
    /// The block devices of the domain, as `definition` has them.
    async fn devices(&self, definition: Definition) -> Result<Vec<BlockDevice>, VmError> {
        let listed = match definition {
            Definition::Current => {
                self.virsh
                    .call(&["domblklist", "--details", &self.domain])
                    .await
            }
            Definition::Persistent => {
                self.virsh
                    .call(&["domblklist", "--details", &self.domain, "--inactive"])
                    .await
            }
        };
        listed.map(|output| parse_block_devices(&output))
    }

    /// Takes the snapshot, freezing the guest's file systems when its guest
    /// agent can. `wanted` says whether the run is still there to use it.
    async fn create(&self, plan: &SnapshotPlan, wanted: impl Fn() -> bool) -> Result<(), VmError> {
        let specs = plan.diskspecs();
        let mut args = vec![
            "snapshot-create-as",
            "--domain",
            &self.domain,
            "--name",
            &plan.name,
            "--disk-only",
            "--atomic",
            "--no-metadata",
        ];
        args.extend(specs.iter().flat_map(|spec| ["--diskspec", spec]));

        let quiesced = [args.as_slice(), &["--quiesce"]].concat();
        let Err(refused) = self.virsh.call(&quiesced).await else {
            return Ok(());
        };
        if !wanted() {
            return Err(refused);
        }
        // No guest agent to freeze the file systems: the copy is
        // crash-consistent, which is what a hard reset would leave behind.
        self.virsh.call(&args).await?;
        let domain = &self.domain;
        info!(domain, "snapshot taken without guest agent quiesce");
        Ok(())
    }

    /// Merges every overlay of this agent's the domain runs on back into the
    /// image below it, and reports the first one that could not be.
    ///
    /// Goes by what the domain runs on rather than by what a run remembers, so
    /// it does the same for a run that was cancelled at any point, for a
    /// snapshot an earlier agent left behind, and for several stacked on one
    /// disk.
    async fn merge_all(&self) -> Result<(), VmError> {
        let mut failed = BTreeSet::new();
        let mut first_error = None;
        loop {
            let next = self
                .devices(Definition::Current)
                .await?
                .into_iter()
                .filter(|device| !failed.contains(&device.target))
                .find_map(|device| {
                    let overlay = device.source.filter(|source| is_overlay(source))?;
                    Some((device.target, overlay))
                });
            let Some((target, overlay)) = next else {
                break;
            };
            if let Err(error) = self.merge(&target, &overlay).await {
                let domain = &self.domain;
                warn!(
                    domain,
                    target,
                    %error,
                    "could not merge the temporary snapshot overlay"
                );
                failed.insert(target);
                first_error.get_or_insert(error);
            }
        }
        first_error.map_or(Ok(()), Err)
    }

    /// Merges one overlay back and deletes its file.
    async fn merge(&self, target: &str, overlay: &Path) -> Result<(), VmError> {
        let stranded = |error: &VmError| {
            VmError::Job(format!(
                "disk {target} of {domain} still runs on the temporary snapshot overlay {}, which \
                 could not be merged back: {error}. Do not delete that file, it holds what the \
                 guest wrote since. The next run tries again; to merge it by hand, run `virsh \
                 blockcommit {domain} {target} --active --pivot --wait --shallow`.",
                overlay.display(),
                domain = self.domain,
            ))
        };

        if let Err(error) = self.commit(target, overlay).await {
            // An agent killed during `blockcommit` leaves libvirt's job
            // behind, finished but never pivoted, and it blocks a new one.
            // Aborting it keeps the disk on the overlay with nothing lost.
            if !self.abort_commit(target).await {
                return Err(stranded(&error));
            }
            self.commit(target, overlay)
                .await
                .map_err(|error| stranded(&error))?;
        }
        self.remove_merged(target, overlay).await
    }

    /// Merges the overlay into the image directly below it and moves the
    /// domain back to that image.
    ///
    /// `--shallow` is what keeps the merge to that one step. Without it
    /// libvirt merges down to the bottom of the backing chain, which for a
    /// linked clone writes the clone into the template it was made from and
    /// leaves the domain running on it. `--top` makes libvirt refuse when the
    /// overlay is not what the disk runs on after all.
    async fn commit(&self, target: &str, overlay: &Path) -> Result<(), VmError> {
        self.virsh
            .call(&[
                "blockcommit",
                &self.domain,
                target,
                "--active",
                "--pivot",
                "--wait",
                "--shallow",
                "--top",
                &overlay.to_string_lossy(),
            ])
            .await
            .map(drop)
    }

    /// Aborts the disk's block job if it is an active commit, and says
    /// whether it did.
    async fn abort_commit(&self, target: &str) -> bool {
        let job = self
            .virsh
            .call(&["blockjob", &self.domain, target, "--raw"])
            .await
            .ok()
            .map(|raw| BlockJob::of(&raw));
        job == Some(BlockJob::ActiveCommit)
            && self
                .virsh
                .call(&["blockjob", &self.domain, target, "--abort"])
                .await
                .is_ok()
    }

    /// Deletes an overlay that was merged, once libvirt confirms that the
    /// domain neither runs on it nor would start from it. Until then the file
    /// may hold the only copy of what the guest wrote, so any doubt keeps it.
    async fn remove_merged(&self, target: &str, overlay: &Path) -> Result<(), VmError> {
        let uses =
            |devices: &[BlockDevice]| devices.iter().any(|d| d.source.as_deref() == Some(overlay));

        let current = self.devices(Definition::Current).await?;
        let pivoted = current
            .iter()
            .any(|device| device.target == target && device.source.is_some())
            && !uses(&current);
        if !pivoted || uses(&self.devices(Definition::Persistent).await?) {
            return Err(VmError::Job(format!(
                "libvirt reported the temporary snapshot overlay {} of {} disk {target} as \
                 merged, but the domain still uses it, so the file was kept",
                overlay.display(),
                self.domain,
            )));
        }
        if let Err(error) = super::remove_if_present(overlay).await {
            let (domain, overlay) = (&self.domain, overlay.display());
            warn!(
                domain,
                target,
                %overlay,
                %error,
                "the merged snapshot overlay is no longer used but could not be deleted"
            );
        }
        Ok(())
    }
}

/// Runs `work` to its end whether or not anyone still waits for the result.
fn detached<T: Send + 'static>(
    registry: &TaskRegistry,
    work: impl Future<Output = T> + Send + 'static,
) -> oneshot::Receiver<T> {
    let (finished, result) = oneshot::channel();
    registry.register(tokio::spawn(async move {
        let _ = finished.send(work.await);
    }));
    result
}

/// The error for a detached task that ended without a result, which only a
/// runtime shutting down can cause.
fn interrupted(domain: &str) -> VmError {
    VmError::Job(format!(
        "the agent stopped before the temporary snapshot of {domain} was dealt with; the next run \
         merges it back"
    ))
}

/// Merges the overlays an earlier run left the domain on, seen through to its
/// end even when the waiting run is dropped.
pub(super) async fn recover(virsh: Virsh, domain: &str, hold: DomainHold) -> Result<(), VmError> {
    let registry = virsh.task_registry.clone();
    let overlays = Overlays {
        virsh,
        domain: domain.to_owned(),
    };
    detached(&registry, async move {
        let merged = overlays.merge_all().await;
        drop(hold);
        merged
    })
    .await
    .map_err(|_| interrupted(domain))?
}

/// A snapshot that is in place. Its overlays are merged back by
/// [`Self::merge`], or as soon as this is dropped.
pub(super) struct TemporarySnapshot {
    domain: String,
    /// Dropping it is what tells the owning task to merge.
    in_use: oneshot::Sender<()>,
    merged: oneshot::Receiver<Result<(), VmError>>,
}

impl TemporarySnapshot {
    /// Moves the domain onto the overlays of `plan`.
    pub(super) async fn take(
        virsh: Virsh,
        domain: &str,
        plan: SnapshotPlan,
        hold: DomainHold,
    ) -> Result<Self, VmError> {
        let registry = virsh.task_registry.clone();
        let overlays = Overlays {
            virsh,
            domain: domain.to_owned(),
        };
        let (created, taken) = oneshot::channel();
        let (in_use, released) = oneshot::channel::<()>();

        let merged = detached(&registry, async move {
            let outcome = match overlays.create(&plan, || !created.is_closed()).await {
                Ok(()) => {
                    if created.send(Ok(())).is_ok() {
                        // Nothing is ever sent: this ends when the run lets go.
                        let _ = released.await;
                    }
                    overlays.merge_all().await
                }
                Err(error) => {
                    // `virsh` can lose its connection after libvirt took the
                    // snapshot, so a failure does not prove there is none.
                    let merged = overlays.merge_all().await;
                    let _ = created.send(Err(error));
                    merged
                }
            };
            drop(hold);
            outcome
        });

        taken.await.map_err(|_| interrupted(domain))??;
        Ok(Self {
            domain: domain.to_owned(),
            in_use,
            merged,
        })
    }

    /// Moves the domain back to its own images.
    pub(super) async fn merge(self) -> Result<(), VmError> {
        drop(self.in_use);
        self.merged.await.map_err(|_| interrupted(&self.domain))?
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_this_agents_overlays_are_recognised() {
        let overlay = |path: &str| is_overlay(Path::new(path));

        assert!(overlay("/img/vm.raw.assimilate-tmp-20260914T104620633Z"));
        // The name libvirt generated for older agents.
        assert!(overlay("/img/vm.assimilate-tmp-20260914T104620633Z"));

        assert!(!overlay("/img/vm.qcow2"));
        assert!(!overlay("/img/vm.assimilate-tmp-"));
        assert!(!overlay("/img/vm.assimilate-tmp-backup.qcow2"));
        assert!(!overlay("/img/vm.snap1"));
        assert!(!overlay("/img.assimilate-tmp-20260914T104620633Z/vm.qcow2"));
    }

    #[test]
    fn a_plan_names_the_overlay_of_every_disk_and_leaves_the_rest_out() {
        let plan = SnapshotPlan {
            name: snapshot_name("1"),
            overlays: vec![("vda".to_owned(), PathBuf::from("/img/a,b.assimilate-tmp-1"))],
            excluded: vec!["sda".to_owned()],
        };
        assert_eq!(
            plan.diskspecs(),
            vec![
                "vda,snapshot=external,file=/img/a,,b.assimilate-tmp-1",
                "sda,snapshot=no"
            ]
        );
    }

    #[test]
    fn an_interrupted_clean_up_names_the_domain_and_who_finishes_it() {
        let error = interrupted("web01").to_string();
        assert!(
            error.contains("web01") && error.contains("next run"),
            "{error}"
        );
    }

    #[test]
    fn only_an_active_commit_counts_as_one() {
        assert_eq!(
            BlockJob::of(" type=Active Block Commit\n bandwidth=0\n cur=1\n end=1\n"),
            BlockJob::ActiveCommit
        );
        assert_eq!(BlockJob::of(" type=Block Copy\n"), BlockJob::Other);
        assert_eq!(BlockJob::of(""), BlockJob::Other);
    }
}
