// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Staging of libvirt/QEMU domains into a directory before a backup, so the
//! host's virtual machines end up in the archive as ordinary files.
//!
//! A running domain whose disks are all qcow2 goes through libvirt's
//! incremental backup API: the first run writes a full image and creates a
//! checkpoint, every later run writes only the clusters that changed since the
//! previous checkpoint. A domain that cannot do that is copied in full from a
//! temporary external snapshot, and a shut off domain is copied directly and
//! skipped entirely while its disks are unchanged.
//!
//! Every domain gets a budget below the staging directory. A chain that would
//! outgrow it is replaced by a new full image, which reclaims the increments;
//! a full image that cannot fit is refused before anything is deleted, so the
//! previous chain stays restorable.
//!
//! The filesystem under the staging directory is watched as well as the
//! budgets, see [`space`]: a run that would not fit on it gives back the
//! previous chain first or is refused, and a job that is filling it is
//! aborted before the disk is full.

#[cfg(target_os = "linux")]
pub(crate) mod build;
mod image;
mod job;
mod overlay;
mod space;
mod tool;
mod unfinished;

use std::{
    collections::{BTreeSet, HashMap},
    convert::Infallible,
    fmt::Write as _,
    ops::Range,
    path::{Path, PathBuf},
    str::FromStr,
    sync::{Arc, LazyLock},
    time::Duration,
};

use shared::{
    borg::kill_escalation_delay,
    format::format_bytes,
    task_registry::TaskRegistry,
    time::Timestamp,
    vm::{
        DiscoveredVm, VmBuildOutcome, VmBuildRequest, VmRunAction, VmSnapshotConfig,
        VmSnapshotMode, VmSnapshotOutcome, VmState,
    },
};
use tokio::sync::Mutex as TokioMutex;
use tracing::{info, warn};

pub(crate) use self::space::available_bytes;
use self::{
    image::{DiskImage, ImageFormat, PartFiles},
    job::JobReport,
    overlay::{DomainHold, SnapshotPlan, TemporarySnapshot},
    space::{FsSpace, MIN_HEADROOM_BYTES, SpaceProbe},
    tool::Virsh,
    unfinished::UnfinishedJob,
};

/// Prefix of the checkpoints and temporary snapshots this agent owns, so a
/// checkpoint made by another tool is never deleted.
const OWNED_PREFIX: &str = "assimilate";

/// One of the two XML documents a backup job is started from.
///
/// Each is named after the checkpoint its job creates, which no other job
/// shares. A cancelled run is undone after it has been dropped, and that undo
/// can still be removing its documents while the next run writes its own:
/// under a name every job used, it removed the next run's documents out from
/// under `backup-begin`, which then failed to read them.
#[derive(Clone, Copy)]
enum JobDocument {
    Backup,
    Checkpoint,
}

impl JobDocument {
    const ALL: [Self; 2] = [Self::Backup, Self::Checkpoint];

    /// The extension that tells this document apart from the other one.
    fn extension(self) -> &'static str {
        match self {
            Self::Backup => ".backup.xml",
            Self::Checkpoint => ".checkpoint.xml",
        }
    }

    /// Where the job that creates `checkpoint` keeps this document.
    fn path(self, dest: &Path, checkpoint: &str) -> PathBuf {
        dest.join(format!(".{checkpoint}{}", self.extension()))
    }

    /// Whether `path` is a document of some job of this agent's.
    fn is_one(path: &Path) -> bool {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        name.starts_with(&format!(".{OWNED_PREFIX}-"))
            && Self::ALL
                .iter()
                .any(|document| name.ends_with(document.extension()))
    }
}

/// How often the agent asks libvirt whether a backup job has finished, and
/// measures the free space the job is leaving on the staging filesystem.
/// QEMU writes a backup at disk speed, so a longer interval would let a job
/// run through the space kept free before anyone looked.
const JOB_POLL_INTERVAL: Duration = Duration::from_secs(2);

/// What every refusal for lack of staging space tells the operator to do, so
/// the advice reads the same wherever the space ran out.
const STAGING_REMEDY: &str =
    "Free up space there, or move the staging directory to a larger filesystem.";

/// Name of the file recording which staged files belong to the current chain,
/// in the order they must be merged to restore the domain.
const CHAIN_FILE: &str = "chain.txt";

/// Name of the file recording the checkpoint the last image in `chain.txt`
/// was taken at. An increment is only taken from that checkpoint: a newer
/// one belongs to a job whose images never joined the chain, and continuing
/// from it would leave a gap in the chain no restore would notice.
const CHECKPOINT_FILE: &str = "checkpoint.txt";

/// Escapes the five XML metacharacters in a value this agent interpolates
/// into a document `virsh` reads back.
///
/// Everything written here is machine-generated from libvirt's own output, so
/// this is defence in depth rather than a known hole - but a disk target or a
/// staging path carrying an `&` or a quote would otherwise produce a document
/// libvirt cannot parse, and the failure would surface as an unexplained
/// `backup-begin` error rather than anything naming the cause.
fn escape_xml(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// One lock per staging directory, shared by every [`VmStager`] in the
/// process.
///
/// A stager is built fresh for each run, so the lock cannot live on it. The
/// directory is what is actually being contended, so that is what it is keyed
/// on - an agent serves one host and so normally one directory, but keying on
/// the path keeps the guarantee true rather than incidental.
static STAGING_LOCKS: LazyLock<TokioMutex<HashMap<PathBuf, Arc<TokioMutex<()>>>>> =
    LazyLock::new(|| TokioMutex::new(HashMap::new()));

/// The lock guarding one staging directory, creating it on first use.
async fn staging_lock(dir: &Path) -> Arc<TokioMutex<()>> {
    let mut locks = STAGING_LOCKS.lock().await;
    Arc::clone(locks.entry(dir.to_path_buf()).or_default())
}

/// Holds `dir` the way a run staging into it does, so a test elsewhere in the
/// crate can stand in for a scheduled run that has the directory.
#[cfg(test)]
pub(crate) async fn hold_staging_dir(dir: &Path) -> tokio::sync::OwnedMutexGuard<()> {
    staging_lock(dir).await.lock_owned().await
}

/// Holds a staging directory for the length of a run, and keeps holding it
/// past a cancellation until whatever the run had spawned is certainly gone.
///
/// Dropping the guard directly is not enough. A cancelled run tears its
/// futures down innermost first, so `GracefulChild::drop` runs before this
/// frame's locals: it sends SIGTERM, spawns the escalation to SIGKILL, and
/// returns without waiting. The lock would then be free while the previous
/// run's `qemu-img` was still writing into the directory, and an operator who
/// cancels a stuck backup and immediately retries - the obvious thing to do -
/// would get exactly the concurrent writers the lock exists to prevent.
///
/// So a release that was not asked for holds the lock until the escalation
/// window has passed. A run that finishes normally calls [`Self::release`] and
/// gives the directory up at once.
pub(crate) struct StagingHold {
    guard: Option<tokio::sync::OwnedMutexGuard<()>>,
}

impl StagingHold {
    /// Takes the directory, waiting for whoever holds it.
    async fn acquire(lock: Arc<TokioMutex<()>>) -> Self {
        Self {
            guard: Some(lock.lock_owned().await),
        }
    }

    /// Gives the directory up now, the run having finished on its own terms.
    pub(crate) fn release(mut self) {
        drop(self.guard.take());
    }
}

impl Drop for StagingHold {
    fn drop(&mut self) {
        let Some(guard) = self.guard.take() else {
            return;
        };
        // Only a cancellation reaches here. Without a runtime there is nothing
        // to wait on and nothing still running either, so the guard just goes.
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let delay = kill_escalation_delay().saturating_add(STAGING_REAP_MARGIN);
        handle.spawn(async move {
            tokio::time::sleep(delay).await;
            drop(guard);
        });
    }
}

/// How long past the SIGKILL escalation a cancelled run keeps its staging
/// directory, so the reaper has certainly finished before anyone else writes
/// there.
const STAGING_REAP_MARGIN: Duration = Duration::from_secs(2);

/// How much longer than the configured timeout the outer capture deadline
/// runs, so the inner job deadline elapses first and gets to abort the libvirt
/// job it is polling before the whole capture future is dropped.
const JOB_ABORT_GRACE: Duration = Duration::from_secs(5);

/// The prefix libvirt gives a `VIR_ERR_CHECKPOINT_INCONSISTENT` error, which
/// is what `backup-begin` reports for a checkpoint whose bitmap is missing or
/// broken in the disk image.
const CHECKPOINT_INCONSISTENT: &str = "checkpoint inconsistent";

/// Why an incremental backup job could not be started, as far as recovering
/// from it is concerned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IncrementFailure {
    /// libvirt refused the checkpoint the increment was to start from. It
    /// will refuse it on every later run too, so the chain cannot continue.
    InconsistentCheckpoint,
    /// Anything else - a local I/O error, a domain that stopped, a libvirtd
    /// hiccup. The chain is still good and the next run can try again.
    Other,
}

impl From<&VmError> for IncrementFailure {
    fn from(error: &VmError) -> Self {
        match error {
            VmError::Command { stderr, .. } if stderr.contains(CHECKPOINT_INCONSISTENT) => {
                Self::InconsistentCheckpoint
            }
            _ => Self::Other,
        }
    }
}

/// Something went wrong while staging a host's domains.
#[derive(Debug, thiserror::Error)]
pub enum VmError {
    /// A libvirt or qemu-img command could not be started at all.
    #[error("could not run {command}: {source}")]
    Spawn {
        /// The command that could not be started.
        command: String,
        /// The underlying I/O error.
        source: std::io::Error,
    },
    /// A command ran and failed.
    #[error("{command} failed: {stderr}")]
    Command {
        /// The command that failed.
        command: String,
        /// What the command wrote to stderr, trimmed.
        stderr: String,
    },
    /// A filesystem operation failed.
    #[error("{action}: {source}")]
    Io {
        /// What the agent was doing.
        action: String,
        /// The underlying I/O error.
        source: std::io::Error,
    },
    /// A backup job did not finish in time, or finished unsuccessfully.
    #[error("{0}")]
    Job(String),
    /// Staging would exceed the domain's budget.
    #[error("{0}")]
    OverLimit(String),
    /// The filesystem under the staging directory has no room for the run.
    #[error("{0}")]
    NoSpace(String),
    /// The host's policy does not list the domain.
    #[error(
        "this host's policy ({policy}) does not list the virtual machine {0:?} in vm_domains",
        policy = shared::host_policy::POLICY_FILE
    )]
    NotAllowed(String),
}

/// One writable disk of a domain.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Disk {
    /// The target device name libvirt uses, such as `vda`.
    target: String,
    /// Path of the backing image or block device on the host.
    source: PathBuf,
}

/// One block device of a domain, as `domblklist --details` lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct BlockDevice {
    kind: BlockDeviceKind,
    /// The target device name libvirt uses, such as `vda`.
    target: String,
    /// What is attached to it, if anything.
    source: Option<PathBuf>,
}

/// Reads the table `domblklist --details` prints. Its heading is skipped: it
/// names no kind of device.
fn parse_block_devices(output: &str) -> Vec<BlockDevice> {
    output
        .lines()
        .filter_map(|line| {
            // The source is the last column and a path may hold spaces, so
            // only the three fixed columns are split off - collecting every
            // whitespace-separated token and matching exactly four dropped
            // such a disk from the list entirely, and a disk missing from
            // the list is a disk missing from the backup, silently.
            let mut fields = line.split_whitespace();
            let _type = fields.next()?;
            let kind = BlockDeviceKind::from_str(fields.next()?).unwrap_or_default();
            let target = fields.next()?;
            let source = line.split_once(target).map(|(_, rest)| rest)?;
            let BlockSource(source) = BlockSource::from_str(source).unwrap_or(BlockSource(None));
            (kind != BlockDeviceKind::Unknown).then(|| BlockDevice {
                kind,
                target: target.to_owned(),
                source,
            })
        })
        .collect()
}

/// Maps a `virsh domstate` line onto [`VmState`]. The spellings libvirt uses
/// are accepted by [`VmState`]'s own parser; anything else is unknown to this
/// build and reported as such rather than guessed at.
fn parse_domain_state(text: &str) -> VmState {
    VmState::from_str(text.trim()).unwrap_or_default()
}

/// The kind of block device libvirt reports in the `Device` column of
/// `domblklist --details`. Only `disk` carries guest state worth staging;
/// CD-ROMs, floppies and passed-through LUNs are left out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum BlockDeviceKind {
    /// A writable disk backed by an image or block device.
    Disk,
    /// A CD-ROM, which holds no guest state.
    Cdrom,
    /// A floppy device, which holds no guest state.
    Floppy,
    /// A SCSI LUN passed through to the guest.
    Lun,
    /// A device kind this build does not know, which is left alone.
    #[default]
    Unknown,
}

impl FromStr for BlockDeviceKind {
    type Err = Infallible;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Ok(match text.trim() {
            "disk" => Self::Disk,
            "cdrom" => Self::Cdrom,
            "floppy" => Self::Floppy,
            "lun" => Self::Lun,
            _ => Self::Unknown,
        })
    }
}

/// The `Source` column of `domblklist --details`, which libvirt writes as `-`
/// for a device with nothing attached to it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct BlockSource(Option<PathBuf>);

impl FromStr for BlockSource {
    type Err = Infallible;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Ok(Self(match text.trim() {
            "" | "-" => None,
            path => Some(PathBuf::from(path)),
        }))
    }
}

/// The image format `qemu-img info` reports for a disk. Only qcow2 can carry
/// the dirty bitmaps an incremental backup is built on, so every other format
/// collapses into one variant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum DiskFormat {
    /// qcow2, the one format that supports persistent dirty bitmaps.
    Qcow2,
    /// Any other format, including one qemu-img did not report at all.
    #[default]
    Other,
}

impl FromStr for DiskFormat {
    type Err = Infallible;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Ok(match text.trim() {
            "qcow2" => Self::Qcow2,
            _ => Self::Other,
        })
    }
}

/// The `Job type:` libvirt reports for a domain in `virsh domjobinfo`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum JobType {
    /// libvirt printed no job type at all, so there is no job to wait on.
    #[default]
    Absent,
    /// No job is running.
    None,
    /// A job is running and its end point is known.
    Bounded,
    /// A job is running without a known end point.
    Unbounded,
    /// The job finished successfully.
    Completed,
    /// The job failed.
    Failed,
    /// The job was cancelled.
    Cancelled,
    /// libvirt reported a job type this build does not know.
    Unknown,
}

impl FromStr for JobType {
    type Err = Infallible;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Ok(match text.trim() {
            "" => Self::Absent,
            "None" => Self::None,
            "Bounded" => Self::Bounded,
            "Unbounded" => Self::Unbounded,
            "Completed" => Self::Completed,
            "Failed" => Self::Failed,
            "Cancelled" => Self::Cancelled,
            _ => Self::Unknown,
        })
    }
}

impl JobType {
    /// Whether a job is still in flight and worth polling again.
    const fn is_running(self) -> bool {
        matches!(self, Self::Bounded | Self::Unbounded | Self::Unknown)
    }
}

/// Space a file actually occupies, counted in allocated blocks rather than
/// apparent size, so a sparse image is not charged for the holes in it.
#[cfg(unix)]
fn allocated_bytes(metadata: &std::fs::Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt as _;
    metadata.blocks().saturating_mul(512)
}

/// libvirt staging only runs on Unix hosts; elsewhere the apparent size is
/// the closest available figure.
#[cfg(not(unix))]
fn allocated_bytes(metadata: &std::fs::Metadata) -> u64 {
    metadata.len()
}

/// Whether `metadata` describes a block device.
#[cfg(unix)]
fn is_block_device(metadata: &std::fs::Metadata) -> bool {
    std::os::unix::fs::FileTypeExt::is_block_device(&metadata.file_type())
}

/// Block devices as disk sources are a libvirt-on-Unix setup.
#[cfg(not(unix))]
fn is_block_device(_: &std::fs::Metadata) -> bool {
    false
}

/// Space one disk source needs, whether it is an image file or a block device.
///
/// `stat` on a block special file describes the node in `/dev`, not the volume
/// behind it, so the block count is zero and an LVM-backed domain looks free.
/// That is the disk type `DomainXml` was extended to support, and sizing it at
/// nothing defeats the guard that refuses a full copy which cannot fit - the
/// one check that runs before anything is deleted. Seeking to the end of the
/// device reports its real size, and a volume is not sparse, so the whole of
/// it is what a copy needs.
#[cfg(unix)]
async fn source_size(path: &Path) -> u64 {
    use tokio::io::AsyncSeekExt as _;
    let Ok(metadata) = tokio::fs::symlink_metadata(path).await else {
        return 0;
    };
    if !is_block_device(&metadata) {
        return path_usage(path).await;
    }
    let Ok(mut file) = tokio::fs::File::open(path).await else {
        return 0;
    };
    file.seek(std::io::SeekFrom::End(0)).await.unwrap_or(0)
}

/// Block devices as disk sources are a libvirt-on-Unix setup; elsewhere
/// every source is a file or directory.
#[cfg(not(unix))]
async fn source_size(path: &Path) -> u64 {
    path_usage(path).await
}

/// Space a path occupies: for a directory, everything below it. Walked with
/// an explicit worklist rather than recursion, which an async function cannot
/// do without boxing every level.
async fn path_usage(path: &Path) -> u64 {
    let mut total: u64 = 0;
    let mut pending = vec![path.to_path_buf()];

    while let Some(current) = pending.pop() {
        let Ok(metadata) = tokio::fs::symlink_metadata(&current).await else {
            continue;
        };
        if !metadata.is_dir() {
            total = total.saturating_add(allocated_bytes(&metadata));
            continue;
        }
        let Ok(mut entries) = tokio::fs::read_dir(&current).await else {
            continue;
        };
        while let Ok(Some(entry)) = entries.next_entry().await {
            pending.push(entry.path());
        }
    }
    total
}

/// Whether a file in a domain's directory is one of its staged images: a
/// qcow2 chain image, a raw copy, or the `.part` a run writes before either
/// takes its name.
fn is_staged_image(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext == "qcow2" || ext == "img" || ext == "part")
}

/// Whether a file in a domain's directory is an image a run was still writing.
fn is_unfinished_image(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext == "part")
}

/// Deletes a file, treating one that is already gone as deleted.
async fn remove_if_present(path: &Path) -> std::io::Result<()> {
    match tokio::fs::remove_file(path).await {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

/// Whether a path is a regular file, without blocking the executor.
async fn is_file(path: &Path) -> bool {
    tokio::fs::metadata(path)
        .await
        .is_ok_and(|metadata| metadata.is_file())
}

/// The domain definition of a restored domain, edited so it can be defined
/// beside the domain it came from.
///
/// The edits are deliberately narrow: the top-level name, the UUID (dropped so
/// libvirt issues a new one rather than colliding with the original), the
/// source path of each disk, and the NVRAM path. Everything else about the
/// machine is left exactly as it was backed up.
struct DomainXml {
    text: String,
}

impl DomainXml {
    fn new(text: String) -> Self {
        Self { text }
    }

    /// Replaces the content of the first `<tag>` element, if there is one.
    fn replace_element(&mut self, tag: &str, value: &str) -> bool {
        let open = format!("<{tag}>");
        let close = format!("</{tag}>");
        let Some(start) = self.text.find(&open) else {
            return false;
        };
        let Some(end) = self.text[start..]
            .find(&close)
            .and_then(|at| start.checked_add(at))
        else {
            return false;
        };
        let Some(from) = start.checked_add(open.len()) else {
            return false;
        };
        self.text.replace_range(from..end, value);
        true
    }

    /// Removes the first `<tag>...</tag>` element entirely.
    fn remove_element(&mut self, tag: &str) {
        let open = format!("<{tag}>");
        let close = format!("</{tag}>");
        let Some(start) = self.text.find(&open) else {
            return;
        };
        let Some(end) = self.text[start..]
            .find(&close)
            .and_then(|at| start.checked_add(at))
        else {
            return;
        };
        let Some(end) = end.checked_add(close.len()) else {
            return;
        };
        self.text.replace_range(start..end, "");
    }

    /// Where the `<disk>` element that carries `target` is in the definition,
    /// without its closing tag.
    fn disk_range(&self, target: &str) -> Option<Range<usize>> {
        self.text.match_indices("<disk ").find_map(|(start, _)| {
            let rest = self.text.get(start..)?;
            let end = start.checked_add(rest.find("</disk>").unwrap_or(rest.len()))?;
            let block = self.text.get(start..end)?;
            Self::child_attribute(block, "target", "dev")
                .is_some_and(|dev| dev == target)
                .then_some(start..end)
        })
    }

    /// The `<disk>` element that carries `target`.
    fn disk_block(&self, target: &str) -> Option<&str> {
        self.text.get(self.disk_range(target)?)
    }

    /// The source path libvirt has for one disk target.
    fn disk_source(&self, target: &str) -> Option<String> {
        // `file` for a type='file' disk, `dev` for a type='block' one -
        // an LVM volume handed straight to the guest is written
        // `<source dev='/dev/mapper/vg-lv'/>`.
        let block = self.disk_block(target)?;
        Self::child_attribute(block, "source", "file")
            .or_else(|| Self::child_attribute(block, "source", "dev"))
    }

    /// The format the definition gives one disk's image.
    fn disk_format(&self, target: &str) -> Option<ImageFormat> {
        let format = Self::child_attribute(self.disk_block(target)?, "driver", "type");
        ImageFormat::from_str(&format.unwrap_or_default()).ok()
    }

    /// Whether the guest can only read one disk.
    fn disk_is_read_only(&self, target: &str) -> bool {
        self.disk_block(target)
            .is_some_and(|block| block.contains("<readonly"))
    }

    /// Removes the backing chain the definition records for one disk. A staged
    /// image holds the whole disk, and a recorded chain would make libvirt
    /// read whatever the image leaves unallocated from the original host's
    /// files instead.
    fn remove_backing_store(&mut self, target: &str) {
        const CLOSE: &str = "</backingStore>";
        let Some(disk) = self.disk_range(target) else {
            return;
        };
        // One layer's element contains the next, so the outermost one runs
        // from the first opening tag to the last closing one.
        let range = self.text.get(disk.clone()).and_then(|block| {
            let from = block.find("<backingStore")?;
            let to = block.rfind(CLOSE)?.checked_add(CLOSE.len())?;
            Some(disk.start.checked_add(from)?..disk.start.checked_add(to)?)
        });
        if let Some(range) = range {
            self.text.replace_range(range, "");
        }
    }

    /// Reads an attribute from a named child element of a `<disk>` block.
    ///
    /// Scanning the whole block for a bare attribute name is not enough: a
    /// `type='block'` disk carries `dev` on both `<source>` and `<target>`,
    /// and `<source>` comes first, so a block-wide search for `dev` returns
    /// the host path where the target name was meant. Narrowing to one
    /// element keeps the two apart.
    fn child_attribute(block: &str, element: &str, name: &str) -> Option<String> {
        let start = block.find(&format!("<{element}"))?;
        let rest = block.get(start..)?;
        let end = rest.find('>')?;
        Self::attribute(rest.get(..end)?, name)
    }

    /// Reads an attribute value written with either quote style. Only the
    /// first occurrence in `block` is considered, so callers that care which
    /// element an attribute came from go through [`Self::child_attribute`].
    fn attribute(block: &str, name: &str) -> Option<String> {
        for quote in ['\'', '"'] {
            let needle = format!("{name}={quote}");
            if let Some(start) = block.find(&needle)
                && let Some(from) = start.checked_add(needle.len())
                && let Some(end) = block.get(from..).and_then(|rest| rest.find(quote))
                && let Some(to) = from.checked_add(end)
                && let Some(value) = block.get(from..to)
            {
                return Some(value.to_owned());
            }
        }
        None
    }

    /// Points a path that appears in the definition at its new location.
    fn repath(&mut self, from: &str, to: &str) {
        for quote in ['\'', '"'] {
            self.text = self.text.replace(
                &format!("{quote}{from}{quote}"),
                &format!("{quote}{to}{quote}"),
            );
        }
    }

    /// Describes one disk as an image file, which is what a restore puts in its
    /// place. A `type='block'` disk, such as an LVM volume, would otherwise
    /// keep telling QEMU that its source is a block device, and QEMU refuses
    /// to start a domain on a regular file given that way.
    fn use_image_file(&mut self, target: &str) {
        let Some((disk, block)) = self
            .disk_range(target)
            .and_then(|disk| Some((disk.clone(), self.text.get(disk)?)))
        else {
            return;
        };
        let block = Self::rewrite_tag(block, "<disk ", |tag| {
            tag.replacen("type='block'", "type='file'", 1).replacen(
                "type=\"block\"",
                "type=\"file\"",
                1,
            )
        });
        let block = Self::rewrite_tag(&block, "<source ", |tag| tag.replacen(" dev=", " file=", 1));
        self.text.replace_range(disk, &block);
    }

    /// `block` with its first tag that starts with `open` replaced by what
    /// `edit` makes of it.
    fn rewrite_tag(block: &str, open: &str, edit: impl FnOnce(&str) -> String) -> String {
        block
            .split_once(open)
            .and_then(|(before, rest)| {
                let (attributes, after) = rest.split_once('>')?;
                let tag = edit(&format!("{open}{attributes}"));
                Some(format!("{before}{tag}>{after}"))
            })
            .unwrap_or_else(|| block.to_owned())
    }

    /// Points one disk at the image `placed` a restore put there.
    ///
    /// # Errors
    ///
    /// Returns [`VmError::Job`] when the definition has no such disk. A target
    /// in `chain.txt` that the staged definition does not describe means the
    /// two came from different runs. Repathing nothing would leave the
    /// restored domain pointing at the original host's disk, which is either
    /// missing there or still in use by the machine it was copied from - and
    /// `virsh define` would report success either way.
    fn point_at(&mut self, target: &str, placed: &Path) -> Result<(), VmError> {
        let Some(old) = self.disk_source(target) else {
            return Err(VmError::Job(format!(
                "the staged definition has no disk {target}, so the restored domain would keep \
                 the original host's path for it"
            )));
        };
        self.remove_backing_store(target);
        self.repath(&old, &placed.to_string_lossy());
        self.use_image_file(target);
        Ok(())
    }

    /// Names the domain `name` and drops its UUID: libvirt issues a fresh one,
    /// so the restored domain never collides with the one it came from.
    fn rename(&mut self, name: &str) {
        self.replace_element("name", name);
        self.remove_element("uuid");
    }

    /// Points `<nvram>` at the restored copy of the variables file. Its path is
    /// element text rather than an attribute, so [`Self::repath`], which
    /// matches a quoted value, cannot reach it. Leaving it alone would send the
    /// restored machine at the original domain's variables, which is either
    /// missing on this host or still in use by the domain it was copied from.
    fn repath_nvram(&mut self, to: &str) {
        let Some((head, rest)) = self.text.split_once("<nvram") else {
            return;
        };
        let Some((attrs, rest)) = rest.split_once('>') else {
            return;
        };
        let Some((_, tail)) = rest.split_once("</nvram>") else {
            return;
        };
        self.text = format!("{head}<nvram{attrs}>{to}</nvram>{tail}");
    }

    fn into_text(self) -> String {
        self.text
    }
}

/// Where a restore puts the image of one disk of the domain `name`.
fn placed_image(image_dir: &Path, name: &str, target: &str, extension: &str) -> PathBuf {
    image_dir.join(format!("{name}-{target}.{extension}"))
}

/// Where a restore puts the UEFI variables of the domain `name`.
fn placed_nvram(image_dir: &Path, name: &str) -> PathBuf {
    image_dir.join(format!("{name}-nvram.fd"))
}

/// One disk of a restored domain: which staged files make it up, in the order
/// they must be merged.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ChainEntry {
    target: String,
    files: Vec<String>,
}

/// Reads `chain.txt` into one entry per disk, preserving the order the files
/// were written in, which is the order they must be merged in.
fn parse_chain(text: &str) -> Vec<ChainEntry> {
    let mut entries: Vec<ChainEntry> = Vec::new();
    for line in text.lines() {
        let mut fields = line.split_whitespace();
        let (Some(target), Some(file)) = (fields.next(), fields.next()) else {
            continue;
        };
        if let Some(entry) = entries.iter_mut().find(|entry| entry.target == target) {
            entry.files.push(file.to_owned());
        } else {
            entries.push(ChainEntry {
                target: target.to_owned(),
                files: vec![file.to_owned()],
            });
        }
    }
    entries
}

/// The libvirt doubles under `tests/mock-virt`, driven from the state
/// directory `state`, for a test that stages machines through a
/// [`crate::backup::BackupEngine`]. The doubles are shell scripts, so Unix
/// only.
#[cfg(all(test, unix))]
#[derive(Debug, Clone)]
pub(crate) struct MockVmTools {
    /// Where the doubles read the host's domains from and log their calls.
    pub state: PathBuf,
}

#[cfg(all(test, unix))]
impl MockVmTools {
    /// A stager for `config` that runs the doubles, its children registering
    /// with `task_registry`.
    pub(crate) fn stager(&self, config: VmSnapshotConfig, task_registry: TaskRegistry) -> VmStager {
        let mocks = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/mock-virt");
        let mut stager = VmStager::with_binaries(
            config,
            mocks.join("virsh"),
            mocks.join("qemu-img"),
            vec![(
                "MOCK_VIRT_STATE".to_owned(),
                self.state.to_string_lossy().into_owned(),
            )],
        );
        stager.task_registry = task_registry;
        stager
    }

    /// `stager` on this double, reading the staging filesystem's space from
    /// the file `space` in the state directory, and unable to measure it
    /// without.
    #[cfg(target_os = "linux")]
    pub(crate) fn measuring_for(&self, stager: VmStager) -> VmStager {
        self.stager(stager.config, stager.task_registry)
            .with_recorded_space(self.state.join("space"), 0)
    }
}

/// Stages a host's domains according to the settings the server delivered.
pub struct VmStager {
    config: VmSnapshotConfig,
    virsh: PathBuf,
    qemu_img: PathBuf,
    job_poll_interval: Duration,
    /// Where the free space on the staging filesystem is read from.
    space: SpaceProbe,
    /// The least space a run leaves free on the staging filesystem; see
    /// [`FsSpace::headroom`].
    min_headroom: u64,
    /// Extra environment variables injected into every command, used by tests
    /// to point the libvirt doubles at their own state directory.
    extra_env: Vec<(String, String)>,
    /// Where a [`GracefulChild`]'s SIGKILL-escalation reaper registers itself,
    /// so a cancelled backup or a shutting-down agent actually stops the
    /// `virsh` and `qemu-img` work rather than leaving it running against the
    /// host. Shared with `Borg` for the same reason it is shared there: the
    /// registry `main` drains on exit has to see every child this process
    /// started.
    task_registry: TaskRegistry,
    /// The only domains the host's policy lets this stager touch; any when
    /// `None`. The operator's own choice is in `config`.
    allowed: Option<Vec<String>>,
    /// Whether a run is refused when the free space on the staging
    /// filesystem cannot be measured.
    needs_known_space: bool,
}

impl VmStager {
    /// Builds a stager for `config`, using the libvirt tools on `PATH`.
    #[must_use]
    pub fn new(config: VmSnapshotConfig, task_registry: TaskRegistry) -> Self {
        Self {
            config,
            virsh: std::env::var("VIRSH_BINARY")
                .map_or_else(|_| PathBuf::from("virsh"), PathBuf::from),
            qemu_img: std::env::var("QEMU_IMG_BINARY")
                .map_or_else(|_| PathBuf::from("qemu-img"), PathBuf::from),
            job_poll_interval: JOB_POLL_INTERVAL,
            space: SpaceProbe::Filesystem,
            min_headroom: MIN_HEADROOM_BYTES,
            extra_env: Vec::new(),
            task_registry,
            allowed: None,
            needs_known_space: false,
        }
    }

    /// This stager, held to the domains the host's policy lists, when it
    /// lists any.
    #[must_use]
    pub fn limited_to(mut self, allowed: Option<Vec<String>>) -> Self {
        self.allowed = allowed;
        self
    }

    /// This stager, refusing to write to a filesystem whose free space it
    /// cannot measure: whoever asks for the run must not be able to fill it.
    #[cfg(target_os = "linux")]
    #[must_use]
    pub fn needing_known_space(mut self) -> Self {
        self.needs_known_space = true;
        self
    }

    /// Whether the host's policy lets `domain` be staged.
    fn is_allowed(&self, domain: &str) -> bool {
        self.allowed
            .as_ref()
            .is_none_or(|allowed| allowed.iter().any(|name| name == domain))
    }

    /// Builds a stager against explicit binaries, so a test can drive the
    /// libvirt doubles without touching the process environment.
    #[cfg(test)]
    fn with_binaries(
        config: VmSnapshotConfig,
        virsh: PathBuf,
        qemu_img: PathBuf,
        extra_env: Vec<(String, String)>,
    ) -> Self {
        Self {
            config,
            virsh,
            qemu_img,
            job_poll_interval: Duration::from_millis(10),
            space: SpaceProbe::Unmeasured,
            min_headroom: 0,
            extra_env,
            task_registry: TaskRegistry::default(),
            allowed: None,
            needs_known_space: false,
        }
    }

    /// Reads the staging filesystem's space from `file` instead of the real
    /// filesystem, keeping at least `min_headroom` bytes free. The tests that
    /// use it drive the libvirt doubles, which are shell scripts, so like them
    /// it exists on Unix only.
    #[cfg(all(test, unix))]
    fn with_recorded_space(mut self, file: PathBuf, min_headroom: u64) -> Self {
        self.space = SpaceProbe::Recorded(file);
        self.min_headroom = min_headroom;
        self
    }

    /// Runs `virsh` with `args` and returns its standard output.
    async fn virsh(&self, args: &[&str]) -> Result<String, VmError> {
        self.run(&self.virsh, args).await
    }

    /// Runs `virsh` with `args`, reporting only whether it succeeded. Used
    /// where a failure is a fact about the host rather than an error, such as
    /// asking whether this libvirt knows a command at all.
    async fn virsh_ok(&self, args: &[&str]) -> bool {
        self.run(&self.virsh, args).await.is_ok()
    }

    /// Runs `binary` with `args` and returns its standard output.
    async fn run(&self, binary: &Path, args: &[&str]) -> Result<String, VmError> {
        tool::run(binary, args, &self.extra_env, &self.task_registry).await
    }

    /// An owned handle on `virsh`, for work that has to outlive a borrow of
    /// the stager: the clean-up of a job whose run was dropped.
    fn virsh_tool(&self) -> Virsh {
        Virsh {
            binary: self.virsh.clone(),
            extra_env: self.extra_env.clone(),
            task_registry: self.task_registry.clone(),
        }
    }

    /// Places a UEFI domain's variables file beside its restored images and
    /// points the definition at the copy, so the restored machine boots the
    /// way it did rather than falling back to defaults. A domain without one
    /// is not a UEFI domain, which is not an error.
    #[cfg(not(target_os = "linux"))]
    async fn place_nvram(
        source: &Path,
        image_dir: &Path,
        name: &str,
        xml: &mut DomainXml,
    ) -> Result<(), VmError> {
        let nvram = source.join("nvram.fd");
        if !is_file(&nvram).await {
            return Ok(());
        }
        let placed = placed_nvram(image_dir, name);
        tokio::fs::copy(&nvram, &placed)
            .await
            .map_err(|e| VmError::Io {
                action: format!("place {}", placed.display()),
                source: e,
            })?;
        xml.repath_nvram(&placed.to_string_lossy());
        Ok(())
    }

    /// Refuses a restore onto a name some domain on this host already holds.
    ///
    /// `virsh define` on an existing name does not fail - it rewrites that
    /// domain's persistent definition. Restoring onto a colliding name would
    /// silently repoint a live machine's disks at the restored images, and
    /// nothing would say so until its next boot.
    async fn ensure_name_is_free(&self, name: &str) -> Result<(), VmError> {
        if self.list_domains().await?.iter().any(|d| d == name) {
            return Err(VmError::Job(format!(
                "a domain named {name} already exists on this host; restore under a different name"
            )));
        }
        Ok(())
    }

    /// The domains defined on this host, in the order libvirt lists them.
    async fn list_domains(&self) -> Result<Vec<String>, VmError> {
        Ok(self
            .virsh(&["list", "--all", "--name"])
            .await?
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(ToOwned::to_owned)
            .collect())
    }

    /// The domains selected by name that this host does not have.
    pub async fn missing_domains(&self) -> Result<Vec<String>, VmError> {
        let mut missing: Vec<String> = self.config.selected().map(ToOwned::to_owned).collect();
        if !missing.is_empty() {
            let listed = self.list_domains().await?;
            missing.retain(|domain| !listed.contains(domain));
        }
        Ok(missing)
    }

    /// The run state of one domain.
    async fn domain_state(&self, domain: &str) -> VmState {
        self.virsh(&["domstate", domain])
            .await
            .map_or(VmState::Unknown, |output| {
                parse_domain_state(output.lines().next().unwrap_or_default())
            })
    }

    /// The writable disks of one domain. CD-ROMs and empty devices are left
    /// out: they carry no guest state worth staging.
    async fn domain_disks(&self, domain: &str) -> Result<Vec<Disk>, VmError> {
        Ok(Self::disks_among(self.block_devices(domain).await?))
    }

    /// Every block device of one domain, whether it is staged or not.
    async fn block_devices(&self, domain: &str) -> Result<Vec<BlockDevice>, VmError> {
        self.virsh(&["domblklist", "--details", domain])
            .await
            .map(|output| parse_block_devices(&output))
    }

    /// The devices of a domain that hold guest state worth staging.
    fn disks_among(devices: Vec<BlockDevice>) -> Vec<Disk> {
        devices
            .into_iter()
            .filter(|device| device.kind == BlockDeviceKind::Disk)
            .filter_map(|device| {
                Some(Disk {
                    target: device.target,
                    source: device.source?,
                })
            })
            .collect()
    }

    /// Whether every disk is qcow2, which is what libvirt needs to keep the
    /// dirty bitmaps an incremental backup is built on.
    async fn all_disks_qcow2(&self, disks: &[Disk]) -> bool {
        for disk in disks {
            let Ok(info) = self
                .run(
                    &self.qemu_img,
                    &["info", "-U", &disk.source.to_string_lossy()],
                )
                .await
            else {
                return false;
            };
            let format = info
                .lines()
                .find_map(|line| line.trim().strip_prefix("file format: "))
                .map(DiskFormat::from_str)
                .and_then(Result::ok)
                .unwrap_or_default();
            if format != DiskFormat::Qcow2 {
                return false;
            }
        }
        !disks.is_empty()
    }

    /// How a domain would be captured, given its state and disks.
    async fn mode_for(&self, domain: &str, state: VmState, disks: &[Disk]) -> VmSnapshotMode {
        if !self.config.includes(domain) || !self.is_allowed(domain) {
            return VmSnapshotMode::Excluded;
        }
        if !state.is_live() {
            return if state == VmState::Unknown {
                VmSnapshotMode::Unknown
            } else {
                VmSnapshotMode::OfflineCopy
            };
        }
        if self.virsh_ok(&["help", "backup-begin"]).await && self.all_disks_qcow2(disks).await {
            VmSnapshotMode::Incremental
        } else {
            VmSnapshotMode::FullCopy
        }
    }

    /// Builds a domain out of files a restore put back on disk: merges each
    /// disk's chain, moves the merged images into place, points a copy of the
    /// definition at them, and defines the domain under its new name.
    ///
    /// The files come out of an archive, which someone other than this host
    /// may have written, and may belong to someone who still changes them. So
    /// they are checked and copied first, the way `assimilate-agent build-vm`
    /// does it, and nothing that is there already is replaced.
    ///
    /// # Errors
    ///
    /// Returns [`VmError::Job`] when the request or the restored files are not
    /// what they should be, or [`VmError::Command`] when qemu-img or libvirt
    /// refuses.
    #[cfg(target_os = "linux")]
    pub async fn build(&self, request: &VmBuildRequest) -> Result<VmBuildOutcome, VmError> {
        let outcome = build::Builder {
            request,
            stager: self,
        }
        .run_unattended()
        .await
        .map_err(|e| match e {
            build::BuildError::Vm(e) => e,
            refused => VmError::Job(refused.to_string()),
        })?;
        info!(
            domain = request.name,
            defined = outcome.defined,
            started = outcome.started,
            "restored domain built"
        );
        Ok(outcome)
    }

    /// Builds a domain out of files a restore put back on disk: merges each
    /// disk's chain, moves the merged images into place, points a copy of the
    /// definition at them, and defines the domain under its new name.
    ///
    /// The merge rewrites the restored copy, which is why this works on a
    /// restore target and never on a host's staging directory.
    ///
    /// # Errors
    ///
    /// Returns [`VmError::Io`] when the source directory is not a staged
    /// domain, or [`VmError::Command`] when qemu-img or libvirt refuses.
    #[cfg(not(target_os = "linux"))]
    pub async fn build(&self, request: &VmBuildRequest) -> Result<VmBuildOutcome, VmError> {
        let source = PathBuf::from(&request.source_dir);
        let image_dir = PathBuf::from(&request.image_dir);
        if !shared::host_policy::is_vm_domain_name(&request.name) {
            return Err(VmError::Job(format!(
                "{:?} cannot name a virtual machine",
                request.name
            )));
        }

        let chain_text = tokio::fs::read_to_string(source.join(CHAIN_FILE))
            .await
            .map_err(|e| VmError::Io {
                action: format!("read {}", source.join(CHAIN_FILE).display()),
                source: e,
            })?;
        let chain = parse_chain(&chain_text);
        if chain.is_empty() {
            return Err(VmError::Job(format!(
                "{} holds no chain.txt entries, so it is not a staged domain",
                source.display()
            )));
        }
        // Each is one file in the folder, and nothing that leads out of it.
        if let Some(bad) = chain
            .iter()
            .flat_map(|entry| std::iter::once(&entry.target).chain(&entry.files))
            .find(|name| !shared::host_policy::is_vm_domain_name(name))
        {
            return Err(VmError::Job(format!(
                "{CHAIN_FILE} names {bad:?}, which is not a plain disk or file name"
            )));
        }

        let definition = tokio::fs::read_to_string(source.join("domain.xml"))
            .await
            .map_err(|e| VmError::Io {
                action: format!("read {}", source.join("domain.xml").display()),
                source: e,
            })?;
        let mut xml = DomainXml::new(definition);

        tokio::fs::create_dir_all(&image_dir)
            .await
            .map_err(|e| VmError::Io {
                action: format!("create {}", image_dir.display()),
                source: e,
            })?;

        let mut images = Vec::with_capacity(chain.len());
        let mut merged_increments: u32 = 0;

        for entry in &chain {
            let (merged, increments) = self.merge_disk(&source, entry).await?;
            merged_increments = merged_increments.saturating_add(increments);

            let extension = merged.extension().map_or_else(
                || "img".to_owned(),
                |ext| ext.to_string_lossy().into_owned(),
            );
            let placed = placed_image(&image_dir, &request.name, &entry.target, &extension);
            tokio::fs::copy(&merged, &placed)
                .await
                .map_err(|e| VmError::Io {
                    action: format!("place {}", placed.display()),
                    source: e,
                })?;

            xml.point_at(&entry.target, &placed)?;
            images.push(placed.to_string_lossy().into_owned());
        }

        Self::place_nvram(&source, &image_dir, &request.name, &mut xml).await?;

        xml.rename(&request.name);

        let outcome = VmBuildOutcome {
            name: request.name.clone(),
            images,
            merged_increments,
            defined: false,
            started: false,
        };

        if !request.action.defines() {
            return Ok(outcome);
        }

        self.ensure_name_is_free(&request.name).await?;
        self.define(&source, &request.name, xml.into_text()).await?;
        let started = request.action.starts();
        if started {
            self.virsh(&["start", &request.name]).await?;
        }

        info!(domain = request.name, started, "restored domain defined");
        Ok(VmBuildOutcome {
            defined: true,
            started,
            ..outcome
        })
    }

    /// Defines the domain `name` from `definition`, which `virsh` reads from
    /// a file in `dir` that is gone afterwards.
    async fn define(&self, dir: &Path, name: &str, definition: String) -> Result<(), VmError> {
        let path = dir.join(format!(".assimilate-{name}.xml"));
        tokio::fs::write(&path, definition)
            .await
            .map_err(|e| VmError::Io {
                action: format!("write {}", path.display()),
                source: e,
            })?;
        let defined = self.virsh(&["define", &path.to_string_lossy()]).await;
        let _ = tokio::fs::remove_file(&path).await;
        defined.map(drop)
    }

    /// Merges one disk's chain into its full image and returns the merged
    /// file, plus how many increments went into it. A chain of one file (a
    /// copy, or a full image on its own) is already the merged image.
    async fn merge_disk(
        &self,
        source: &Path,
        entry: &ChainEntry,
    ) -> Result<(PathBuf, u32), VmError> {
        let mut files = entry.files.iter();
        let Some(base_name) = files.next() else {
            return Err(VmError::Job(format!(
                "disk {} has no files in chain.txt",
                entry.target
            )));
        };
        let base = source.join(base_name);
        if !is_file(&base).await {
            return Err(VmError::Job(format!(
                "{} is missing, so the chain of {} cannot be merged",
                base.display(),
                entry.target
            )));
        }

        let mut merged: u32 = 0;
        for increment_name in files {
            let increment = source.join(increment_name);
            if !is_file(&increment).await {
                return Err(VmError::Job(format!(
                    "{} is missing, so the chain of {} is incomplete",
                    increment.display(),
                    entry.target
                )));
            }
            // Point the increment at the image it was taken against, then fold
            // it in. Both steps are what a hand restore does, in the order
            // chain.txt records.
            self.run(
                &self.qemu_img,
                &[
                    "rebase",
                    "-u",
                    "-F",
                    "qcow2",
                    "-b",
                    &base.to_string_lossy(),
                    &increment.to_string_lossy(),
                ],
            )
            .await?;
            self.run(&self.qemu_img, &["commit", &increment.to_string_lossy()])
                .await?;
            merged = merged.saturating_add(1);
        }

        Ok((base, merged))
    }

    /// The NVRAM path a definition carries, when it has one.
    fn nvram_path(xml: &str) -> Option<String> {
        xml.split_once("<nvram")
            .and_then(|(_, rest)| rest.split_once('>'))
            .and_then(|(_, rest)| rest.split_once("</nvram>"))
            .map(|(path, _)| path.trim().to_owned())
            .filter(|path| !path.is_empty())
    }

    /// Enumerates this host's domains without changing anything.
    ///
    /// # Errors
    ///
    /// Returns [`VmError::Command`] or [`VmError::Spawn`] when libvirt cannot
    /// be reached at all.
    pub async fn scan(&self) -> Result<Vec<DiscoveredVm>, VmError> {
        let mut found = Vec::new();
        for domain in self.list_domains().await? {
            let state = self.domain_state(&domain).await;
            let disks = self.domain_disks(&domain).await.unwrap_or_default();
            let mode = self.mode_for(&domain, state, &disks).await;
            let disk_bytes = Self::full_size(&disks).await;

            found.push(DiscoveredVm {
                name: domain,
                state,
                mode,
                disk_count: u32::try_from(disks.len()).unwrap_or(u32::MAX),
                disk_bytes,
            });
        }
        Ok(found)
    }

    /// The directory one domain is staged into.
    fn dest_for(&self, domain: &str) -> PathBuf {
        // A domain name is libvirt's, and libvirt rejects `/` in one - but
        // nothing here depends on that holding. `join` on an absolute or
        // dot-dot name would silently place the staging directory somewhere
        // else entirely, so the name is taken as a single component or not
        // at all.
        let flattened = domain.replace(['/', '\\'], "_");
        // `file_name` is None for exactly the names that are not a component
        // of their own - empty, `.` and `..` - so it carries this rule
        // without a string comparison spelling it out.
        let safe = Path::new(&flattened)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("_");
        Path::new(&self.config.staging_dir).join(safe)
    }

    /// Stages every included domain, one after another, and reports what it
    /// did to each. A domain that fails does not stop the others: the caller
    /// decides whether the backup goes ahead.
    pub async fn stage_all(&self) -> Result<Vec<VmSnapshotOutcome>, VmError> {
        let (outcomes, staging) = self.stage_all_holding().await?;
        staging.release();
        Ok(outcomes)
    }

    /// Stages like [`Self::stage_all`], but leaves the staging directory held
    /// by the returned guard, for a caller that lets nothing change there
    /// until the images have been read.
    pub async fn stage_all_holding(
        &self,
    ) -> Result<(Vec<VmSnapshotOutcome>, StagingHold), VmError> {
        // Two schedules on the same host can both opt in to staging, which is
        // the arrangement the host-level settings exist to support. They reach
        // the agent as independent backups, and `RepoOperationKey` is keyed on
        // the destination repository rather than the host, so it deliberately
        // lets them run at once. Nothing else keeps them out of this
        // directory, where both would rewrite `chain.txt` and the images it
        // names - one run's swap silently undoing the other's, however
        // carefully a single run is ordered.
        let staging =
            StagingHold::acquire(staging_lock(Path::new(&self.config.staging_dir)).await).await;
        // Every ordinary return, success or failure, lets the directory be
        // given up at once; only a cancellation takes the delayed path.
        match self.stage_listed_domains().await {
            Ok(outcomes) => Ok((outcomes, staging)),
            Err(error) => {
                staging.release();
                Err(error)
            }
        }
    }

    /// Stages one domain right now, outside its schedule. Takes the same
    /// staging-directory lock [`Self::stage_all`] uses, so a manual snapshot
    /// cannot race a scheduled run writing into the same directory.
    pub async fn stage_one(&self, domain: &str) -> VmSnapshotOutcome {
        if let Err(refusal) = self.check_one(domain).await {
            warn!(domain, %refusal, "not staging the domain");
            return VmSnapshotOutcome {
                name: domain.to_owned(),
                action: VmRunAction::Skipped,
                mode: VmSnapshotMode::Unknown,
                staged_bytes: 0,
                chain_length: 0,
                error: Some(refusal.to_string()),
            };
        }
        let staging =
            StagingHold::acquire(staging_lock(Path::new(&self.config.staging_dir)).await).await;
        let outcome = self.stage_domain(domain).await;
        staging.release();
        outcome
    }

    /// Whether `domain`, named by whoever asks for the run, may be staged on
    /// a host whose policy lists its domains: only a listed one libvirt has,
    /// so that no other text ever reaches `virsh`.
    async fn check_one(&self, domain: &str) -> Result<(), VmError> {
        if self.allowed.is_none() {
            return Ok(());
        }
        if !shared::host_policy::is_vm_domain_name(domain) || !self.is_allowed(domain) {
            return Err(VmError::NotAllowed(domain.to_owned()));
        }
        if self.list_domains().await?.iter().any(|name| name == domain) {
            Ok(())
        } else {
            Err(VmError::Job(format!(
                "this host has no virtual machine named {domain}"
            )))
        }
    }

    /// Stages every included domain of the host, with the staging directory
    /// already held by the caller.
    async fn stage_listed_domains(&self) -> Result<Vec<VmSnapshotOutcome>, VmError> {
        // A host whose domains cannot be listed at all - libvirtd down, virsh
        // off the PATH, no access to qemu:///system - is not a host with
        // nothing to stage. Reporting it as an empty run would let the backup
        // succeed carrying none of the machines it is supposed to carry,
        // which is the one outcome this feature exists to prevent.
        let domains = self.list_domains().await?;

        let mut outcomes = Vec::with_capacity(domains.len());
        for domain in domains {
            outcomes.push(self.stage_domain(&domain).await);
        }
        Ok(outcomes)
    }

    /// Stages one domain, turning any failure into an outcome the server can
    /// show against that domain.
    async fn stage_domain(&self, domain: &str) -> VmSnapshotOutcome {
        let dest = self.dest_for(domain);
        let mut outcome = VmSnapshotOutcome {
            name: domain.to_owned(),
            action: VmRunAction::Skipped,
            mode: VmSnapshotMode::Excluded,
            staged_bytes: path_usage(&dest).await,
            chain_length: 0,
            error: None,
        };

        if !self.config.includes(domain) {
            info!(domain, "excluded from staging");
            return outcome;
        }
        if !self.is_allowed(domain) {
            // One the operator turned on by name has to be backed up, so the
            // run must not pass without it. One that is merely not turned
            // off is left out, as the host's admin asked.
            if self.config.selected().any(|name| name == domain) {
                outcome.mode = VmSnapshotMode::Unknown;
                outcome.error = Some(VmError::NotAllowed(domain.to_owned()).to_string());
            }
            info!(domain, "not among the domains the host's policy lists");
            return outcome;
        }

        // Past the include check the placeholder above stops being true, and
        // a failure below would otherwise be reported against a domain the
        // operator is told they excluded. `Unknown` is what a domain whose
        // capture mode was never established actually is - staging usually
        // fails before there is anything to establish it from.
        outcome.mode = VmSnapshotMode::Unknown;

        match self.stage_included(domain, &dest).await {
            Ok(staged) => staged,
            Err(e) => {
                warn!(domain, error = %e, "could not stage domain");
                outcome.error = Some(e.to_string());
                outcome.staged_bytes = path_usage(&dest).await;
                outcome
            }
        }
    }

    /// Stages a domain the operator has not excluded.
    async fn stage_included(
        &self,
        domain: &str,
        dest: &Path,
    ) -> Result<VmSnapshotOutcome, VmError> {
        tokio::fs::create_dir_all(dest)
            .await
            .map_err(|source| VmError::Io {
                action: format!("create {}", dest.display()),
                source,
            })?;
        if self.needs_known_space && self.space.measure(dest).await.is_none() {
            return Err(VmError::NoSpace(format!(
                "could not measure the free space in {}, so nothing was staged",
                dest.display()
            )));
        }

        // Before anything is read off the domain: on a leftover overlay, its
        // definition, its disks and even the mode it is captured in are those
        // of the overlay rather than its own.
        let hold = self.finish_earlier_run(domain, dest).await?;

        // An agent that was killed while it wrote an image leaves it behind,
        // and each copy has a name of its own. Waiting for a run to complete
        // before clearing them would let every failed or killed run add one
        // more disk's worth, on a filesystem that may be what fails the runs.
        // Nothing can be restored from a half-written image, and the
        // directory is held, so none of them is being written.
        Self::remove_files(dest, is_unfinished_image).await;

        self.save_definition(domain, dest).await?;

        let disks = self.domain_disks(domain).await?;
        if disks.is_empty() {
            info!(domain, "no writable disks, only the definition was saved");
            return Ok(VmSnapshotOutcome {
                name: domain.to_owned(),
                action: VmRunAction::Unchanged,
                mode: VmSnapshotMode::OfflineCopy,
                staged_bytes: path_usage(dest).await,
                chain_length: 0,
                error: None,
            });
        }

        let state = self.domain_state(domain).await;
        let mode = self.mode_for(domain, state, &disks).await;
        let limit = self.config.limit_for(domain);

        // The deadline covers whichever capture mode runs, not just the
        // incremental one. A fallback copy has no job to poll: it is an
        // external snapshot, a disk copy and a blockcommit, any of which can
        // hang - an unresponsive guest agent during `--quiesce`, or a stalled
        // copy - with nothing to abort it. The setting is documented as the
        // seconds one domain's snapshot may take before it is aborted, with
        // no mention of a mode, and the manual recovery note in
        // docs/vm-snapshots.md is written for exactly the fallback copy that
        // could not previously time out.
        //
        // `wait_for_job` polls against this same instant rather than deriving
        // its own from `timeout_seconds`. Two deadlines of equal length
        // starting at different moments are not the same deadline: the outer
        // one starts before the checkpoint listing, the XML writes and
        // `backup-begin`, so it always elapsed first, dropping the poll loop
        // mid-sleep and leaving `domjobabort` unreachable. A real libvirt job
        // and the checkpoint `backup-begin` had just created were abandoned
        // running, and the agent reported only that staging timed out.
        let deadline = tokio::time::Instant::now()
            .checked_add(Duration::from_secs(self.config.timeout_seconds.into()))
            .unwrap_or_else(tokio::time::Instant::now);
        let capture = async {
            match mode {
                VmSnapshotMode::Incremental => {
                    self.stage_with_checkpoints(domain, &disks, dest, limit, deadline)
                        .await
                }
                VmSnapshotMode::FullCopy => {
                    self.copy_running(domain, dest, limit, &hold).await?;
                    Ok(VmRunAction::Copy)
                }
                VmSnapshotMode::OfflineCopy => self.copy_offline(domain, &disks, dest, limit).await,
                VmSnapshotMode::Excluded | VmSnapshotMode::Unknown => Err(VmError::Job(format!(
                    "domain {domain} is in a state this agent cannot stage"
                ))),
            }
        };

        // The grace margin is what gives the inner deadline room to fire,
        // abort the libvirt job and report it. Without it the two would race
        // on the same instant. This outer timeout stays as the backstop for a
        // mode with no job to abort, and for an abort that hangs itself.
        let action = match tokio::time::timeout(self.capture_timeout(), capture).await {
            Ok(result) => result?,
            Err(_) => {
                return Err(VmError::Job(format!(
                    "staging {domain} timed out after {} seconds",
                    self.config.timeout_seconds
                )));
            }
        };

        // Overshooting the limit is reported on the outcome rather than
        // returned as an error, because by now the capture has happened: the
        // chain really did grow, and saying so is the point of the row the
        // operator reads. Returning `Err` here discarded `action` and `mode`,
        // so a domain that had just written an increment and gone over budget
        // was reported as Skipped and Unknown - which understates what
        // happened to its stored data. The failure itself is carried by
        // `error`, which is what fails the backup.
        let staged_bytes = path_usage(dest).await;
        let error = (limit > 0 && staged_bytes > limit).then(|| {
            VmError::OverLimit(format!(
                "staged {} exceeds the limit of {}. Raise the limit for this domain or lower the \
                 full-image interval.",
                format_bytes(staged_bytes),
                format_bytes(limit)
            ))
            .to_string()
        });

        Ok(VmSnapshotOutcome {
            name: domain.to_owned(),
            action,
            mode,
            staged_bytes,
            chain_length: self.chain_increments(dest).await,
            error,
        })
    }

    /// Takes the domain, and gets it off any temporary snapshot an earlier run
    /// left it on - one still being merged, or one abandoned by an agent that
    /// was killed or that did not merge it when cancelled.
    ///
    /// Staging a domain in that state would copy the overlay, which holds only
    /// what changed since the snapshot. So a running domain that cannot be
    /// moved back fails the run with that reason.
    async fn finish_earlier_run(&self, domain: &str, dest: &Path) -> Result<DomainHold, VmError> {
        let finish = async {
            let hold = Arc::new(staging_lock(dest).await.lock_owned().await);
            let overlay = self
                .domain_disks(domain)
                .await?
                .into_iter()
                .map(|disk| disk.source)
                .find(|source| overlay::is_overlay(source));
            let Some(overlay) = overlay else {
                return Ok(hold);
            };
            let overlay = overlay.display();
            if self.domain_state(domain).await.is_live() {
                warn!(
                    domain,
                    %overlay,
                    "the domain still runs on the temporary snapshot of an earlier run, merging it \
                     back"
                );
                overlay::recover(self.virsh_tool(), domain, Arc::clone(&hold)).await?;
            } else {
                // libvirt only merges a running domain's overlay. The copy is
                // still whole, because a disk with a backing file is
                // flattened.
                warn!(
                    domain,
                    %overlay,
                    "the shut off domain is on the temporary snapshot of an earlier run; it is \
                     merged back by the first run that finds the domain running"
                );
            }
            Ok(hold)
        };
        tokio::time::timeout(self.capture_timeout(), finish)
            .await
            .unwrap_or_else(|_| {
                Err(VmError::Job(format!(
                    "timed out after {} seconds waiting for the temporary snapshot of an earlier \
                     run of {domain} to be merged back",
                    self.config.timeout_seconds
                )))
            })
    }

    /// How long any step that has no deadline of its own may take.
    fn capture_timeout(&self) -> Duration {
        Duration::from_secs(self.config.timeout_seconds.into()).saturating_add(JOB_ABORT_GRACE)
    }

    /// Saves the domain definition and, for a UEFI domain, its NVRAM: without
    /// them the images cannot be turned back into a machine.
    async fn save_definition(&self, domain: &str, dest: &Path) -> Result<(), VmError> {
        let xml = match self.virsh(&["dumpxml", "--inactive", domain]).await {
            Ok(xml) => xml,
            Err(_) => self.virsh(&["dumpxml", domain]).await?,
        };

        let definition = dest.join("domain.xml");
        tokio::fs::write(&definition, &xml)
            .await
            .map_err(|source| VmError::Io {
                action: format!("write {}", definition.display()),
                source,
            })?;

        if let Some(nvram) = Self::nvram_path(&xml) {
            let source = PathBuf::from(nvram);
            if is_file(&source).await {
                tokio::fs::copy(&source, dest.join("nvram.fd"))
                    .await
                    .map_err(|e| VmError::Io {
                        action: format!("copy {}", source.display()),
                        source: e,
                    })?;
            }
        }
        Ok(())
    }

    /// The checkpoints this agent owns for a domain, oldest first: their names
    /// carry a timestamp, so sorting them by name sorts them by age.
    async fn owned_checkpoints(&self, domain: &str) -> Vec<String> {
        let listed = self
            .virsh(&["checkpoint-list", domain, "--name"])
            .await
            .unwrap_or_default();
        let mut checkpoints: BTreeSet<String> = BTreeSet::new();
        for line in listed.lines().map(str::trim) {
            if line.starts_with(&format!("{OWNED_PREFIX}-")) {
                checkpoints.insert(line.to_owned());
            }
        }
        checkpoints.into_iter().collect()
    }

    /// Drops every checkpoint this agent owns for a domain, so the next run
    /// starts a fresh chain.
    async fn drop_checkpoints(&self, domain: &str) {
        let virsh = self.virsh_tool();
        for checkpoint in self.owned_checkpoints(domain).await {
            virsh.delete_checkpoint(domain, &checkpoint).await;
        }
    }

    /// Swaps a set of freshly written `.part` images into place, and rewrites
    /// the chain to name them.
    ///
    /// The ordering is what makes this safe, not the rename. Renaming a file
    /// is atomic; renaming several is not, and a domain with more than one
    /// disk is ordinary. So:
    ///
    /// 1. Every part is checked first, so a missing one fails the run before
    ///    anything on disk is touched.
    /// 2. The chain is rewritten to name only the images about to be placed.
    ///    At that instant those names still hold the *previous* run's images,
    ///    which is an older but complete and self-consistent backup - and it
    ///    drops the increments before the base they applied to changes, so no
    ///    crash can leave a chain telling a restore to apply increments to a
    ///    base they do not match.
    /// 3. Each part is then renamed over the image it replaces, one atomic
    ///    rename per disk. A crash mid-way leaves every disk holding a whole
    ///    image that the chain names; the worst case is disks from two
    ///    different runs, which the next run replaces wholesale.
    /// 4. The leftovers go last, once nothing references them.
    ///
    /// What this deliberately does not do is delete the old images up front.
    /// That is what left a multi-disk domain with nothing at all for the
    /// disks whose rename had not happened yet.
    async fn place_images(
        &self,
        dest: &Path,
        disks: &[Disk],
        part_suffix: &str,
        final_suffix: &str,
    ) -> Result<(), VmError> {
        for disk in disks {
            let partial = dest.join(format!("{}.{part_suffix}", disk.target));
            if !is_file(&partial).await {
                return Err(VmError::Job(format!(
                    "{} is missing, so the run that wrote it did not finish",
                    partial.display()
                )));
            }
        }

        Self::forget_checkpoint(dest).await?;
        let mut chain = String::new();
        for disk in disks {
            let _ = writeln!(chain, "{} {}.{final_suffix}", disk.target, disk.target);
        }
        let chain_path = dest.join(CHAIN_FILE);
        tokio::fs::write(&chain_path, chain)
            .await
            .map_err(|source| VmError::Io {
                action: format!("write {}", chain_path.display()),
                source,
            })?;

        let mut placed = BTreeSet::new();
        for disk in disks {
            let partial = dest.join(format!("{}.{part_suffix}", disk.target));
            let target = dest.join(format!("{}.{final_suffix}", disk.target));
            tokio::fs::rename(&partial, &target)
                .await
                .map_err(|source| VmError::Io {
                    action: format!("place {}", target.display()),
                    source,
                })?;
            placed.insert(format!("{}.{final_suffix}", disk.target));
        }

        // Whatever the previous chain held that this one does not.
        let Ok(mut entries) = tokio::fs::read_dir(dest).await else {
            return Ok(());
        };
        while let Ok(Some(entry)) = entries.next_entry().await {
            let path = entry.path();
            let is_image = is_staged_image(&path);
            let name = entry.file_name().to_string_lossy().into_owned();
            if is_image && !placed.contains(&name) {
                let _ = tokio::fs::remove_file(&path).await;
            }
        }
        Ok(())
    }

    /// Reads how many increments the current chain holds.
    async fn chain_increments(&self, dest: &Path) -> u32 {
        let chain = tokio::fs::read_to_string(dest.join(CHAIN_FILE))
            .await
            .unwrap_or_default();
        let increments = chain
            .lines()
            .filter(|line| !line.trim().is_empty() && !line.contains(".full.qcow2"))
            .count();
        u32::try_from(increments).unwrap_or(u32::MAX)
    }

    /// Appends one line per disk to the chain file, recording the merge order
    /// a restore has to follow.
    async fn record_chain(&self, dest: &Path, disks: &[Disk], suffix: &str) -> Result<(), VmError> {
        let mut chain = tokio::fs::read_to_string(dest.join(CHAIN_FILE))
            .await
            .unwrap_or_default();
        for disk in disks {
            let _ = writeln!(chain, "{} {}.{suffix}", disk.target, disk.target);
        }
        tokio::fs::write(dest.join(CHAIN_FILE), chain)
            .await
            .map_err(|source| VmError::Io {
                action: format!("write {}", dest.join(CHAIN_FILE).display()),
                source,
            })
    }

    /// The checkpoint the chain was last recorded at, if any.
    async fn recorded_checkpoint(dest: &Path) -> Option<String> {
        tokio::fs::read_to_string(dest.join(CHECKPOINT_FILE))
            .await
            .ok()
            .map(|text| text.trim().to_owned())
            .filter(|name| !name.is_empty())
    }

    /// Records `checkpoint` as the one the chain now ends at. Written only
    /// once the chain names the images taken at it, so a run that stops in
    /// between leaves a checkpoint the next run will not continue from.
    async fn record_checkpoint(dest: &Path, checkpoint: &str) -> Result<(), VmError> {
        let path = dest.join(CHECKPOINT_FILE);
        tokio::fs::write(&path, format!("{checkpoint}\n"))
            .await
            .map_err(|source| VmError::Io {
                action: format!("write {}", path.display()),
                source,
            })
    }

    /// Forgets the checkpoint the chain ended at, before the chain is
    /// replaced by something no increment may be taken on top of.
    async fn forget_checkpoint(dest: &Path) -> Result<(), VmError> {
        let path = dest.join(CHECKPOINT_FILE);
        remove_if_present(&path)
            .await
            .map_err(|source| VmError::Io {
                action: format!("remove {}", path.display()),
                source,
            })
    }

    /// Space a fresh full copy of these disks would need.
    async fn full_size(disks: &[Disk]) -> u64 {
        let mut total: u64 = 0;
        for disk in disks {
            total = total.saturating_add(source_size(&disk.source).await);
        }
        total
    }

    /// Refuses a full copy that cannot fit, before anything is written or
    /// deleted, so the previous chain stays restorable.
    ///
    /// Returns the space the full copy needs, so the caller sizing the room
    /// for it on the staging filesystem does not measure every disk again.
    async fn check_full_fits(domain: &str, disks: &[Disk], limit: u64) -> Result<u64, VmError> {
        let needed = Self::full_size(disks).await;
        Self::check_limit(domain, needed, limit)?;
        Ok(needed)
    }

    /// Refuses a full copy of `needed` bytes that exceeds the domain's limit.
    fn check_limit(domain: &str, needed: u64, limit: u64) -> Result<(), VmError> {
        if limit > 0 && needed > limit {
            return Err(VmError::OverLimit(format!(
                "a full backup of {domain} needs about {}, which exceeds the limit of {}",
                format_bytes(needed),
                format_bytes(limit)
            )));
        }
        Ok(())
    }

    /// The checkpoint the next increment can be taken from, or `None` when
    /// this run has to write a full image.
    async fn continuable_checkpoint(&self, domain: &str, dest: &Path) -> Option<String> {
        let checkpoints = self.owned_checkpoints(domain).await;
        let chain_exists = is_file(&dest.join(CHAIN_FILE)).await;
        let recorded = Self::recorded_checkpoint(dest).await;

        // An increment holds only what changed since the checkpoint it is
        // taken from, so it is only whole if that checkpoint is the one the
        // chain's last image was taken at. A newer checkpoint is left by a
        // run that stopped after starting its job - cancelled, timed out, an
        // agent restart - and taking the increment from it would leave out
        // everything that run's unrecorded image held, which no restore
        // notices. Without a recorded checkpoint, the chain cannot be
        // vouched for either.
        let newest = checkpoints.last();
        let continues = chain_exists && newest.is_some() && newest == recorded.as_ref();
        if chain_exists && !continues {
            // Worked out before `warn!`, which only evaluates its fields when
            // the event is logged.
            let newest_name = newest.map_or("none", String::as_str);
            let recorded_name = recorded.as_deref().unwrap_or("none");
            warn!(
                domain,
                newest = newest_name,
                recorded = recorded_name,
                "the newest checkpoint is not the one the staged chain was recorded at, writing a \
                 new full image"
            );
        }

        // Every run creates a checkpoint, the full image's included, so the
        // number of increments actually written is one less than the count.
        // Comparing the raw count starts a new chain an increment early -
        // `full_interval` is documented, and labelled in the UI, as the
        // increments written before a fresh full image is taken.
        let increments_written =
            u32::try_from(checkpoints.len().saturating_sub(1)).unwrap_or(u32::MAX);
        newest
            .filter(|_| continues && increments_written < self.config.full_interval)
            .cloned()
    }

    /// Stages a live domain through libvirt's incremental backup API.
    async fn stage_with_checkpoints(
        &self,
        domain: &str,
        disks: &[Disk],
        dest: &Path,
        limit: u64,
        deadline: tokio::time::Instant,
    ) -> Result<VmRunAction, VmError> {
        let mut from = self.continuable_checkpoint(domain, dest).await;
        let used = path_usage(dest).await;

        // An increment that would push the chain past its limit is replaced by
        // a new full image, which drops the increments and reclaims the space.
        // So is one the staging filesystem has no room for: the full image
        // can take the place of the chain, where another increment can only
        // add to it.
        if from.is_some() {
            let estimate = self
                .largest_increment(dest)
                .await
                .max(used.checked_div(10).unwrap_or(0).saturating_add(1));
            if limit > 0 && used.saturating_add(estimate) > limit {
                info!(
                    domain,
                    "chain is within {} of the {} limit, writing a new full image",
                    format_bytes(estimate),
                    format_bytes(limit)
                );
                from = None;
            } else if let Some(space) = self.space_short_of(dest, estimate).await {
                let (free, increment) = (format_bytes(space.available), format_bytes(estimate));
                info!(
                    domain,
                    "the staging filesystem has {free} free, too little for another increment of \
                     about {increment}, writing a new full image in place of the chain"
                );
                from = None;
            }
        }

        // Milliseconds, not seconds: two runs of a small domain can otherwise
        // land in the same second and collide on a checkpoint name.
        let stamp = Timestamp::now().strftime("%Y%m%dT%H%M%S%3fZ");
        let checkpoint_name = format!("{OWNED_PREFIX}-{stamp}");

        // A forced full drops the checkpoints, which only costs the next run
        // its incremental (it falls back to a full, which is where this run
        // was headed anyway). The images are the restorable data, so they
        // normally stay until the new full is on disk - see the swap after
        // `wait_for_job`. Writing the new one under `.part` keeps it clear of
        // the chain it is replacing until then; the cost is that the domain
        // transiently holds both, which can exceed its limit while the run is
        // in flight. `stage_included` measures the resting state after the
        // swap, and the alternative is a window with nothing restorable.
        //
        // The one exception is `make_room`, called through `clear_for_full`:
        // when the staging filesystem only has room for the new full in place
        // of the chain, it deletes the chain and `chain.txt` first, because
        // keeping both would fill the disk and fail the guest's writes. If
        // the job then fails to start or to finish, the domain is left with
        // no local images until the next run writes a full again, which it
        // will, with no `chain.txt` to continue from. The archive the last
        // successful run went into still holds the chain, so a failure here
        // costs the local copy, not the backup.
        if from.is_none() {
            self.clear_for_full(domain, disks, dest, limit).await?;
        }

        // libvirt refuses to start an increment whose checkpoint no longer
        // has its bitmap in the qcow2 image - a host reboot or a domain that
        // was not shut down cleanly leaves the checkpoint metadata behind
        // without the bitmap ("checkpoint inconsistent: missing or broken
        // bitmap"). Keeping that checkpoint meant every later run picked it
        // again and failed the same way, so the domain was never backed up
        // again until someone deleted the checkpoints by hand. Nothing has
        // been written yet at this point, so the run falls back to a new
        // full image, which starts a fresh chain with a fresh checkpoint.
        //
        // Only that refusal: any other failure to start - a full staging
        // disk, a domain that stopped, a libvirtd hiccup - leaves a chain
        // that is still good, and dropping it would only turn the next
        // successful run into a full image for nothing.
        let (created, job) = match self
            .begin_backup(
                domain,
                disks,
                dest,
                from.as_deref(),
                &stamp,
                &checkpoint_name,
            )
            .await
        {
            Ok(job) => (checkpoint_name, job),
            Err(error) => {
                let (Some(stale), IncrementFailure::InconsistentCheckpoint) =
                    (from.take(), IncrementFailure::from(&error))
                else {
                    return Err(error);
                };
                warn!(
                    domain,
                    checkpoint = stale,
                    %error,
                    "libvirt refused the checkpoint, writing a new full image"
                );
                self.clear_for_full(domain, disks, dest, limit).await?;
                // Under a name of its own: libvirt may have registered the
                // refused job's checkpoint, and if it also cannot be deleted,
                // asking for the same name again would be refused in turn and
                // leave the domain stuck. The suffix sorts after the refused
                // name, so the next run continues from this checkpoint and not
                // that one.
                let full_name = format!("{checkpoint_name}-full");
                let job = self
                    .begin_backup(domain, disks, dest, None, &stamp, &full_name)
                    .await?;
                (full_name, job)
            }
        };

        let forced_full = from.is_none();
        let suffix = Self::backup_suffix(from.as_deref(), &stamp);

        if let Err(error) = self.wait_for_job(domain, dest, deadline).await {
            job.discard().await;
            return Err(error);
        }
        job.finished();

        // The new full exists now, so the chain it replaces can go and it can
        // take the name. A failure anywhere above returns before this, leaving
        // the previous chain untouched and nothing of this run behind.
        //
        // The checkpoint is recorded last. A run that stops between the two
        // leaves the chain one image ahead of its recorded checkpoint, and
        // the next run, finding a newer checkpoint than the recorded one,
        // writes a full image rather than trusting the chain.
        if forced_full {
            self.place_images(dest, disks, &suffix, "full.qcow2")
                .await?;
        } else {
            self.record_chain(dest, disks, &suffix).await?;
        }
        Self::record_checkpoint(dest, &created).await?;

        Ok(if from.is_some() {
            VmRunAction::Increment
        } else {
            VmRunAction::FullImage
        })
    }

    /// Makes way for a full image: refuses one that cannot fit the domain's
    /// limit or the staging filesystem before anything is touched, then drops
    /// the checkpoints of the chain it replaces, which can no longer be
    /// continued.
    async fn clear_for_full(
        &self,
        domain: &str,
        disks: &[Disk],
        dest: &Path,
        limit: u64,
    ) -> Result<(), VmError> {
        let needed = Self::check_full_fits(domain, disks, limit).await?;
        self.clear_for(domain, dest, needed).await
    }

    /// Makes way for new images of `needed` bytes that replace everything the
    /// domain's directory holds.
    async fn clear_for(&self, domain: &str, dest: &Path, needed: u64) -> Result<(), VmError> {
        self.make_room(domain, dest, needed, Self::stored_images(dest))
            .await?;
        Self::forget_checkpoint(dest).await?;
        self.drop_checkpoints(domain).await;
        Ok(())
    }

    /// The space on the staging filesystem, when writing `needed` more bytes
    /// would leave less than the headroom free. `None` when it fits, or when
    /// the filesystem cannot be measured.
    async fn space_short_of(&self, dest: &Path, needed: u64) -> Option<FsSpace> {
        self.space.measure(dest).await.filter(|space| {
            space.available < needed.saturating_add(space.headroom(self.min_headroom))
        })
    }

    /// Every image file in a domain's directory: the current chain or copy,
    /// and whatever earlier runs left behind. A new full image or a new copy
    /// replaces all of them.
    async fn stored_images(dest: &Path) -> Vec<PathBuf> {
        let mut images = Vec::new();
        let Ok(mut entries) = tokio::fs::read_dir(dest).await else {
            return images;
        };
        while let Ok(Some(entry)) = entries.next_entry().await {
            let path = entry.path();
            if is_staged_image(&path) {
                images.push(path);
            }
        }
        images
    }

    /// Makes sure `needed` bytes fit on the staging filesystem with the
    /// headroom to spare, before anything of the run is written.
    ///
    /// The previous images normally stay until the new ones are complete, so
    /// a failed run leaves them restorable. When the filesystem only has room
    /// for the new images in place of the old ones, keeping both is what
    /// fills the disk and fails the guest's writes mid-job, and every later
    /// run would fail the same way with the old images never going anywhere.
    /// So `replaceable`, the files the run is about to replace anyway, are
    /// deleted up front. That gives up the local copy only: the archive the
    /// last successful run went into still holds them.
    ///
    /// When even that is not enough the run is refused with nothing deleted,
    /// and the reason names the figures. A run that writes nothing needs no
    /// room, however full the filesystem is.
    async fn make_room(
        &self,
        domain: &str,
        dest: &Path,
        needed: u64,
        replaceable: impl Future<Output = Vec<PathBuf>>,
    ) -> Result<(), VmError> {
        if needed == 0 {
            return Ok(());
        }
        let Some(space) = self.space_short_of(dest, needed).await else {
            return Ok(());
        };
        // Only listed once room has to be made: a run with space to spare
        // never reads the directory for it.
        let replaceable = replaceable.await;
        let headroom = space.headroom(self.min_headroom);
        let reclaimable = futures_util::future::join_all(replaceable.iter().map(|p| path_usage(p)))
            .await
            .into_iter()
            .fold(0, u64::saturating_add);
        let with_reclaimed = space.available.saturating_add(reclaimable);

        if with_reclaimed < needed.saturating_add(headroom) {
            let counting = if reclaimable > 0 {
                format!(
                    " ({} counting the previous images this run would replace)",
                    format_bytes(with_reclaimed)
                )
            } else {
                String::new()
            };
            return Err(VmError::NoSpace(format!(
                "not enough free space on the staging filesystem to stage {domain}: it needs \
                 about {} plus {} kept free, and {} has {} free{counting}. Nothing was deleted or \
                 written. {STAGING_REMEDY}",
                format_bytes(needed),
                format_bytes(headroom),
                self.config.staging_dir,
                format_bytes(space.available),
            )));
        }

        // Deleting stops being undoable at the first file, so anything that
        // would make a deletion fail is looked for before any is made. A
        // directory or other non-file where an image should be is the case
        // that fails one deletion while the others succeed; a refused
        // directory permission fails the chain first, below, before any
        // image. Without this, a refused run would still have cost the
        // images that did delete, for no room gained.
        let not_files: Vec<String> =
            futures_util::future::join_all(replaceable.iter().map(|path| async move {
                match tokio::fs::symlink_metadata(path).await {
                    Ok(metadata) if !metadata.is_file() => Some(path.display().to_string()),
                    _ => None,
                }
            }))
            .await
            .into_iter()
            .flatten()
            .collect();
        if !not_files.is_empty() {
            return Err(VmError::NoSpace(format!(
                "not enough free space on the staging filesystem to stage {domain}, and the \
                 previous images that would have made room cannot all be deleted: {} {} not a \
                 file. Nothing was deleted or written. Remove {} from {}, or free up space there.",
                not_files.join(", "),
                if not_files.len() == 1 { "is" } else { "are" },
                if not_files.len() == 1 { "it" } else { "them" },
                dest.display(),
            )));
        }

        let (free, needed) = (format_bytes(space.available), format_bytes(needed));
        warn!(
            domain,
            free,
            needed,
            "too little free space to keep the previous images while the new ones are written, \
             deleting them first; the last archive still holds them"
        );
        // The chain goes first: a chain naming images that are gone would be
        // read as complete by the next run and by a restore, while without
        // one the next run knows to start over.
        //
        // It is awaited on its own, before any image: the images are removed
        // concurrently, and only finishing the chain's removal before theirs
        // starts keeps a run killed partway from leaving a chain behind that
        // names an image already gone. A chain that cannot be removed leaves
        // every image in place for the same reason.
        let refuse = |not_deleted: &[String]| {
            VmError::NoSpace(format!(
                "not enough free space on the staging filesystem to stage {domain}, and the \
                 previous images that would have made room could not be deleted ({}). \
                 {STAGING_REMEDY}",
                not_deleted.join("; ")
            ))
        };
        let why_not = |path: &Path, outcome: std::io::Result<()>| {
            outcome
                .err()
                .map(|error| format!("{}: {error}", path.display()))
        };
        let chain = dest.join(CHAIN_FILE);
        if let Some(why) = why_not(&chain, remove_if_present(&chain).await) {
            return Err(refuse(&[why]));
        }

        let not_deleted: Vec<String> = futures_util::future::join_all(
            replaceable
                .iter()
                .map(|path| async move { why_not(path, remove_if_present(path).await) }),
        )
        .await
        .into_iter()
        .flatten()
        .collect();

        // Space that could not be given back is not there for the new
        // images, and carrying on would run the disk full after all. Only a
        // file whose own unlink fails gets this far, since everything that
        // is not a file was refused above before anything was deleted.
        not_deleted
            .is_empty()
            .then_some(())
            .ok_or_else(|| refuse(&not_deleted))
    }

    /// The suffix of the images a backup writes: an increment carries its
    /// run's stamp, a full image is written under `.part` until it replaces
    /// the chain.
    fn backup_suffix(from: Option<&str>, stamp: &str) -> String {
        from.map_or_else(
            || "full.qcow2.part".to_owned(),
            |_| format!("{stamp}.qcow2"),
        )
    }

    /// Starts a push-mode backup job of `disks` into `dest`, an increment
    /// from the checkpoint `from` or a full image without one, and has it
    /// create the checkpoint `checkpoint_name` for the next run.
    ///
    /// From the moment `backup-begin` is asked for until the chain records
    /// the job, its checkpoint is one the chain does not end at. The returned
    /// job - and, while `backup-begin` itself is still running, the run being
    /// dropped - aborts the job, deletes that checkpoint and removes what the
    /// job wrote unless the run marks it finished: an incremental suffix
    /// carries a fresh millisecond stamp, so nothing later would ever reuse
    /// or overwrite a partial image, and it would count against the domain's
    /// limit on every later run.
    async fn begin_backup(
        &self,
        domain: &str,
        disks: &[Disk],
        dest: &Path,
        from: Option<&str>,
        stamp: &str,
        checkpoint_name: &str,
    ) -> Result<UnfinishedJob, VmError> {
        let suffix = Self::backup_suffix(from, stamp);
        let backup_xml = Self::backup_xml(dest, disks, from, &suffix);
        let checkpoint_xml = Self::checkpoint_xml(disks, checkpoint_name);
        Self::remove_stale_documents(dest).await;
        let backup_file = JobDocument::Backup.path(dest, checkpoint_name);
        let checkpoint_file = JobDocument::Checkpoint.path(dest, checkpoint_name);
        Self::write_document(&backup_file, &backup_xml).await?;
        Self::write_document(&checkpoint_file, &checkpoint_xml).await?;

        Self::remove_images(dest, disks, &suffix).await;

        // Stale statistics from an earlier job would otherwise be read as this
        // job's result.
        let _ = self.virsh(&["domjobinfo", domain, "--completed"]).await;

        // Armed before `backup-begin` runs: libvirt creates the checkpoint as
        // the job starts, so a run dropped while waiting for `backup-begin`
        // to return would otherwise leave that checkpoint behind, and the
        // job's XML files with it.
        let job = UnfinishedJob::new(
            self.virsh_tool(),
            domain,
            checkpoint_name,
            disks
                .iter()
                .map(|disk| dest.join(format!("{}.{suffix}", disk.target)))
                .chain([backup_file.clone(), checkpoint_file.clone()])
                .collect(),
        );
        let started = self
            .virsh(&[
                "backup-begin",
                domain,
                &backup_file.to_string_lossy(),
                &checkpoint_file.to_string_lossy(),
            ])
            .await;
        let _ = tokio::fs::remove_file(&backup_file).await;
        let _ = tokio::fs::remove_file(&checkpoint_file).await;
        match started {
            Ok(_) => Ok(job),
            Err(error) => {
                // A job that did not start has nothing to abort, and what to
                // do with a checkpoint libvirt refused is the caller's call.
                job.finished();
                // It may still have created its targets.
                Self::remove_images(dest, disks, &suffix).await;
                Err(error)
            }
        }
    }

    /// Removes the images `<target>.<suffix>` of every disk, if present.
    async fn remove_images(dest: &Path, disks: &[Disk], suffix: &str) {
        for disk in disks {
            let _ = tokio::fs::remove_file(dest.join(format!("{}.{suffix}", disk.target))).await;
        }
    }

    /// The largest increment of the current chain, used to guess how big the
    /// next one will be.
    async fn largest_increment(&self, dest: &Path) -> u64 {
        let Ok(mut entries) = tokio::fs::read_dir(dest).await else {
            return 0;
        };
        let mut largest = 0;
        while let Ok(Some(entry)) = entries.next_entry().await {
            let path = entry.path();
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            if name.ends_with(".qcow2") && !name.ends_with(".full.qcow2") {
                largest = largest.max(path_usage(&path).await);
            }
        }
        largest
    }

    /// Writes one of the XML documents libvirt reads, next to the staged
    /// images so a leftover file is obvious.
    async fn write_document(path: &Path, body: &str) -> Result<(), VmError> {
        tokio::fs::write(path, body)
            .await
            .map_err(|source| VmError::Io {
                action: format!("write {}", path.display()),
                source,
            })
    }

    /// Removes the documents of jobs whose run never got to remove them -
    /// an agent killed while `backup-begin` ran. Each job's documents carry
    /// its own name, so nothing else would ever replace them.
    async fn remove_stale_documents(dest: &Path) {
        Self::remove_files(dest, JobDocument::is_one).await;
    }

    /// Removes the files of a domain's directory that `unwanted` picks.
    async fn remove_files(dest: &Path, unwanted: fn(&Path) -> bool) {
        let Ok(mut entries) = tokio::fs::read_dir(dest).await else {
            return;
        };
        while let Ok(Some(entry)) = entries.next_entry().await {
            let path = entry.path();
            if unwanted(&path) {
                let _ = tokio::fs::remove_file(path).await;
            }
        }
    }

    /// The backup document libvirt reads: push mode, one target file per disk,
    /// and an `<incremental>` element when this run is an increment.
    fn backup_xml(dest: &Path, disks: &[Disk], from: Option<&str>, suffix: &str) -> String {
        let mut xml = String::from("<domainbackup mode=\"push\">\n");
        if let Some(from) = from {
            let _ = writeln!(xml, "  <incremental>{}</incremental>", escape_xml(from));
        }
        xml.push_str("  <disks>\n");
        for disk in disks {
            let target = dest.join(format!("{}.{suffix}", disk.target));
            let _ = writeln!(
                xml,
                "    <disk name=\"{}\" backup=\"yes\" type=\"file\">\n      <driver \
                 type=\"qcow2\"/>\n      <target file=\"{}\"/>\n    </disk>",
                escape_xml(&disk.target),
                escape_xml(&target.to_string_lossy())
            );
        }
        xml.push_str("  </disks>\n</domainbackup>\n");
        xml
    }

    /// The checkpoint document libvirt reads, which is what makes the next run
    /// able to write only what changed.
    fn checkpoint_xml(disks: &[Disk], name: &str) -> String {
        let mut xml = format!(
            "<domaincheckpoint>\n  <name>{}</name>\n  <disks>\n",
            escape_xml(name)
        );
        for disk in disks {
            let _ = writeln!(
                xml,
                "    <disk name=\"{}\" checkpoint=\"bitmap\"/>",
                escape_xml(&disk.target)
            );
        }
        xml.push_str("  </disks>\n</domaincheckpoint>\n");
        xml
    }

    /// Waits for a domain's backup job, then reports whether it completed.
    ///
    /// While the job runs, the free space it leaves on the staging filesystem
    /// is measured on every poll. A push-mode job copies clusters out before
    /// the guest overwrites them, and when that copy cannot be written QEMU
    /// fails the guest's write instead. A job that runs the staging disk full
    /// therefore hands the guest I/O errors on its own disks, which is what
    /// takes a `TrueNAS` guest down with errors on its boot pool. Aborting the
    /// job first costs only this run.
    async fn wait_for_job(
        &self,
        domain: &str,
        dest: &Path,
        deadline: tokio::time::Instant,
    ) -> Result<(), VmError> {
        loop {
            let running = self
                .virsh(&["domjobinfo", domain])
                .await
                .unwrap_or_default()
                .lines()
                .find_map(|line| line.trim().strip_prefix("Job type:"))
                .map(JobType::from_str)
                .and_then(Result::ok)
                .unwrap_or_default();

            if !running.is_running() {
                break;
            }
            let filling = self
                .space
                .measure(dest)
                .await
                .filter(|space| space.available < space.abort_below(self.min_headroom));
            if let Some(space) = filling {
                let _ = self.virsh(&["domjobabort", domain]).await;
                return Err(VmError::NoSpace(format!(
                    "the backup job for {domain} was aborted because the staging filesystem \
                     holding {} was down to {} free. Letting it fill up would have failed the \
                     guest's own disk writes while the job ran. {STAGING_REMEDY}",
                    self.config.staging_dir,
                    format_bytes(space.available)
                )));
            }
            if tokio::time::Instant::now() >= deadline {
                let _ = self.virsh(&["domjobabort", domain]).await;
                return Err(VmError::Job(format!(
                    "the backup job for {domain} timed out after {} seconds",
                    self.config.timeout_seconds
                )));
            }
            tokio::time::sleep(self.job_poll_interval).await;
        }

        let report = JobReport::parse(
            &self
                .virsh(&["domjobinfo", domain, "--completed"])
                .await
                .unwrap_or_default(),
        );
        if report.completed() {
            return Ok(());
        }

        // A full staging disk is the usual reason a job fails, and libvirt
        // does not always say so; when the space is short, saying so is the
        // most useful thing the message can do.
        let mut message = report.describe(domain);
        if let Some(space) = self.space_short_of(dest, 0).await {
            let _ = write!(
                message,
                " The staging filesystem holding {} has only {} free, which is the likely cause. \
                 {STAGING_REMEDY}",
                self.config.staging_dir,
                format_bytes(space.available)
            );
        }
        Err(VmError::Job(message))
    }

    /// What each disk consists of and in which format, by the definition the
    /// domain currently has.
    async fn inspect_disks(
        &self,
        xml: &DomainXml,
        disks: &[Disk],
    ) -> Result<Vec<DiskImage>, VmError> {
        let inspected = disks.iter().map(|disk| async move {
            let Some(format) = xml.disk_format(&disk.target) else {
                return Err(VmError::Job(format!(
                    "the domain's definition has no disk {}, so its format is unknown",
                    disk.target
                )));
            };
            self.inspect_image(&disk.source, &format).await
        });
        futures_util::future::try_join_all(inspected).await
    }

    /// Where the snapshot named `snapshot` puts the overlay of one disk.
    ///
    /// Beside an image file, where QEMU is already allowed to write. A block
    /// device has no such place - `/dev` is in memory, and an overlay there
    /// would eat it - so its overlay goes into the domain's staging
    /// directory. Anything else is not on this host to be copied at all.
    async fn overlay_path(disk: &Disk, dest: &Path, snapshot: &str) -> Result<PathBuf, VmError> {
        let source = &disk.source;
        let metadata = tokio::fs::metadata(source)
            .await
            .map_err(|error| VmError::Io {
                action: format!("read {}", source.display()),
                source: error,
            })?;
        let on_block_device = is_block_device(&metadata);
        if !on_block_device && !metadata.is_file() {
            return Err(VmError::Job(format!(
                "disk {} is on {}, which is neither a file nor a block device",
                disk.target,
                source.display()
            )));
        }
        Ok(Self::overlay_beside(disk, dest, snapshot, on_block_device))
    }

    /// The overlay path of a disk known to be on a file or a block device.
    fn overlay_beside(disk: &Disk, dest: &Path, snapshot: &str, on_block_device: bool) -> PathBuf {
        let (dir, image) = if on_block_device {
            (dest, disk.target.as_str().into())
        } else {
            let source = &disk.source;
            (
                source.parent().unwrap_or(dest),
                source.file_name().unwrap_or_default().to_string_lossy(),
            )
        };
        dir.join(format!("{image}.{snapshot}"))
    }

    /// Which devices of a running domain a snapshot for its fallback copy
    /// covers. A read-only disk is left out along with the devices that are
    /// not staged: nothing writes to it, and libvirt could not merge it back.
    async fn plan_snapshot(
        xml: &DomainXml,
        devices: Vec<BlockDevice>,
        dest: &Path,
        stamp: &str,
    ) -> Result<SnapshotPlan, VmError> {
        let name = overlay::snapshot_name(stamp);
        let targets: Vec<String> = devices.iter().map(|d| d.target.clone()).collect();
        let written = VmStager::disks_among(devices)
            .into_iter()
            .filter(|disk| !xml.disk_is_read_only(&disk.target));
        let overlays: Vec<(String, PathBuf)> =
            futures_util::future::try_join_all(written.map(|disk| {
                let name = &name;
                async move {
                    let overlay = Self::overlay_path(&disk, dest, name).await?;
                    Ok::<_, VmError>((disk.target, overlay))
                }
            }))
            .await?;
        let excluded = targets
            .into_iter()
            .filter(|target| !overlays.iter().any(|(covered, _)| covered == target))
            .collect();
        Ok(SnapshotPlan {
            name,
            overlays,
            excluded,
        })
    }

    /// Copies a live domain that cannot do incremental backups, taking the
    /// copy from a temporary external snapshot so the images are consistent.
    async fn copy_running(
        &self,
        domain: &str,
        dest: &Path,
        limit: u64,
        hold: &DomainHold,
    ) -> Result<(), VmError> {
        let stamp = Timestamp::now().strftime("%Y%m%dT%H%M%S%3fZ");

        // Everything that can be found out is found out before the domain is
        // moved onto an overlay: a missing `qemu-img` or a broken backing
        // chain fails here, with the domain untouched.
        let devices = self.block_devices(domain).await?;
        let disks = Self::disks_among(devices.clone());
        let xml = DomainXml::new(self.virsh(&["dumpxml", domain]).await?);
        let images = self.inspect_disks(&xml, &disks).await?;
        let plan = Self::plan_snapshot(&xml, devices, dest, &stamp).await?;

        // A fresh copy replaces whatever the directory held, exactly as a
        // full image does, so it makes way for itself the same way.
        let needed = futures_util::future::join_all(images.iter().map(DiskImage::size))
            .await
            .into_iter()
            .fold(0, u64::saturating_add);
        Self::check_limit(domain, needed, limit)?;
        self.clear_for(domain, dest, needed).await?;

        // The previous copy normally stays on disk until this one is
        // complete. This path runs on every FullCopy backup, so clearing
        // first would mean any failure - a snapshot libvirt refuses, a
        // stalled copy, a host under load - destroys the last local copy of
        // the domain and leaves nothing in its place. `check_limit`
        // guards the case where the new copy would not fit its limit; it
        // cannot guard the rest.
        //
        // The one exception is `make_room` above: when the staging
        // filesystem only has room for the new copy in place of the old one,
        // it has already deleted the old one, because keeping both would
        // fill the disk instead. The last archive still holds that copy, so
        // a failure here costs the local copy, not the backup.
        //
        // The cost is that the directory transiently holds both copies, so a
        // forced full can exceed the domain's limit while it runs. The limit
        // governs the resting state, which `stage_included` still measures
        // after the swap, and the alternative is a window with no restorable
        // copy at all.
        let suffix = format!("{stamp}.img.part");
        let parts: Vec<PathBuf> = disks
            .iter()
            .map(|disk| dest.join(format!("{}.{suffix}", disk.target)))
            .collect();
        let _unplaced = PartFiles::new(parts.clone(), self.task_registry.clone());

        let snapshot = if plan.overlays.is_empty() {
            None
        } else {
            Some(TemporarySnapshot::take(self.virsh_tool(), domain, plan, Arc::clone(hold)).await?)
        };

        let mut copied = Ok(());
        for (image, part) in images.iter().zip(&parts) {
            copied = self.copy_image(image, part).await;
            if copied.is_err() {
                break;
            }
        }

        // The overlays have to be merged back whether or not the copy worked,
        // otherwise the domain keeps running on them. A run that is dropped
        // before it gets here has them merged all the same.
        let merged = match snapshot {
            Some(snapshot) => snapshot.merge().await,
            None => Ok(()),
        };
        match (copied, merged) {
            (Ok(()), merged) => merged?,
            (Err(error), Ok(())) => return Err(error),
            (Err(copy), Err(merge)) => {
                return Err(VmError::Job(format!("{copy}. In addition: {merge}")));
            }
        }

        // Every disk copied, so the new copies can take the place of the old
        // ones. Doing that disk by disk after deleting them all first is what
        // left a multi-disk domain with nothing for the disks whose turn had
        // not come yet.
        self.place_images(dest, &disks, &suffix, "img").await
    }

    /// Copies a shut off domain, skipping disks that have not changed since
    /// the last run.
    async fn copy_offline(
        &self,
        domain: &str,
        disks: &[Disk],
        dest: &Path,
        limit: u64,
    ) -> Result<VmRunAction, VmError> {
        // Each disk is measured once: all of them against the domain's limit,
        // which governs the whole copy, and the changed ones for the room
        // this run needs on the staging filesystem.
        let xml = DomainXml::new(self.virsh(&["dumpxml", domain]).await?);
        let images = self.inspect_disks(&xml, disks).await?;
        let sizes = futures_util::future::join_all(images.iter().map(DiskImage::size)).await;
        Self::check_limit(
            domain,
            sizes.iter().copied().fold(0, u64::saturating_add),
            limit,
        )?;

        // Only the disks that changed are copied, so only they need room, and
        // only their previous copies are replaced. A shut off domain whose
        // disks are all unchanged writes nothing and needs no space at all.
        let unchanged = futures_util::future::join_all(disks.iter().zip(&images).map(
            |(disk, image)| async move {
                let target = dest.join(format!("{}.img", disk.target));
                self.is_current(image, &target).await
            },
        ))
        .await;
        let changed: Vec<&Disk> = disks
            .iter()
            .zip(&unchanged)
            .filter(|(_, unchanged)| !**unchanged)
            .map(|(disk, _)| disk)
            .collect();
        let needed = sizes
            .iter()
            .zip(&unchanged)
            .filter(|(_, unchanged)| !**unchanged)
            .map(|(size, _)| *size)
            .fold(0, u64::saturating_add);
        // The copies of unchanged disks stay; everything else this run
        // rewrites or deletes anyway.
        let changed_copies: Vec<PathBuf> = changed
            .iter()
            .map(|disk| dest.join(format!("{}.img", disk.target)))
            .collect();
        let replaceable = async {
            Self::stored_images(dest)
                .await
                .into_iter()
                .filter(|path| {
                    path.extension().is_none_or(|ext| ext != "img") || changed_copies.contains(path)
                })
                .collect()
        };
        self.make_room(domain, dest, needed, replaceable).await?;
        self.drop_checkpoints(domain).await;

        let stamp = Timestamp::now().strftime("%Y%m%dT%H%M%S%3fZ");
        let part_of = |disk: &Disk| dest.join(format!("{}.{stamp}.img.part", disk.target));
        let _unplaced = PartFiles::new(
            changed.iter().map(|disk| part_of(disk)).collect(),
            self.task_registry.clone(),
        );

        let mut copied = false;
        let mut chain = String::new();
        for ((disk, image), unchanged) in disks.iter().zip(&images).zip(unchanged) {
            let target = dest.join(format!("{}.img", disk.target));
            if unchanged {
                info!(
                    domain,
                    target = disk.target,
                    "unchanged, keeping the previous copy"
                );
            } else {
                // Copy beside the target and rename into place, so the
                // previous good copy is only replaced once this one is
                // complete. An in-place overwrite that dies partway leaves a
                // truncated file carrying a fresh mtime, which
                // `is_unchanged` would then read as newer than the source
                // and keep forever - a corrupt image in every later archive,
                // with nothing ever reported.
                let partial = part_of(disk);
                self.copy_image(image, &partial).await?;
                tokio::fs::rename(&partial, &target)
                    .await
                    .map_err(|source| VmError::Io {
                        action: format!("place {}", target.display()),
                        source,
                    })?;
                copied = true;
            }
            let _ = writeln!(chain, "{} {}.img", disk.target, disk.target);
        }

        // A domain that was staged incrementally while it was running leaves a
        // qcow2 chain behind; the copies replace it.
        let Ok(mut entries) = tokio::fs::read_dir(dest).await else {
            return Ok(VmRunAction::Copy);
        };
        while let Ok(Some(entry)) = entries.next_entry().await {
            // `.part` is the debris of a copy that died before its rename;
            // it is never referenced by the chain, so it is only wasting the
            // domain's budget.
            let path = entry.path();
            if path
                .extension()
                .is_some_and(|ext| ext == "qcow2" || ext == "part")
            {
                let _ = tokio::fs::remove_file(path).await;
            }
        }

        Self::forget_checkpoint(dest).await?;
        tokio::fs::write(dest.join(CHAIN_FILE), chain)
            .await
            .map_err(|source| VmError::Io {
                action: format!("write {}", dest.join(CHAIN_FILE).display()),
                source,
            })?;

        Ok(if copied {
            VmRunAction::Copy
        } else {
            VmRunAction::Unchanged
        })
    }

    /// Whether the copy of a disk can be kept: nothing the disk consists of
    /// changed since, and it holds the whole disk. An older agent copied only
    /// the top file of a disk with a backing file, and such a copy is never
    /// current, however recent.
    async fn is_current(&self, image: &DiskImage, copy: &Path) -> bool {
        let unchanged = futures_util::future::join_all(
            image
                .files
                .iter()
                .map(|file| Self::is_unchanged(file, copy)),
        )
        .await
        .into_iter()
        .all(|unchanged| unchanged);
        unchanged && (image.is_standalone() || self.stands_alone(image, copy).await)
    }

    /// Whether a previous copy is still current, judged by modification time.
    async fn is_unchanged(source: &Path, copy: &Path) -> bool {
        let (Ok(source_meta), Ok(copy_meta)) = (
            tokio::fs::metadata(source).await,
            tokio::fs::metadata(copy).await,
        ) else {
            return false;
        };
        let (Ok(source_time), Ok(copy_time)) = (source_meta.modified(), copy_meta.modified())
        else {
            return false;
        };
        source_time <= copy_time
    }
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    mod fallback_copy;

    use tempfile::TempDir;

    use super::*;

    /// A stager the backup engine builds registers its `virsh` and
    /// `qemu-img` children with the engine's own registry, the one shutdown
    /// drains, and uses the configuration it was given.
    #[tokio::test]
    async fn a_stager_from_the_backup_engine_shares_its_task_registry() {
        let registry = TaskRegistry::default();
        let config = VmSnapshotConfig {
            enabled: true,
            staging_dir: "/srv/vm-staging".to_owned(),
            ..VmSnapshotConfig::default()
        };

        let stager = crate::backup::BackupEngine::new(registry.clone()).vm_stager(config.clone());

        assert_eq!(stager.config, config);
        stager.task_registry.register(tokio::spawn(async {}));
        assert_eq!(registry.pending_count(), 1);
    }

    #[cfg(not(unix))]
    #[tokio::test]
    async fn a_host_without_libvirt_refuses_virtual_machines() {
        let stager = VmStager::new(VmSnapshotConfig::default(), TaskRegistry::default());

        let error = stager.scan().await.unwrap_err();

        assert!(
            matches!(&error, VmError::Spawn { source, .. }
                if source.kind() == std::io::ErrorKind::Unsupported),
            "{error}"
        );
        assert!(
            error.to_string().contains("only Linux hosts run"),
            "{error}"
        );
    }

    #[cfg(unix)]
    /// The single outcome of a one-domain host.
    fn only(outcomes: &[VmSnapshotOutcome]) -> &VmSnapshotOutcome {
        outcomes.first().expect("one outcome")
    }

    /// A host built out of the libvirt doubles in `tests/mock-virt`, so the
    /// staging logic is exercised end to end without libvirt.
    struct FakeHost {
        root: TempDir,
    }

    impl FakeHost {
        async fn new() -> Self {
            let root = TempDir::new().expect("temp dir");
            for dir in ["state", "images", "stage"] {
                tokio::fs::create_dir_all(root.path().join(dir))
                    .await
                    .expect("create dir");
            }
            Self { root }
        }

        fn state(&self) -> PathBuf {
            self.root.path().join("state")
        }

        fn staging_dir(&self) -> String {
            self.root
                .path()
                .join("stage")
                .to_string_lossy()
                .into_owned()
        }

        /// Defines a domain with one disk of `size_kib` allocated bytes.
        async fn define(&self, name: &str, state: &str, image: &str, size_kib: usize) -> PathBuf {
            let source = self.root.path().join("images").join(image);
            tokio::fs::write(&source, vec![0u8; size_kib.saturating_mul(1024)])
                .await
                .expect("write image");

            let state_dir = self.state();
            append(&state_dir.join("domains"), &format!("{name}\n")).await;
            append(&state_dir.join("states"), &format!("{name} {state}\n")).await;
            append(
                &state_dir.join(format!("disks-{name}")),
                &format!("file disk vda {}\n", source.display()),
            )
            .await;
            source
        }

        #[cfg(unix)]
        /// Adds another disk to a domain that is already defined, so the
        /// multi-disk case - the ordinary one, and the one a per-disk swap
        /// gets wrong - can be exercised.
        async fn add_disk(&self, name: &str, target: &str, image: &str, size_kib: usize) {
            let source = self.root.path().join("images").join(image);
            tokio::fs::write(&source, vec![0u8; size_kib.saturating_mul(1024)])
                .await
                .expect("write image");
            append(
                &self.state().join(format!("disks-{name}")),
                &format!("file disk {target} {}\n", source.display()),
            )
            .await;
        }

        fn stager(&self, config: VmSnapshotConfig) -> VmStager {
            self.stager_with_env(config, Vec::new())
        }

        fn stager_with_env(
            &self,
            config: VmSnapshotConfig,
            mut extra_env: Vec<(String, String)>,
        ) -> VmStager {
            let mocks = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("..")
                .join("..")
                .join("tests")
                .join("mock-virt");
            extra_env.push((
                "MOCK_VIRT_STATE".to_owned(),
                self.state().to_string_lossy().into_owned(),
            ));
            VmStager::with_binaries(
                config,
                mocks.join("virsh"),
                mocks.join("qemu-img"),
                extra_env,
            )
        }

        fn config(&self) -> VmSnapshotConfig {
            VmSnapshotConfig {
                enabled: true,
                staging_dir: self.staging_dir(),
                ..VmSnapshotConfig::default()
            }
        }

        #[cfg(unix)]
        fn staged(&self, domain: &str) -> PathBuf {
            self.root.path().join("stage").join(domain)
        }

        #[cfg(unix)]
        async fn chain(&self, domain: &str) -> String {
            tokio::fs::read_to_string(self.staged(domain).join(CHAIN_FILE))
                .await
                .unwrap_or_default()
        }

        #[cfg(unix)]
        /// The backup document the double recorded for the most recent run.
        async fn last_backup_xml(&self, domain: &str) -> String {
            tokio::fs::read_to_string(self.state().join(format!("last-backup-{domain}.xml")))
                .await
                .unwrap_or_default()
        }

        /// Every call the doubles received so far, one per line.
        async fn calls(&self) -> String {
            tokio::fs::read_to_string(self.state().join("calls.log"))
                .await
                .unwrap_or_default()
        }

        #[cfg(unix)]
        /// One run with the default settings and the doubles' `env`.
        async fn stage_with(&self, env: &[(&str, &str)]) -> Vec<VmSnapshotOutcome> {
            let env = env
                .iter()
                .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
                .collect();
            self.stager_with_env(self.config(), env)
                .stage_all()
                .await
                .unwrap()
        }

        #[cfg(unix)]
        async fn checkpoints(&self, domain: &str) -> Vec<String> {
            tokio::fs::read_to_string(self.state().join(format!("checkpoints-{domain}")))
                .await
                .unwrap_or_default()
                .lines()
                .filter(|line| !line.trim().is_empty())
                .map(ToOwned::to_owned)
                .collect()
        }
    }

    #[cfg(unix)]
    /// Asserts that a run staged its one domain without an error, the way
    /// `action` says.
    fn assert_staged(outcomes: &[VmSnapshotOutcome], action: VmRunAction) {
        let outcome = only(outcomes);
        assert!(outcome.error.is_none(), "{:?}", outcome.error);
        assert_eq!(outcome.action, action);
    }

    #[cfg(unix)]
    /// Settings that leave `domain` out of staging.
    fn excluding(host: &FakeHost, domain: &str) -> VmSnapshotConfig {
        let mut config = host.config();
        config.domains = vec![shared::vm::VmDomainConfig {
            name: domain.to_owned(),
            included: Some(false),
            limit_bytes: None,
        }];
        config
    }

    /// A build of the staged domain in `source` as `web01-restored`, its
    /// images placed in `images`.
    fn restore_request(
        source: &Path,
        images: &Path,
        action: shared::vm::VmBuildAction,
    ) -> VmBuildRequest {
        VmBuildRequest {
            source_dir: source.to_string_lossy().into_owned(),
            name: "web01-restored".to_owned(),
            image_dir: images.to_string_lossy().into_owned(),
            action,
        }
    }

    async fn append(path: &Path, line: &str) {
        let mut existing = tokio::fs::read_to_string(path).await.unwrap_or_default();
        existing.push_str(line);
        tokio::fs::write(path, existing).await.expect("append");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn scan_reports_the_domains_of_the_host() {
        let host = FakeHost::new().await;
        host.define("web01", "running", "web01.qcow2", 8).await;
        host.define("mail01", "shut off", "mail01.raw", 8).await;

        let found = host.stager(host.config()).scan().await.expect("scan");

        assert_eq!(found.len(), 2);
        let web = found.iter().find(|vm| vm.name == "web01").expect("web01");
        assert_eq!(web.state, VmState::Running);
        assert_eq!(web.mode, VmSnapshotMode::Incremental);
        assert_eq!(web.disk_count, 1);
        assert!(web.disk_bytes > 0);

        let mail = found.iter().find(|vm| vm.name == "mail01").expect("mail01");
        assert_eq!(mail.state, VmState::ShutOff);
        assert_eq!(mail.mode, VmSnapshotMode::OfflineCopy);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn scan_reports_an_excluded_domain_as_excluded() {
        let host = FakeHost::new().await;
        host.define("win-ci", "running", "win-ci.qcow2", 8).await;
        let config = excluding(&host, "win-ci");

        let found = host.stager(config).scan().await.expect("scan");
        let vm = found.first().expect("one domain");
        assert_eq!(vm.mode, VmSnapshotMode::Excluded);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_first_run_writes_a_full_image_and_the_next_one_an_increment() {
        let host = FakeHost::new().await;
        host.define("web01", "running", "web01.qcow2", 8).await;
        let stager = host.stager(host.config());

        let first = stager.stage_all().await.unwrap();
        assert_eq!(only(&first).action, VmRunAction::FullImage);
        assert_eq!(only(&first).mode, VmSnapshotMode::Incremental);
        assert!(only(&first).error.is_none(), "{:?}", only(&first).error);
        assert!(is_file(&host.staged("web01").join("vda.full.qcow2")).await);
        assert!(is_file(&host.staged("web01").join("domain.xml")).await);
        assert_eq!(host.chain("web01").await.trim(), "vda vda.full.qcow2");
        assert!(
            !host
                .last_backup_xml("web01")
                .await
                .contains("<incremental>")
        );
        assert_eq!(host.checkpoints("web01").await.len(), 1);

        let second = stager.stage_all().await.unwrap();
        assert_eq!(only(&second).action, VmRunAction::Increment);
        assert!(
            host.last_backup_xml("web01")
                .await
                .contains("<incremental>assimilate-")
        );
        assert_eq!(host.chain("web01").await.lines().count(), 2);
        assert_eq!(host.checkpoints("web01").await.len(), 2);
        assert_eq!(only(&second).chain_length, 1);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_checkpoint_with_a_broken_bitmap_is_replaced_by_a_new_full_image() {
        let host = FakeHost::new().await;
        host.define("web01", "running", "web01.qcow2", 8).await;
        host.stager(host.config()).stage_all().await.unwrap();
        let stale = host.checkpoints("web01").await;

        // The bitmap behind the checkpoint is gone - an unclean shutdown or a
        // host reboot - so libvirt refuses every increment from it. The run
        // must not keep failing on that checkpoint forever.
        let outcomes = host.stage_with(&[("MOCK_VIRT_BROKEN_BITMAP", "1")]).await;

        assert_staged(&outcomes, VmRunAction::FullImage);
        assert!(
            !host
                .last_backup_xml("web01")
                .await
                .contains("<incremental>")
        );
        assert_eq!(host.chain("web01").await.trim(), "vda vda.full.qcow2");
        let fresh = host.checkpoints("web01").await;
        assert_eq!(fresh.len(), 1);
        assert_ne!(fresh, stale);

        // The abandoned checkpoint is deleted with its bitmap, not just
        // forgotten, so stale checkpoints do not pile up on the host.
        let calls = host.calls().await;
        for checkpoint in &stale {
            assert!(
                calls.contains(&format!("virsh checkpoint-delete web01 {checkpoint}\n")),
                "{calls}"
            );
        }

        // Neither does the increment that never started leave a file behind.
        let mut images = Vec::new();
        let mut entries = tokio::fs::read_dir(host.staged("web01")).await.unwrap();
        while let Some(entry) = entries.next_entry().await.unwrap() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.contains(".qcow2") {
                images.push(name);
            }
        }
        assert_eq!(images, vec!["vda.full.qcow2".to_owned()]);

        // The fresh checkpoint has a bitmap, so the chain carries on.
        let next = host.stager(host.config()).stage_all().await.unwrap();
        assert_eq!(only(&next).action, VmRunAction::Increment);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_broken_checkpoint_on_a_multi_disk_domain_is_replaced_for_every_disk() {
        let host = FakeHost::new().await;
        host.define("web01", "running", "web01.qcow2", 8).await;
        host.add_disk("web01", "vdb", "web01-data.qcow2", 8).await;
        host.stager(host.config()).stage_all().await.unwrap();

        let outcomes = host.stage_with(&[("MOCK_VIRT_BROKEN_BITMAP", "1")]).await;

        assert_staged(&outcomes, VmRunAction::FullImage);
        assert_eq!(
            host.chain("web01").await.trim(),
            "vda vda.full.qcow2\nvdb vdb.full.qcow2"
        );
        let backup = host.last_backup_xml("web01").await;
        assert!(backup.contains("<disk name=\"vda\""), "{backup}");
        assert!(backup.contains("<disk name=\"vdb\""), "{backup}");

        // The refused increment left a partial target for each disk; none of
        // them may outlive the run.
        let mut images = Vec::new();
        let mut entries = tokio::fs::read_dir(host.staged("web01")).await.unwrap();
        while let Some(entry) = entries.next_entry().await.unwrap() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.contains(".qcow2") {
                images.push(name);
            }
        }
        images.sort();
        assert_eq!(
            images,
            vec!["vda.full.qcow2".to_owned(), "vdb.full.qcow2".to_owned()]
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_refused_checkpoint_that_cannot_be_deleted_does_not_block_the_full_image() {
        let host = FakeHost::new().await;
        host.define("web01", "running", "web01.qcow2", 8).await;
        host.stager(host.config()).stage_all().await.unwrap();

        // Both at once: libvirt registers the refused job's checkpoint, and
        // no checkpoint can be deleted. The full image must still get a
        // checkpoint of its own rather than collide with the leftover.
        let broken = host.stager_with_env(
            host.config(),
            vec![
                ("MOCK_VIRT_BROKEN_BITMAP".to_owned(), "keep".to_owned()),
                (
                    "MOCK_VIRT_FAIL_CHECKPOINT_DELETE".to_owned(),
                    "all".to_owned(),
                ),
            ],
        );
        let outcomes = broken.stage_all().await.unwrap();

        assert_staged(&outcomes, VmRunAction::FullImage);
        assert_eq!(host.chain("web01").await.trim(), "vda vda.full.qcow2");

        // The leftovers stay, but the newest checkpoint is the full image's,
        // so the next run is an increment from it.
        let checkpoints = host.checkpoints("web01").await;
        assert_eq!(checkpoints.len(), 3, "{checkpoints:?}");
        let next = host.stager(host.config()).stage_all().await.unwrap();
        assert_eq!(only(&next).action, VmRunAction::Increment);
        let fresh = checkpoints.iter().max().cloned().unwrap_or_default();
        assert!(fresh.ends_with("-full"), "{checkpoints:?}");
        assert!(
            host.last_backup_xml("web01")
                .await
                .contains(&format!("<incremental>{fresh}</incremental>"))
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_refused_checkpoint_is_recognised_whatever_the_hosts_locale() {
        let host = FakeHost::new().await;
        host.define("web01", "running", "web01.qcow2", 8).await;
        host.stager(host.config()).stage_all().await.unwrap();

        // The double translates its messages unless it runs in the C locale,
        // as libvirt does on a host with another language configured.
        let broken = host.stager_with_env(
            host.config(),
            vec![
                ("MOCK_VIRT_BROKEN_BITMAP".to_owned(), "1".to_owned()),
                ("MOCK_VIRT_HOST_LOCALE".to_owned(), "de_DE.UTF-8".to_owned()),
            ],
        );
        let outcomes = broken.stage_all().await.unwrap();

        assert_staged(&outcomes, VmRunAction::FullImage);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_checkpoint_left_by_the_refused_increment_does_not_block_the_full_image() {
        let host = FakeHost::new().await;
        host.define("web01", "running", "web01.qcow2", 8).await;
        host.stager(host.config()).stage_all().await.unwrap();

        // libvirt registers the new checkpoint and then refuses the job, so
        // the full image that follows asks for a name that is already taken.
        let outcomes = host
            .stage_with(&[("MOCK_VIRT_BROKEN_BITMAP", "keep")])
            .await;

        assert_staged(&outcomes, VmRunAction::FullImage);
        assert_eq!(host.checkpoints("web01").await.len(), 1);
        let next = host.stager(host.config()).stage_all().await.unwrap();
        assert_eq!(only(&next).action, VmRunAction::Increment);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_increment_that_fails_for_another_reason_keeps_the_chain() {
        let host = FakeHost::new().await;
        host.define("web01", "running", "web01.qcow2", 8).await;
        host.stager(host.config()).stage_all().await.unwrap();
        let chain = host.chain("web01").await;
        let checkpoints = host.checkpoints("web01").await;

        // A refusal that says nothing about the checkpoint - the chain is
        // still good, so nothing of it may be dropped.
        let outcomes = host.stage_with(&[("MOCK_VIRT_FAIL_BACKUP", "1")]).await;

        assert!(only(&outcomes).error.is_some());
        assert!(
            host.last_backup_xml("web01")
                .await
                .contains("<incremental>assimilate-")
        );
        assert_eq!(host.chain("web01").await, chain);
        assert_eq!(host.checkpoints("web01").await, checkpoints);
        let calls = host.calls().await;
        assert!(!calls.contains("checkpoint-delete"), "{calls}");

        // The next run continues the chain it kept.
        let next = host.stager(host.config()).stage_all().await.unwrap();
        assert_eq!(only(&next).action, VmRunAction::Increment);
    }

    /// The checkpoint a run's chain was recorded at, as the staging directory
    /// holds it.
    #[cfg(unix)]
    async fn recorded_checkpoint(host: &FakeHost, domain: &str) -> Option<String> {
        VmStager::recorded_checkpoint(&host.staged(domain)).await
    }

    /// A run that stopped after `backup-begin` - the operator cancelled it,
    /// the agent restarted - leaves libvirt with a checkpoint whose image
    /// never joined the chain. Taking the next increment from it would leave
    /// out every block that run held, and the restore would merge the gap
    /// without a word, so the chain has to start over instead.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_checkpoint_the_chain_never_recorded_starts_a_new_full_image() {
        let host = FakeHost::new().await;
        host.define("web01", "running", "web01.qcow2", 8).await;
        let stager = host.stager(host.config());
        stager.stage_all().await.unwrap();
        stager.stage_all().await.unwrap();
        let recorded = recorded_checkpoint(&host, "web01").await;
        assert_eq!(
            recorded.as_ref(),
            host.checkpoints("web01").await.last(),
            "a finished run records the checkpoint its image was taken at"
        );

        // What the interrupted run left behind: a newer checkpoint, and the
        // image its job wrote, which the chain does not name.
        let orphan = "assimilate-99991231T235959999Z";
        append(
            &host.state().join("checkpoints-web01"),
            &format!("{orphan}\n"),
        )
        .await;
        tokio::fs::write(
            host.staged("web01").join("vda.99991231T235959999Z.qcow2"),
            b"never recorded",
        )
        .await
        .unwrap();

        let outcomes = stager.stage_all().await.unwrap();

        assert_staged(&outcomes, VmRunAction::FullImage);
        assert!(
            !host
                .last_backup_xml("web01")
                .await
                .contains("<incremental>"),
            "no increment may be taken from a checkpoint the chain does not end at"
        );
        assert_eq!(host.chain("web01").await.trim(), "vda vda.full.qcow2");
        assert_eq!(
            staged_names(&host, "web01")
                .await
                .into_iter()
                .filter(|name| is_staged_image(Path::new(name)))
                .collect::<Vec<_>>(),
            vec!["vda.full.qcow2".to_owned()],
            "the unrecorded image goes with the chain it was never part of"
        );
        let checkpoints = host.checkpoints("web01").await;
        assert_eq!(checkpoints.len(), 1, "{checkpoints:?}");
        assert_eq!(
            recorded_checkpoint(&host, "web01").await.as_ref(),
            checkpoints.last()
        );

        let next = stager.stage_all().await.unwrap();
        assert_eq!(only(&next).action, VmRunAction::Increment);
    }

    /// A chain with no recorded checkpoint - staged by an agent that did not
    /// record one, or whose record was lost - cannot be vouched for.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_chain_without_a_recorded_checkpoint_starts_a_new_full_image() {
        let host = FakeHost::new().await;
        host.define("web01", "running", "web01.qcow2", 8).await;
        let stager = host.stager(host.config());
        stager.stage_all().await.unwrap();
        tokio::fs::remove_file(host.staged("web01").join(CHECKPOINT_FILE))
            .await
            .unwrap();

        let outcomes = stager.stage_all().await.unwrap();

        assert_eq!(only(&outcomes).action, VmRunAction::FullImage);
        assert_eq!(host.chain("web01").await.trim(), "vda vda.full.qcow2");
        assert!(recorded_checkpoint(&host, "web01").await.is_some());
    }

    /// A job that fails gives its checkpoint back, so libvirt is where the
    /// chain is and the next run continues it rather than starting over.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_failed_job_gives_back_its_checkpoint_and_the_chain_continues() {
        let host = FakeHost::new().await;
        host.define("web01", "running", "web01.qcow2", 8).await;
        host.stager(host.config()).stage_all().await.unwrap();
        let chain = host.chain("web01").await;
        let checkpoints = host.checkpoints("web01").await;

        let outcomes = host.stage_with(&[("MOCK_VIRT_JOB_FAILED", "1")]).await;

        assert!(only(&outcomes).error.is_some());
        assert_eq!(host.chain("web01").await, chain);
        assert_eq!(host.checkpoints("web01").await, checkpoints);
        assert_eq!(
            recorded_checkpoint(&host, "web01").await.as_ref(),
            checkpoints.last()
        );

        let next = host.stager(host.config()).stage_all().await.unwrap();
        assert_eq!(only(&next).action, VmRunAction::Increment);
        let from = checkpoints.last().cloned().unwrap_or_default();
        assert!(
            host.last_backup_xml("web01")
                .await
                .contains(&format!("<incremental>{from}</incremental>"))
        );
    }

    /// When the failed job's checkpoint cannot be given back, the chain is
    /// no longer where libvirt is, and the next run starts over.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_failed_job_whose_checkpoint_stays_is_followed_by_a_full_image() {
        let host = FakeHost::new().await;
        host.define("web01", "running", "web01.qcow2", 8).await;
        host.stager(host.config()).stage_all().await.unwrap();

        let failing = host.stager_with_env(
            host.config(),
            vec![
                ("MOCK_VIRT_JOB_FAILED".to_owned(), "1".to_owned()),
                (
                    "MOCK_VIRT_FAIL_CHECKPOINT_DELETE".to_owned(),
                    "all".to_owned(),
                ),
            ],
        );
        assert!(only(&failing.stage_all().await.unwrap()).error.is_some());
        assert_eq!(host.checkpoints("web01").await.len(), 2);

        let next = host.stager(host.config()).stage_all().await.unwrap();
        assert_eq!(only(&next).action, VmRunAction::FullImage);
        assert_eq!(host.chain("web01").await.trim(), "vda vda.full.qcow2");
    }

    /// A full image that fails once the previous chain's checkpoints are
    /// gone leaves that chain on disk, but it can no longer be continued.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_failed_full_image_is_not_continued_by_the_next_run() {
        let host = FakeHost::new().await;
        host.define("web01", "running", "web01.qcow2", 8).await;
        host.stager(host.config()).stage_all().await.unwrap();
        host.stager(host.config()).stage_all().await.unwrap();

        let failing = host.stager_with_env(
            VmSnapshotConfig {
                full_interval: 0,
                ..host.config()
            },
            vec![
                ("MOCK_VIRT_JOB_FAILED".to_owned(), "1".to_owned()),
                (
                    "MOCK_VIRT_FAIL_CHECKPOINT_DELETE".to_owned(),
                    "all".to_owned(),
                ),
            ],
        );
        assert!(only(&failing.stage_all().await.unwrap()).error.is_some());
        assert!(recorded_checkpoint(&host, "web01").await.is_none());

        let next = host.stager(host.config()).stage_all().await.unwrap();
        assert_eq!(only(&next).action, VmRunAction::FullImage);
        assert_eq!(host.chain("web01").await.trim(), "vda vda.full.qcow2");
    }

    /// A cancelled backup drops the run mid-poll, with no error path to
    /// clean up on. The job is still aborted and its checkpoint given back,
    /// so the next run continues the chain from where it really ends.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_cancelled_increment_gives_back_its_checkpoint() {
        cancel_an_increment_once_checkpointed(("MOCK_VIRT_JOB_RUNNING", "1")).await;
    }

    /// libvirt creates the checkpoint as `backup-begin` starts the job, so a
    /// backup cancelled before `backup-begin` has returned must give it back
    /// just the same.
    #[cfg(unix)]
    #[tokio::test]
    async fn an_increment_cancelled_during_backup_begin_gives_back_its_checkpoint() {
        cancel_an_increment_once_checkpointed(("MOCK_VIRT_HANG_BEGIN", "30")).await;
    }

    /// Drops an increment run, with `env` set for libvirt, as soon as its
    /// checkpoint exists, and checks the job is undone and the chain can be
    /// continued from where it really ends.
    #[cfg(unix)]
    async fn cancel_an_increment_once_checkpointed(env: (&str, &str)) {
        let host = FakeHost::new().await;
        host.define("web01", "running", "web01.qcow2", 8).await;
        host.stager(host.config()).stage_all().await.unwrap();
        let checkpoints = host.checkpoints("web01").await;
        let before = staged_names(&host, "web01").await;

        let stager = host.stager_with_env(
            VmSnapshotConfig {
                timeout_seconds: 60,
                ..host.config()
            },
            vec![(env.0.to_owned(), env.1.to_owned())],
        );
        let running = tokio::spawn(async move { stager.stage_all().await });
        let calls = host.state().join("calls.log");
        let started = tokio::time::timeout(Duration::from_secs(20), async {
            while host.checkpoints("web01").await.len() < 2 {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        assert!(started.is_ok(), "the job never started");

        running.abort();
        let _ = running.await;

        // The undo runs on its own once the run is dropped, and is not joined
        // here: the task registry also holds the reaper of the cancelled
        // `virsh`, which waits out the whole kill escalation window. A run
        // that is not undone within the bound fails the checks below.
        let _ = tokio::time::timeout(Duration::from_secs(20), async {
            while host.checkpoints("web01").await != checkpoints
                || staged_names(&host, "web01").await != before
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        assert_eq!(
            host.checkpoints("web01").await,
            checkpoints,
            "the cancelled job's checkpoint must be deleted"
        );
        let log = tokio::fs::read_to_string(&calls).await.unwrap_or_default();
        assert!(log.contains("virsh domjobabort web01"), "{log}");
        assert_eq!(
            staged_names(&host, "web01").await,
            before,
            "the cancelled job's image must not stay behind"
        );

        // Straight to the domain: the cancelled run keeps the staging
        // directory held for the kill escalation window.
        let next = host.stager(host.config()).stage_domain("web01").await;
        assert_eq!(next.action, VmRunAction::Increment);
        let from = checkpoints.last().cloned().unwrap_or_default();
        assert!(
            host.last_backup_xml("web01")
                .await
                .contains(&format!("<incremental>{from}</incremental>"))
        );
    }

    /// The undo of a cancelled job runs on its own after the run is dropped,
    /// and can still be removing that job's documents once the next job has
    /// written its own. It must only ever remove what its own job wrote, or
    /// the next job's `backup-begin` finds its documents gone.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_late_undo_leaves_the_next_jobs_documents_alone() {
        let host = FakeHost::new().await;
        host.define("web01", "running", "web01.qcow2", 8).await;
        host.stager(host.config()).stage_all().await.unwrap();
        let dest = host.staged("web01");
        let stager = host.stager(host.config());
        let disks = stager.domain_disks("web01").await.unwrap();
        let from = recorded_checkpoint(&host, "web01").await;

        let cancelled = stager
            .begin_backup(
                "web01",
                &disks,
                &dest,
                from.as_deref(),
                "20260914T104620633Z",
                "assimilate-20260914T104620633Z",
            )
            .await
            .unwrap();

        // What `begin_backup` writes for the next job before its own
        // `backup-begin` reads it.
        let documents =
            JobDocument::ALL.map(|document| document.path(&dest, "assimilate-20260914T104620634Z"));
        for document in &documents {
            VmStager::write_document(document, "<next/>").await.unwrap();
        }

        cancelled.discard().await;

        let present = futures_util::future::join_all(documents.iter().map(|d| is_file(d))).await;
        assert_eq!(
            present,
            [true, true],
            "{documents:?} belong to the next job"
        );
    }

    /// A document that cannot be written fails the job before it starts,
    /// naming the file.
    #[tokio::test]
    async fn a_job_document_that_cannot_be_written_fails_with_the_file_named() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path =
            JobDocument::Backup.path(&dir.path().join("gone"), "assimilate-20260914T104620633Z");

        let error = VmStager::write_document(&path, "<domainbackup/>")
            .await
            .expect_err("no directory to write in");

        let text = format!("{error}");
        assert!(text.contains("write"), "{text}");
        assert!(
            text.contains(".assimilate-20260914T104620633Z.backup.xml"),
            "{text}"
        );
    }

    /// A domain directory that cannot be read has no stale documents to
    /// remove, and nothing else is touched.
    #[tokio::test]
    async fn stale_documents_of_a_directory_that_cannot_be_read_are_left_alone() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("not-a-directory");
        tokio::fs::write(&file, b"kept").await.expect("file");

        VmStager::remove_stale_documents(&file).await;

        assert!(is_file(&file).await, "a file passed as the directory stays");
    }

    /// A job's documents are named after it, so nothing replaces those of an
    /// agent killed while `backup-begin` ran. The next job removes them, and
    /// only them.
    #[cfg(unix)]
    #[tokio::test]
    async fn documents_a_killed_agent_left_are_removed_by_the_next_job() {
        let host = FakeHost::new().await;
        host.define("web01", "running", "web01.qcow2", 8).await;
        host.stager(host.config()).stage_all().await.unwrap();
        let dest = host.staged("web01");
        let left =
            JobDocument::ALL.map(|document| document.path(&dest, "assimilate-20200101T000000000Z"));
        for document in &left {
            tokio::fs::write(document, "<left/>").await.unwrap();
        }
        tokio::fs::write(dest.join(".assimilate-notes.xml"), "<kept/>")
            .await
            .unwrap();

        let outcomes = host.stager(host.config()).stage_all().await.unwrap();

        assert_staged(&outcomes, VmRunAction::Increment);
        for document in &left {
            assert!(!is_file(document).await, "{} was left", document.display());
        }
        assert!(
            is_file(&dest.join(".assimilate-notes.xml")).await,
            "only job documents are removed"
        );
    }

    /// Every copy a killed agent leaves has a name of its own, so a run that
    /// only cleared them once it completed would let failing runs pile them up.
    #[cfg(unix)]
    #[tokio::test]
    async fn copies_a_killed_agent_left_are_removed_even_by_a_run_that_fails() {
        let host = FakeHost::new().await;
        host.define("build01", "running", "build01.raw", 16).await;
        host.stager(host.config()).stage_all().await.unwrap();
        let dest = host.staged("build01");
        let left = [
            dest.join("vda.20200101T000000000Z.img.part"),
            dest.join("vda.full.qcow2.part"),
        ];
        for image in &left {
            tokio::fs::write(image, b"half").await.unwrap();
        }

        let outcomes = host.stage_with(&[("MOCK_VIRT_FAIL_SNAPSHOT", "1")]).await;

        assert!(only(&outcomes).error.is_some(), "the run must fail");
        for image in &left {
            assert!(!is_file(image).await, "{} was left", image.display());
        }
        assert!(
            is_file(&dest.join("vda.img")).await,
            "the previous copy stays"
        );
    }

    /// A checkpoint that cannot be recorded fails the run, naming the file,
    /// rather than leaving a chain the next run would not know it can
    /// continue.
    #[tokio::test]
    async fn a_checkpoint_that_cannot_be_recorded_fails_with_the_file_named() {
        let dir = tempfile::tempdir().expect("tempdir");
        let missing = dir.path().join("gone");

        let error = VmStager::record_checkpoint(&missing, "assimilate-20260914T104620633Z")
            .await
            .expect_err("no directory to record in");

        let text = format!("{error}");
        assert!(text.contains("write"), "{text}");
        assert!(text.contains(CHECKPOINT_FILE), "{text}");
    }

    /// A record that cannot be removed fails the run, so a chain it no longer
    /// describes is never continued from it.
    #[tokio::test]
    async fn a_checkpoint_record_that_cannot_be_removed_fails_with_the_file_named() {
        let dir = tempfile::tempdir().expect("tempdir");
        tokio::fs::create_dir(dir.path().join(CHECKPOINT_FILE))
            .await
            .expect("a directory where the record goes");

        let error = VmStager::forget_checkpoint(dir.path())
            .await
            .expect_err("a directory is not removed as a file");

        let text = format!("{error}");
        assert!(text.contains("remove"), "{text}");
        assert!(text.contains(CHECKPOINT_FILE), "{text}");
    }

    /// A shut off domain's copies replace its qcow2 chain, which no increment
    /// may be taken on top of once the domain runs again.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_copy_forgets_the_checkpoint_of_the_chain_it_replaces() {
        let host = FakeHost::new().await;
        host.define("web01", "running", "web01.qcow2", 8).await;
        host.stager(host.config()).stage_all().await.unwrap();
        assert!(recorded_checkpoint(&host, "web01").await.is_some());

        tokio::fs::write(host.state().join("states"), "web01 shut off\n")
            .await
            .unwrap();
        let outcomes = host.stager(host.config()).stage_all().await.unwrap();

        assert_eq!(only(&outcomes).action, VmRunAction::Copy);
        assert!(recorded_checkpoint(&host, "web01").await.is_none());
    }

    #[test]
    fn only_libvirts_checkpoint_refusal_counts_as_an_inconsistent_checkpoint() {
        let refused = VmError::Command {
            command: "virsh backup-begin web01".to_owned(),
            stderr: "error: checkpoint inconsistent: missing or broken bitmap \
                     'assimilate-20260914T104620633Z' for disk 'vda'"
                .to_owned(),
        };
        let unrelated = VmError::Command {
            command: "virsh backup-begin web01".to_owned(),
            stderr: "error: Requested operation is not valid: domain is not running".to_owned(),
        };
        let io = VmError::Io {
            action: "write .assimilate-backup.xml".to_owned(),
            source: std::io::Error::other("No space left on device"),
        };

        assert_eq!(
            IncrementFailure::from(&refused),
            IncrementFailure::InconsistentCheckpoint
        );
        assert_eq!(IncrementFailure::from(&unrelated), IncrementFailure::Other);
        assert_eq!(IncrementFailure::from(&io), IncrementFailure::Other);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_checkpoint_libvirt_cannot_delete_fully_is_dropped_by_its_metadata() {
        let host = FakeHost::new().await;
        host.define("web01", "running", "web01.qcow2", 8).await;
        host.stager(host.config()).stage_all().await.unwrap();
        let stale = host.checkpoints("web01").await;

        let broken = host.stager_with_env(
            host.config(),
            vec![
                ("MOCK_VIRT_BROKEN_BITMAP".to_owned(), "1".to_owned()),
                (
                    "MOCK_VIRT_FAIL_CHECKPOINT_DELETE".to_owned(),
                    "plain".to_owned(),
                ),
            ],
        );
        let outcomes = broken.stage_all().await.unwrap();

        assert_staged(&outcomes, VmRunAction::FullImage);
        let calls = host.calls().await;
        for checkpoint in &stale {
            assert!(
                calls.contains(&format!(
                    "virsh checkpoint-delete web01 {checkpoint} --metadata\n"
                )),
                "{calls}"
            );
        }
        let fresh = host.checkpoints("web01").await;
        assert_eq!(fresh.len(), 1);
        assert_ne!(fresh, stale);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_checkpoint_that_cannot_be_deleted_does_not_fail_the_new_full_image() {
        let host = FakeHost::new().await;
        host.define("web01", "running", "web01.qcow2", 8).await;
        host.stager(host.config()).stage_all().await.unwrap();

        let broken = host.stager_with_env(
            host.config(),
            vec![
                ("MOCK_VIRT_BROKEN_BITMAP".to_owned(), "1".to_owned()),
                (
                    "MOCK_VIRT_FAIL_CHECKPOINT_DELETE".to_owned(),
                    "all".to_owned(),
                ),
            ],
        );
        let outcomes = broken.stage_all().await.unwrap();

        // The leftover is only logged: the full image is what makes the
        // domain restorable again, so it is still written.
        assert_staged(&outcomes, VmRunAction::FullImage);
        assert_eq!(host.chain("web01").await.trim(), "vda vda.full.qcow2");
        assert_eq!(host.checkpoints("web01").await.len(), 2);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_broken_checkpoint_keeps_the_chain_when_a_full_image_does_not_fit() {
        let host = FakeHost::new().await;
        host.define("web01", "running", "web01.qcow2", 1024).await;
        host.stager(host.config()).stage_all().await.unwrap();
        let chain = host.chain("web01").await;
        let stale = host.checkpoints("web01").await;

        // The chain has room for an increment, but not for the 1 MiB full
        // image the broken checkpoint would fall back to.
        let mut config = host.config();
        config.default_limit_bytes = 512 * 1024;
        let broken = host.stager_with_env(
            config,
            vec![("MOCK_VIRT_BROKEN_BITMAP".to_owned(), "1".to_owned())],
        );
        let outcomes = broken.stage_all().await.unwrap();

        // The increment was attempted - the limit is only what stops the
        // fallback - so this is the broken checkpoint's path, not the
        // up-front check that replaces a chain near its limit.
        assert!(
            host.last_backup_xml("web01")
                .await
                .contains("<incremental>assimilate-")
        );
        let error = only(&outcomes).error.clone().unwrap_or_default();
        assert!(error.contains("exceeds the limit"), "{error}");
        assert_eq!(host.chain("web01").await, chain);
        assert_eq!(host.checkpoints("web01").await, stale);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_full_interval_starts_a_new_chain() {
        let host = FakeHost::new().await;
        host.define("web01", "running", "web01.qcow2", 8).await;
        let mut config = host.config();
        config.full_interval = 2;
        let stager = host.stager(config);

        // Run 1 writes the full image. `full_interval = 2` then buys two
        // increments - runs 2 and 3 - before run 4 starts a new chain. The
        // count of checkpoints includes the one the full image made, so
        // reading it directly used to end the chain a run early.
        stager.stage_all().await.unwrap();
        let second = stager.stage_all().await.unwrap();
        let third = stager.stage_all().await.unwrap();
        assert_eq!(only(&second).action, VmRunAction::Increment);
        assert_eq!(
            only(&third).action,
            VmRunAction::Increment,
            "the second of the two increments the interval allows"
        );

        let fourth = stager.stage_all().await.unwrap();

        assert_eq!(only(&fourth).action, VmRunAction::FullImage);
        assert!(
            !host
                .last_backup_xml("web01")
                .await
                .contains("<incremental>")
        );
        assert_eq!(host.chain("web01").await.trim(), "vda vda.full.qcow2");
        assert_eq!(host.checkpoints("web01").await.len(), 1);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_chain_near_its_limit_is_replaced_by_a_new_full_image() {
        let host = FakeHost::new().await;
        host.define("web01", "running", "web01.qcow2", 8).await;
        let mut config = host.config();
        // Every staged image the double writes is 256 KiB, so the chain
        // outgrows a 700 KiB budget on the third run.
        config.default_limit_bytes = 700 * 1024;
        let stager = host.stager_with_env(
            config,
            vec![("MOCK_VIRT_BACKUP_KIB".to_owned(), "256".to_owned())],
        );

        stager.stage_all().await.unwrap();
        let second = stager.stage_all().await.unwrap();
        assert_eq!(only(&second).action, VmRunAction::Increment);

        let third = stager.stage_all().await.unwrap();
        assert_eq!(only(&third).action, VmRunAction::FullImage);
        assert!(only(&third).error.is_none(), "{:?}", only(&third).error);
        assert!(only(&third).staged_bytes <= 700 * 1024);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_full_image_that_cannot_fit_is_refused_and_the_chain_survives() {
        let host = FakeHost::new().await;
        host.define("web01", "running", "web01.qcow2", 512).await;
        let mut config = host.config();
        config.default_limit_bytes = 100 * 1024 * 1024;
        let stager = host.stager_with_env(
            config.clone(),
            vec![("MOCK_VIRT_BACKUP_KIB".to_owned(), "256".to_owned())],
        );
        stager.stage_all().await.unwrap();
        assert!(is_file(&host.staged("web01").join("vda.full.qcow2")).await);

        // The budget now cannot hold even the domain's own disks.
        config.default_limit_bytes = 64 * 1024;
        let starved = host.stager_with_env(
            config,
            vec![("MOCK_VIRT_BACKUP_KIB".to_owned(), "256".to_owned())],
        );
        let outcome = starved.stage_all().await.unwrap();

        let error = only(&outcome).error.as_deref().expect("refused");
        assert!(error.contains("exceeds the limit"), "{error}");
        assert!(
            is_file(&host.staged("web01").join("vda.full.qcow2")).await,
            "the previous chain must survive a refused run"
        );
        assert_eq!(host.chain("web01").await.trim(), "vda vda.full.qcow2");
    }

    /// `check_full_fits` guards the run that would not fit. It cannot guard
    /// a capture that fails for any other reason, and a `FullCopy` domain
    /// re-copies on every single run - so clearing the old copy first would
    /// mean one refused snapshot leaves the domain with nothing restorable
    /// at all.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_failed_full_copy_leaves_the_previous_copy_in_place() {
        let host = FakeHost::new().await;
        host.define("build01", "running", "build01.raw", 16).await;

        let good = host.stager(host.config());
        assert_eq!(
            only(&good.stage_all().await.unwrap()).action,
            VmRunAction::Copy
        );
        let copy = host.staged("build01").join("vda.img");
        assert!(is_file(&copy).await, "the first run must leave a copy");
        let before = tokio::fs::read(&copy).await.unwrap();

        let outcomes = host.stage_with(&[("MOCK_VIRT_FAIL_SNAPSHOT", "1")]).await;
        assert!(
            only(&outcomes).error.is_some(),
            "a snapshot libvirt refuses must fail the domain"
        );

        assert!(
            is_file(&copy).await,
            "the previous copy must survive a failed run"
        );
        assert_eq!(
            tokio::fs::read(&copy).await.unwrap(),
            before,
            "the previous copy must be untouched, not truncated"
        );
        assert!(
            !is_file(&host.staged("build01").join("vda.img.part")).await,
            "the debris of the failed copy must not be left behind"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_excluded_domain_is_left_alone() {
        let host = FakeHost::new().await;
        host.define("win-ci", "running", "win-ci.qcow2", 8).await;
        let config = excluding(&host, "win-ci");

        let outcomes = host.stager(config).stage_all().await.unwrap();

        assert_eq!(only(&outcomes).action, VmRunAction::Skipped);
        assert_eq!(only(&outcomes).mode, VmSnapshotMode::Excluded);
        assert!(!is_file(&host.staged("win-ci")).await);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn selected_mode_stages_only_the_domains_the_operator_picked() {
        let host = FakeHost::new().await;
        host.define("web01", "running", "web01.qcow2", 8).await;
        host.define("win-ci", "running", "win-ci.qcow2", 8).await;
        let mut config = host.config();
        config.selection = shared::vm::VmSelectionMode::Selected;
        config.domains = vec![shared::vm::VmDomainConfig {
            name: "web01".to_owned(),
            included: Some(true),
            limit_bytes: None,
        }];

        let outcomes = host.stager(config).stage_all().await.unwrap();

        let web = outcomes
            .iter()
            .find(|outcome| outcome.name == "web01")
            .expect("web01");
        assert_ne!(web.action, VmRunAction::Skipped);
        assert!(is_file(&host.staged("web01").join("vda.full.qcow2")).await);

        let win = outcomes
            .iter()
            .find(|outcome| outcome.name == "win-ci")
            .expect("win-ci");
        assert_eq!(win.action, VmRunAction::Skipped);
        assert_eq!(
            win.mode,
            VmSnapshotMode::Excluded,
            "a domain nobody selected is left alone rather than staged"
        );
        assert!(!is_file(&host.staged("win-ci").join("vda.full.qcow2")).await);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn selected_mode_leaves_a_newly_created_domain_alone() {
        let host = FakeHost::new().await;
        host.define("fresh", "running", "fresh.qcow2", 8).await;
        let mut config = host.config();
        config.selection = shared::vm::VmSelectionMode::Selected;

        let found = host.stager(config.clone()).scan().await.expect("scan");
        assert_eq!(
            found.first().expect("one domain").mode,
            VmSnapshotMode::Excluded,
            "a machine created after the last scan waits to be selected"
        );

        let outcomes = host.stager(config).stage_all().await.unwrap();
        assert_eq!(only(&outcomes).action, VmRunAction::Skipped);
        assert!(!is_file(&host.staged("fresh").join("vda.full.qcow2")).await);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_shut_off_domain_is_copied_once_and_skipped_while_unchanged() {
        let host = FakeHost::new().await;
        let source = host.define("mail01", "shut off", "mail01.raw", 16).await;
        let stager = host.stager(host.config());

        let first = stager.stage_all().await.unwrap();
        assert_eq!(only(&first).action, VmRunAction::Copy);
        assert_eq!(only(&first).mode, VmSnapshotMode::OfflineCopy);
        assert!(is_file(&host.staged("mail01").join("vda.img")).await);
        assert_eq!(host.chain("mail01").await.trim(), "vda vda.img");

        let second = stager.stage_all().await.unwrap();
        assert_eq!(only(&second).action, VmRunAction::Unchanged);

        tokio::fs::write(&source, vec![1u8; 16usize.saturating_mul(1024)])
            .await
            .expect("touch image");
        let third = stager.stage_all().await.unwrap();
        assert_eq!(only(&third).action, VmRunAction::Copy);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_running_domain_without_incremental_support_is_copied_from_a_snapshot() {
        let host = FakeHost::new().await;
        host.define("build01", "running", "build01.raw", 16).await;

        let outcomes = host.stager(host.config()).stage_all().await.unwrap();

        assert_eq!(only(&outcomes).action, VmRunAction::Copy);
        assert_eq!(only(&outcomes).mode, VmSnapshotMode::FullCopy);
        assert!(is_file(&host.staged("build01").join("vda.img")).await);

        let calls = tokio::fs::read_to_string(host.state().join("calls.log"))
            .await
            .expect("calls");
        assert!(calls.contains("snapshot-create-as --domain build01"));
        assert!(calls.contains("blockcommit build01 vda --active --pivot"));
        let mut images = tokio::fs::read_dir(host.root.path().join("images"))
            .await
            .expect("images");
        let mut overlays = 0;
        while let Ok(Some(entry)) = images.next_entry().await {
            let name = entry.file_name();
            overlays += usize::from(name.to_string_lossy().contains(".assimilate-tmp-"));
        }
        assert_eq!(overlays, 0, "the snapshot overlay must be committed away");
    }

    /// An LVM volume handed straight to the guest is written
    /// `<source dev='...'/>`, and `dev` then appears on both `<source>` and
    /// `<target>` within the same `<disk>`. Reading the block as a whole
    /// returns the host path where the target name belongs, so the disk is
    /// never matched and a restore leaves it pointing at the original host's
    /// volume - which may not exist there, or may still be in use.
    #[test]
    fn a_block_device_disk_is_matched_by_its_target_and_repathed() {
        let mut xml = DomainXml::new(DOMAIN_XML.to_owned());

        assert_eq!(
            xml.disk_source("vdc").as_deref(),
            Some("/dev/mapper/vg-lv01"),
            "a type='block' disk resolves through its source dev"
        );
        assert_eq!(
            xml.disk_source("vda").as_deref(),
            Some("/var/lib/libvirt/images/web01.qcow2"),
            "a type='file' disk still resolves through its source file"
        );

        xml.repath("/dev/mapper/vg-lv01", "/srv/restore/vdc.img");
        assert!(
            xml.text.contains("<source dev='/srv/restore/vdc.img'/>"),
            "the restored definition must point at the restored image"
        );
        assert!(
            !xml.text.contains("vg-lv01"),
            "the original host's volume must not survive the repath"
        );
    }

    /// A domain the operator included, which then failed to stage, is not an
    /// excluded domain. The placeholder the outcome starts with says
    /// `Excluded`, and the failure branch used to leave it there - so the UI
    /// showed a neutral "Excluded" badge beside a real failure, and anything
    /// keying off the mode read a deliberate opt-out.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_failed_domain_is_not_reported_as_excluded() {
        let host = FakeHost::new().await;
        host.define("web01", "running", "web01.qcow2", 16).await;

        let stager = VmStager::with_binaries(
            host.config(),
            host.state().join("no-such-virsh"),
            host.state().join("no-such-qemu-img"),
            vec![(
                "MOCK_VIRT_STATE".to_owned(),
                host.state().to_string_lossy().into_owned(),
            )],
        );
        // Listing works through the real double; staging is what fails.
        let outcome = host.stager(host.config()).stage_domain("web01").await;
        assert!(outcome.error.is_none(), "control: this one stages");

        let outcome = stager.stage_domain("web01").await;
        assert!(outcome.error.is_some(), "the domain must fail");
        assert_ne!(
            outcome.mode,
            VmSnapshotMode::Excluded,
            "a failure on an included domain must not read as an opt-out"
        );
        assert_eq!(outcome.mode, VmSnapshotMode::Unknown);
    }

    /// A domain that captured successfully and then went over its budget did
    /// real work: its chain grew. Reporting that as Skipped/Unknown, because
    /// the over-limit path returned an error and discarded what had already
    /// been decided, understates what happened to the domain's stored data.
    #[cfg(unix)]
    #[tokio::test]
    async fn an_over_limit_domain_reports_what_it_actually_did() {
        let host = FakeHost::new().await;
        host.define("web01", "running", "web01.qcow2", 8).await;
        let mut config = host.config();
        // Large enough to let the capture run, small enough that the staged
        // result overshoots it.
        config.default_limit_bytes = 200 * 1024;
        let stager = host.stager_with_env(
            config,
            vec![("MOCK_VIRT_BACKUP_KIB".to_owned(), "512".to_owned())],
        );

        let outcomes = stager.stage_all().await.unwrap();
        let outcome = only(&outcomes);
        let error = outcome
            .error
            .as_deref()
            .expect("the overshoot must fail it");
        assert!(error.contains("exceeds the limit"), "{error}");
        assert_ne!(
            outcome.action,
            VmRunAction::Skipped,
            "the domain was captured, not skipped"
        );
        assert_ne!(
            outcome.mode,
            VmSnapshotMode::Unknown,
            "the capture mode was known by the time the limit was measured"
        );
    }

    /// A disk whose image path holds a space is still a disk. Splitting the
    /// `domblklist` line on every space and requiring exactly four fields
    /// dropped it from the list, and a disk missing from the list is a disk
    /// missing from the archive - with nothing said about it.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_disk_source_with_spaces_is_still_staged() {
        let host = FakeHost::new().await;
        host.define("web01", "running", "web01.qcow2", 8).await;
        // libvirt reports the source verbatim, spaces and all.
        let spaced = host.root.path().join("images").join("data disk one.qcow2");
        tokio::fs::write(&spaced, vec![0u8; 4096]).await.unwrap();
        append(
            &host.state().join("disks-web01"),
            &format!("file disk vdb {}\n", spaced.display()),
        )
        .await;

        let outcomes = host.stager(host.config()).stage_all().await.unwrap();
        assert!(
            only(&outcomes).error.is_none(),
            "{:?}",
            only(&outcomes).error
        );
        assert!(
            host.chain("web01").await.contains("vdb"),
            "the spaced disk must reach the chain, got:\n{}",
            host.chain("web01").await
        );
    }

    /// Two schedules on the same host may both stage it, and they arrive as
    /// separate backups that the repository-keyed operation queue is designed
    /// to run concurrently. Both would write the same `chain.txt` and the same
    /// images, so one run's swap would silently undo the other's - the same
    /// read-then-write race the settings column fixed with COALESCE, one layer
    /// down at the filesystem.
    #[cfg(unix)]
    #[tokio::test]
    async fn staging_the_same_directory_twice_at_once_is_serialised() {
        let host = FakeHost::new().await;
        host.define("web01", "running", "web01.qcow2", 8).await;
        let config = host.config();
        let dir = PathBuf::from(&config.staging_dir);

        // Stand in for a run already staging this directory.
        let held = staging_lock(&dir).await;
        let guard = held.lock().await;

        let stager = host.stager(config);
        let second = tokio::spawn(async move { stager.stage_all().await });

        // Long enough for an unserialised run to have finished staging this
        // one small domain outright.
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert!(
            !second.is_finished(),
            "a second run must wait while the directory is held, not stage over it"
        );

        drop(guard);
        let outcomes = tokio::time::timeout(Duration::from_secs(30), second)
            .await
            .expect("the second run must proceed once the directory is free")
            .expect("join")
            .expect("stage");
        assert!(
            only(&outcomes).error.is_none(),
            "and then stage normally: {:?}",
            only(&outcomes).error
        );
    }

    /// A manual snapshot stages only the one domain it names, leaving the
    /// rest of the host untouched.
    #[cfg(unix)]
    #[tokio::test]
    async fn stage_one_stages_only_the_named_domain() {
        let host = FakeHost::new().await;
        host.define("web01", "running", "web01.qcow2", 8).await;
        host.define("db01", "running", "db01.qcow2", 8).await;

        let outcome = host.stager(host.config()).stage_one("web01").await;

        assert!(outcome.error.is_none(), "{:?}", outcome.error);
        assert_eq!(outcome.name, "web01");
        assert!(
            host.chain("web01").await.contains("full"),
            "the named domain must be staged, got:\n{}",
            host.chain("web01").await
        );
        assert!(
            !tokio::fs::try_exists(host.staged("db01"))
                .await
                .unwrap_or(false),
            "a domain the request did not name must not be touched"
        );
    }

    /// A domain the operator excluded is reported as skipped rather than
    /// staged, the same as it would be from `stage_all`.
    #[tokio::test]
    async fn stage_one_skips_an_excluded_domain() {
        let host = FakeHost::new().await;
        host.define("web01", "running", "web01.qcow2", 8).await;
        let config = VmSnapshotConfig {
            domains: vec![shared::vm::VmDomainConfig {
                name: "web01".to_owned(),
                included: Some(false),
                limit_bytes: None,
            }],
            ..host.config()
        };

        let outcome = host.stager(config).stage_one("web01").await;

        assert_eq!(outcome.action, VmRunAction::Skipped);
        assert_eq!(outcome.mode, VmSnapshotMode::Excluded);
        assert!(outcome.error.is_none());
    }

    /// A manual snapshot takes the same staging-directory lock a scheduled
    /// `stage_all` does, so the two cannot write `chain.txt` and the images it
    /// names over one another.
    #[cfg(unix)]
    #[tokio::test]
    async fn stage_one_is_serialised_with_a_concurrent_run() {
        let host = FakeHost::new().await;
        host.define("web01", "running", "web01.qcow2", 8).await;
        let config = host.config();
        let dir = PathBuf::from(&config.staging_dir);

        let held = staging_lock(&dir).await;
        let guard = held.lock().await;

        let stager = host.stager(config);
        let manual = tokio::spawn(async move { stager.stage_one("web01").await });

        tokio::time::sleep(Duration::from_millis(400)).await;
        assert!(
            !manual.is_finished(),
            "a manual snapshot must wait while the directory is held"
        );

        drop(guard);
        let outcome = tokio::time::timeout(Duration::from_secs(30), manual)
            .await
            .expect("the manual snapshot must proceed once the directory is free")
            .expect("join");
        assert!(outcome.error.is_none(), "{:?}", outcome.error);
    }

    /// Cancelling a run does not free the directory straight away.
    ///
    /// A cancelled run drops its futures innermost first, so the child guard
    /// goes before this frame's lock: SIGTERM is sent, the escalation to
    /// SIGKILL is spawned, and nothing waits for either. Releasing the lock
    /// there would let an operator who cancels a stuck backup and retries -
    /// the obvious next move - start writing the same directory the old
    /// `qemu-img` is still writing to.
    #[cfg(unix)]
    #[tokio::test]
    async fn cancelling_a_run_keeps_the_directory_until_its_processes_are_gone() {
        let host = FakeHost::new().await;
        // A raw disk takes the fallback-copy path, which is the one that runs
        // `snapshot-create-as` and so the one the hang knob reaches.
        host.define("build01", "running", "build01.raw", 8).await;
        let config = host.config();
        let dir = PathBuf::from(&config.staging_dir);

        let stager = host.stager_with_env(
            VmSnapshotConfig {
                timeout_seconds: 60,
                ..config
            },
            // Keeps the run inside a child process, where a cancellation
            // lands mid-write rather than between commands.
            vec![("MOCK_VIRT_HANG_SNAPSHOT".to_owned(), "30".to_owned())],
        );
        let running = tokio::spawn(async move { stager.stage_all().await });
        // Let it take the directory and get into the hanging child.
        tokio::time::sleep(Duration::from_millis(300)).await;

        running.abort();
        let _ = running.await;

        // The directory must still be held: the escalation window has not
        // passed, so the cancelled run's process may still be writing.
        let lock = staging_lock(&dir).await;
        assert!(
            lock.try_lock().is_err(),
            "a cancelled run must keep the directory until its processes are certainly gone"
        );
    }

    /// The ordering guarantee itself, tested where it can actually be broken.
    ///
    /// A failure partway through placing a multi-disk domain's images is not
    /// reachable by failing a `virsh` call - the copies all succeed or the run
    /// returns before the swap. What breaks it is a part that is not there
    /// when its turn comes. Deleting every old image first and then renaming
    /// one disk at a time left the remaining disks with neither image; the
    /// check now happens before anything on disk is touched.
    #[tokio::test]
    async fn placing_images_touches_nothing_until_every_part_is_present() {
        let host = FakeHost::new().await;
        let dest = host.root.path().join("staged").join("web01");
        tokio::fs::create_dir_all(&dest).await.unwrap();

        // The previous run's backup: two disks and the chain naming them.
        for target in ["vda", "vdb"] {
            tokio::fs::write(dest.join(format!("{target}.img")), b"previous")
                .await
                .unwrap();
        }
        tokio::fs::write(dest.join(CHAIN_FILE), "vda vda.img\nvdb vdb.img\n")
            .await
            .unwrap();

        // This run wrote only the first disk's replacement.
        tokio::fs::write(dest.join("vda.img.part"), b"fresh")
            .await
            .unwrap();

        let disks = ["vda", "vdb"].map(|target| Disk {
            target: target.to_owned(),
            source: PathBuf::from(format!("/var/lib/libvirt/images/{target}.raw")),
        });
        let error = host
            .stager(host.config())
            .place_images(&dest, &disks, "img.part", "img")
            .await
            .expect_err("an incomplete set of parts must not be placed");
        assert!(
            format!("{error}").contains("vdb.img.part"),
            "the failure must name the part that is missing, got {error}"
        );

        for target in ["vda", "vdb"] {
            assert_eq!(
                tokio::fs::read(dest.join(format!("{target}.img")))
                    .await
                    .unwrap(),
                b"previous",
                "{target} must still hold the previous run's image"
            );
        }
        assert_eq!(
            tokio::fs::read_to_string(dest.join(CHAIN_FILE))
                .await
                .unwrap()
                .trim(),
            "vda vda.img\nvdb vdb.img",
            "the chain must still describe the backup that is actually there"
        );
    }

    /// The guarantee this feature exists for is that a run which fails never
    /// leaves a domain with nothing restorable. Deleting every disk's old
    /// image up front and then renaming the new ones in one at a time only
    /// held that for a single-disk domain: a failure partway through left the
    /// disks whose turn had not come with neither image. Multi-disk domains
    /// are ordinary, and `FullCopy` runs this on every backup.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_multi_disk_copy_never_leaves_a_disk_without_an_image() {
        let host = FakeHost::new().await;
        host.define("build01", "running", "build01.raw", 16).await;
        host.add_disk("build01", "vdb", "build01-data.raw", 16)
            .await;

        let good = host.stager(host.config());
        assert_eq!(
            only(&good.stage_all().await.unwrap()).action,
            VmRunAction::Copy
        );
        let staged = host.staged("build01");
        assert!(is_file(&staged.join("vda.img")).await);
        assert!(is_file(&staged.join("vdb.img")).await, "both disks staged");
        let before = tokio::fs::read(staged.join("vdb.img")).await.unwrap();

        // A run that cannot take its snapshot at all, after the previous one
        // left two images that must survive it.
        let failing = host.stager_with_env(
            host.config(),
            vec![("MOCK_VIRT_FAIL_SNAPSHOT".to_owned(), "1".to_owned())],
        );
        assert!(
            only(&failing.stage_all().await.unwrap()).error.is_some(),
            "the run must fail"
        );

        for target in ["vda", "vdb"] {
            assert!(
                is_file(&staged.join(format!("{target}.img"))).await,
                "{target} must still have its previous image"
            );
        }
        assert_eq!(
            tokio::fs::read(staged.join("vdb.img")).await.unwrap(),
            before,
            "the second disk's image must be untouched, not truncated"
        );
        assert_eq!(
            host.chain("build01").await.trim(),
            "vda vda.img\nvdb vdb.img",
            "the chain must still name both disks"
        );
    }

    /// `backup-begin` writes the increment before the job is polled, and an
    /// incremental filename carries a fresh millisecond stamp, so nothing
    /// later reuses that name. A run that fails after the job starts would
    /// otherwise leave a partial image behind for good - and the post-run
    /// usage check counts it against the domain's limit every run after.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_failed_incremental_leaves_no_partial_image_behind() {
        let host = FakeHost::new().await;
        host.define("web01", "running", "web01.qcow2", 16).await;

        let stager = host.stager(host.config());
        stager.stage_all().await.unwrap();
        let before = staged_names(&host, "web01").await;

        // The chain now exists, so this run takes the incremental path - and
        // its job never finishes.
        let failing = host.stager_with_env(
            VmSnapshotConfig {
                timeout_seconds: 1,
                ..host.config()
            },
            vec![("MOCK_VIRT_JOB_RUNNING".to_owned(), "1".to_owned())],
        );
        let outcomes = tokio::time::timeout(Duration::from_secs(30), failing.stage_all())
            .await
            .expect("the job deadline must end the run")
            .unwrap();
        assert!(
            only(&outcomes).error.is_some(),
            "a job that never finishes must fail the domain"
        );

        assert_eq!(
            staged_names(&host, "web01").await,
            before,
            "a failed incremental must leave the directory exactly as it found it"
        );
    }

    #[cfg(unix)]
    /// The file names below a domain's staging directory, sorted, so a run's
    /// leftovers show up as a difference rather than having to be guessed at.
    async fn staged_names(host: &FakeHost, domain: &str) -> Vec<String> {
        let mut names = Vec::new();
        let mut entries = tokio::fs::read_dir(host.staged(domain))
            .await
            .expect("the domain's staging directory");
        while let Ok(Some(entry)) = entries.next_entry().await {
            names.push(entry.file_name().to_string_lossy().into_owned());
        }
        names.sort();
        names
    }

    /// A host whose domains cannot be listed at all is not a host with
    /// nothing to stage. Reporting an empty run would let the backup succeed
    /// carrying none of the machines it exists to carry - the executor
    /// derives its failures from the outcome list, so zero outcomes reads as
    /// zero failures.
    #[tokio::test]
    async fn a_host_whose_domains_cannot_be_listed_fails_rather_than_staging_nothing() {
        let host = FakeHost::new().await;
        host.define("web01", "running", "web01.qcow2", 16).await;

        // A virsh that is not there at all, which is what a broken PATH or a
        // missing libvirt client looks like to the agent.
        let stager = VmStager::with_binaries(
            host.config(),
            host.state().join("no-such-virsh"),
            host.state().join("no-such-qemu-img"),
            vec![(
                "MOCK_VIRT_STATE".to_owned(),
                host.state().to_string_lossy().into_owned(),
            )],
        );

        let error = stager
            .stage_all()
            .await
            .expect_err("a total listing failure must not read as an empty run");
        assert!(
            matches!(error, VmError::Spawn { .. } | VmError::Command { .. }),
            "the failure must name the command that could not run, got {error:?}"
        );
    }

    /// The timeout is documented as the seconds one domain's snapshot may
    /// take, with no mention of a capture mode, and the manual-recovery note
    /// in docs/vm-snapshots.md is written for a fallback copy killed by it.
    /// The fallback path has no libvirt job to poll, so only the staging
    /// deadline can end it: without one, an unresponsive guest agent during
    /// `--quiesce` hangs the whole backup with no operator-visible signal.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_hung_fallback_copy_is_ended_by_the_snapshot_timeout() {
        let host = FakeHost::new().await;
        host.define("build01", "running", "build01.raw", 16).await;
        let stager = host.stager_with_env(
            VmSnapshotConfig {
                timeout_seconds: 1,
                ..host.config()
            },
            vec![("MOCK_VIRT_HANG_SNAPSHOT".to_owned(), "30".to_owned())],
        );

        let outcomes = tokio::time::timeout(Duration::from_secs(20), stager.stage_all())
            .await
            .expect("the staging deadline must end the run well before the double does")
            .unwrap();

        let error = only(&outcomes)
            .error
            .as_ref()
            .expect("a hung fallback copy must fail the domain, not stage it silently");
        assert!(
            error.contains("timed out"),
            "the failure must name the timeout, got {error}"
        );
    }

    /// The incremental path polls a real libvirt job, and `domjobabort` is
    /// the only thing that ever stops one. It sits behind a deadline that used
    /// to be derived independently from the same `timeout_seconds` as the
    /// outer capture deadline - but the outer one starts earlier, before the
    /// checkpoint listing and `backup-begin`, so it always won and dropped the
    /// poll loop mid-sleep. The job and its fresh checkpoint were left running
    /// on the host with nothing to clean them up.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_hung_incremental_job_is_aborted_rather_than_abandoned() {
        let host = FakeHost::new().await;
        host.define("web01", "running", "web01.qcow2", 16).await;
        let stager = host.stager_with_env(
            VmSnapshotConfig {
                timeout_seconds: 1,
                ..host.config()
            },
            vec![("MOCK_VIRT_JOB_RUNNING".to_owned(), "1".to_owned())],
        );

        let outcomes = tokio::time::timeout(Duration::from_secs(30), stager.stage_all())
            .await
            .expect("the job deadline must end the run well before the double does")
            .unwrap();

        let error = only(&outcomes)
            .error
            .as_ref()
            .expect("a job that never finishes must fail the domain");
        assert!(
            error.contains("timed out"),
            "the failure must name the timeout, got {error}"
        );
        // The mock logs every call it receives, so this is the real proof the
        // abort was reached rather than the poll loop being dropped mid-sleep.
        let calls = host.calls().await;
        assert!(
            calls.contains("virsh domjobabort web01"),
            "the timed-out job must actually be aborted, not left running on the host; calls \
             were:\n{calls}"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_domain_without_a_guest_agent_is_snapshotted_without_quiesce() {
        let host = FakeHost::new().await;
        host.define("build01", "running", "build01.raw", 16).await;
        let outcomes = host.stage_with(&[("MOCK_VIRT_NO_QUIESCE", "1")]).await;

        assert_eq!(only(&outcomes).action, VmRunAction::Copy);
        assert!(
            only(&outcomes).error.is_none(),
            "{:?}",
            only(&outcomes).error
        );
        let calls = tokio::fs::read_to_string(host.state().join("calls.log"))
            .await
            .expect("calls");
        assert!(
            calls
                .lines()
                .any(|line| line.contains("snapshot-create-as") && !line.contains("--quiesce"))
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_failing_backup_job_is_reported_against_the_domain() {
        let host = FakeHost::new().await;
        host.define("web01", "running", "web01.qcow2", 8).await;
        let outcomes = host.stage_with(&[("MOCK_VIRT_FAIL_BACKUP", "1")]).await;

        assert!(only(&outcomes).error.is_some());
        assert!(!is_file(&host.staged("web01").join("vda.full.qcow2")).await);
    }

    /// A definition in the shape libvirt writes, with the two attribute quote
    /// styles it uses in practice.
    const DOMAIN_XML: &str = r#"<domain type='kvm'>
  <name>web01</name>
  <uuid>4dea22b3-1d52-d8f3-2516-782e98ab3fa0</uuid>
  <memory unit='KiB'>4194304</memory>
  <os>
    <type arch='x86_64' machine='q35'>hvm</type>
    <loader readonly='yes' type='pflash'>/usr/share/OVMF/OVMF_CODE.fd</loader>
    <nvram>/var/lib/libvirt/qemu/nvram/web01_VARS.fd</nvram>
  </os>
  <devices>
    <disk type='file' device='disk'>
      <driver name='qemu' type='qcow2'/>
      <source file='/var/lib/libvirt/images/web01.qcow2'/>
      <target dev='vda' bus='virtio'/>
    </disk>
    <disk type="file" device="disk">
      <driver name="qemu" type="qcow2"/>
      <source file="/var/lib/libvirt/images/web01-data.qcow2"/>
      <target dev="vdb" bus="virtio"/>
    </disk>
    <disk type='file' device='cdrom'>
      <target dev='sda' bus='sata'/>
    </disk>
    <disk type='block' device='disk'>
      <driver name='qemu' type='raw'/>
      <source dev='/dev/mapper/vg-lv01'/>
      <target dev='vdc' bus='virtio'/>
    </disk>
    <interface type='bridge'>
      <mac address='52:54:00:6b:3c:58'/>
    </interface>
  </devices>
</domain>
"#;

    #[test]
    fn a_chain_file_becomes_one_entry_per_disk_in_merge_order() {
        let chain = parse_chain(
            "vda vda.full.qcow2\nvdb vdb.full.qcow2\nvda vda.20260903T020000000Z.qcow2\nvdb \
             vdb.20260903T020000000Z.qcow2\n",
        );

        assert_eq!(chain.len(), 2);
        let vda = chain.first().expect("vda entry");
        assert_eq!(vda.target, "vda");
        assert_eq!(
            vda.files,
            vec!["vda.full.qcow2", "vda.20260903T020000000Z.qcow2"]
        );
        assert_eq!(chain.get(1).expect("vdb entry").target, "vdb");
    }

    #[test]
    fn a_blank_or_malformed_chain_line_is_ignored() {
        let chain = parse_chain("\nvda vda.full.qcow2\nnonsense\n\n");
        assert_eq!(chain.len(), 1);
        assert_eq!(
            chain.first().expect("one entry").files,
            vec!["vda.full.qcow2"]
        );
    }

    #[test]
    fn the_definition_yields_the_source_of_each_disk_whichever_quotes_it_uses() {
        let xml = DomainXml::new(DOMAIN_XML.to_owned());
        assert_eq!(
            xml.disk_source("vda").as_deref(),
            Some("/var/lib/libvirt/images/web01.qcow2")
        );
        assert_eq!(
            xml.disk_source("vdb").as_deref(),
            Some("/var/lib/libvirt/images/web01-data.qcow2")
        );
        // A cdrom carries no source, and an unknown target is not there.
        assert_eq!(xml.disk_source("sda"), None);
        assert_eq!(xml.disk_source("vdz"), None);
    }

    #[test]
    fn a_restored_definition_is_renamed_repathed_and_stripped_of_its_uuid() {
        let mut xml = DomainXml::new(DOMAIN_XML.to_owned());
        xml.repath(
            "/var/lib/libvirt/images/web01.qcow2",
            "/var/lib/libvirt/images/web01-restored-vda.qcow2",
        );
        xml.repath(
            "/var/lib/libvirt/images/web01-data.qcow2",
            "/var/lib/libvirt/images/web01-restored-vdb.qcow2",
        );
        xml.replace_element("name", "web01-restored");
        xml.remove_element("uuid");
        let text = xml.into_text();

        assert!(text.contains("<name>web01-restored</name>"));
        assert!(!text.contains("4dea22b3"));
        assert!(text.contains("'/var/lib/libvirt/images/web01-restored-vda.qcow2'"));
        assert!(text.contains("\"/var/lib/libvirt/images/web01-restored-vdb.qcow2\""));
        // The machine itself is untouched: same MAC, same firmware, same disks.
        assert!(text.contains("52:54:00:6b:3c:58"));
        assert!(text.contains("<type arch='x86_64' machine='q35'>hvm</type>"));
    }

    #[test]
    fn the_nvram_path_is_read_from_the_definition() {
        assert_eq!(
            VmStager::nvram_path(DOMAIN_XML).as_deref(),
            Some("/var/lib/libvirt/qemu/nvram/web01_VARS.fd")
        );
        assert_eq!(
            VmStager::nvram_path("<domain><name>x</name></domain>"),
            None
        );
    }

    /// The header of a qcow2 image that refers to no other file, which a
    /// restored image has to have. A raw disk may start with anything.
    fn empty_qcow2() -> Vec<u8> {
        let mut image = b"QFI\xfb\0\0\0\x03".to_vec();
        image.resize(4096, 0);
        image
    }

    /// A chain is checked before anything is merged, but the images could
    /// still go away before that.
    #[tokio::test]
    async fn a_merge_without_all_images_of_the_chain_fails() {
        let host = FakeHost::new().await;
        let source = restored_domain(&host, "vda vda.full.qcow2\n").await;
        let stager = host.stager(host.config());
        let merge = async |files: &[&str]| {
            let entry = ChainEntry {
                target: "vda".to_owned(),
                files: files.iter().map(|&file| file.to_owned()).collect(),
            };
            let merged = stager.merge_disk(&source, &entry).await;
            merged.expect_err("nothing to merge").to_string()
        };

        assert!(merge(&[]).await.contains("no files in chain.txt"));
        assert!(merge(&["gone"]).await.contains("cannot be merged"));
        let incomplete = merge(&["vda.full.qcow2", "gone"]).await;
        assert!(incomplete.contains("is incomplete"), "{incomplete}");
    }

    /// Lays out a restored domain directory the way stage one leaves it.
    async fn restored_domain(host: &FakeHost, chain: &str) -> PathBuf {
        let dir = host.root.path().join("restored").join("web01");
        tokio::fs::create_dir_all(&dir).await.expect("restore dir");
        tokio::fs::write(dir.join("domain.xml"), DOMAIN_XML)
            .await
            .expect("definition");
        tokio::fs::write(dir.join(CHAIN_FILE), chain)
            .await
            .expect("chain");
        for file in chain
            .lines()
            .filter_map(|line| line.split_whitespace().nth(1))
        {
            tokio::fs::write(dir.join(file), empty_qcow2())
                .await
                .expect("image");
        }
        dir
    }

    /// The chain merge is where a restore meets the state of the files borg
    /// put back - a truncated increment, a missing backing file, no room for
    /// the result. A failure there must fail the restore rather than going on
    /// to define a domain pointing at an image that was never assembled.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_failed_chain_merge_does_not_define_a_domain() {
        let host = FakeHost::new().await;
        let source = restored_domain(
            &host,
            "vda vda.full.qcow2\nvda vda.20260902T020000000Z.qcow2\n",
        )
        .await;
        let images = host.root.path().join("images-restored");

        let stager = host.stager_with_env(
            host.config(),
            vec![("MOCK_VIRT_FAIL_MERGE".to_owned(), "commit".to_owned())],
        );
        let error = stager
            .build(&restore_request(
                &source,
                &images,
                shared::vm::VmBuildAction::Define,
            ))
            .await
            .expect_err("a merge that failed must fail the restore");

        assert!(
            format!("{error}").contains("commit"),
            "the failure must name the step that failed, got {error}"
        );
        let calls = host.calls().await;
        assert!(
            !calls.contains("virsh define"),
            "a domain must not be defined over an image that was never assembled"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_definition_that_cannot_be_written_is_not_defined() {
        let dir = tempfile::tempdir().unwrap();
        let stager = MockVmTools {
            state: dir.path().to_owned(),
        }
        .stager(VmSnapshotConfig::default(), TaskRegistry::default());

        let defined = stager
            .define(&dir.path().join("missing"), "web01", "<domain/>".to_owned())
            .await;

        assert!(matches!(defined, Err(VmError::Io { .. })), "{defined:?}");
    }

    /// `virsh define` on an existing name rewrites that domain's persistent
    /// definition rather than failing, so a restore onto a colliding name
    /// would silently repoint a live machine's disks at the restored images.
    /// The operator would find out at its next boot.
    #[cfg(unix)]
    #[tokio::test]
    async fn building_refuses_a_name_an_existing_domain_already_holds() {
        let host = FakeHost::new().await;
        host.define("web01", "running", "web01.qcow2", 8).await;
        let source = restored_domain(&host, "vda vda.full.qcow2\n").await;
        let images = host.root.path().join("images-restored");

        let error = host
            .stager(host.config())
            .build(&VmBuildRequest {
                source_dir: source.to_string_lossy().into_owned(),
                // The name of the domain already defined above.
                name: "web01".to_owned(),
                image_dir: images.to_string_lossy().into_owned(),
                action: shared::vm::VmBuildAction::Define,
            })
            .await
            .expect_err("a colliding name must not silently redefine the domain");

        assert!(
            format!("{error}").contains("already exists"),
            "the failure must name the collision, got {error}"
        );
        let calls = host.calls().await;
        assert!(
            !calls.contains("virsh define"),
            "nothing may be defined once the collision is known; calls were:\n{calls}"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn building_merges_the_chain_places_the_image_and_defines_the_domain() {
        let host = FakeHost::new().await;
        let source = restored_domain(
            &host,
            "vda vda.full.qcow2\nvda vda.20260902T020000000Z.qcow2\nvda \
             vda.20260903T020000000Z.qcow2\n",
        )
        .await;
        let images = host.root.path().join("images-restored");

        let outcome = host
            .stager(host.config())
            .build(&restore_request(
                &source,
                &images,
                shared::vm::VmBuildAction::Define,
            ))
            .await
            .expect("build");

        assert_eq!(outcome.name, "web01-restored");
        assert_eq!(outcome.merged_increments, 2);
        assert!(outcome.defined);
        assert!(!outcome.started);
        assert!(is_file(&images.join("web01-restored-vda.qcow2")).await);

        let calls = tokio::fs::read_to_string(host.state().join("calls.log"))
            .await
            .expect("calls");
        // Each increment is rebased onto the full image and then committed,
        // oldest first, before the domain is defined.
        let rebases = calls.lines().filter(|line| line.contains("rebase")).count();
        let commits = calls.lines().filter(|line| line.contains("commit")).count();
        assert_eq!(rebases, 2);
        assert_eq!(commits, 2);
        assert!(calls.contains("virsh define"));
        assert!(!calls.contains("virsh start"));

        // The definition it defined from is the restored one, renamed, pointed
        // at the placed image and stripped of the UUID it would collide on.
        let defined = tokio::fs::read_to_string(host.state().join("last-defined.xml"))
            .await
            .expect("definition");
        assert!(defined.contains("<name>web01-restored</name>"));
        assert!(!defined.contains("4dea22b3"));
        assert!(defined.contains(&format!(
            "'{}'",
            images.join("web01-restored-vda.qcow2").display()
        )));
        assert!(defined.contains("52:54:00:6b:3c:58"));
    }

    #[tokio::test]
    async fn a_single_file_chain_needs_no_merge() {
        let host = FakeHost::new().await;
        let source = restored_domain(&host, "vda vda.img\n").await;
        let images = host.root.path().join("images-restored");

        let outcome = host
            .stager(host.config())
            .build(&VmBuildRequest {
                source_dir: source.to_string_lossy().into_owned(),
                name: "mail01-restored".to_owned(),
                image_dir: images.to_string_lossy().into_owned(),
                action: shared::vm::VmBuildAction::FilesOnly,
            })
            .await
            .expect("build");

        assert_eq!(outcome.merged_increments, 0);
        assert!(!outcome.defined);
        assert!(is_file(&images.join("mail01-restored-vda.img")).await);

        let calls = host.calls().await;
        assert!(!calls.contains("virsh define"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn building_can_start_the_domain_it_defined() {
        let host = FakeHost::new().await;
        let source = restored_domain(&host, "vda vda.full.qcow2\n").await;
        let images = host.root.path().join("images-restored");

        let outcome = host
            .stager(host.config())
            .build(&restore_request(
                &source,
                &images,
                shared::vm::VmBuildAction::DefineAndStart,
            ))
            .await
            .expect("build");

        assert!(outcome.defined);
        assert!(outcome.started);
        let calls = tokio::fs::read_to_string(host.state().join("calls.log"))
            .await
            .expect("calls");
        assert!(calls.contains("virsh start web01-restored"));
    }

    #[tokio::test]
    async fn an_incomplete_chain_is_refused_before_anything_is_placed() {
        let host = FakeHost::new().await;
        let source = restored_domain(&host, "vda vda.full.qcow2\n").await;
        tokio::fs::write(
            source.join(CHAIN_FILE),
            "vda vda.full.qcow2\nvda vda.20260903T020000000Z.qcow2\n",
        )
        .await
        .expect("chain");
        let images = host.root.path().join("images-restored");

        let error = host
            .stager(host.config())
            .build(&restore_request(
                &source,
                &images,
                shared::vm::VmBuildAction::Define,
            ))
            .await
            .expect_err("incomplete chain");

        assert!(error.to_string().contains("incomplete"), "{error}");
        assert!(!is_file(&images.join("web01-restored-vda.qcow2")).await);
    }

    #[tokio::test]
    async fn a_directory_that_is_not_a_staged_domain_is_refused() {
        let host = FakeHost::new().await;
        let empty = host.root.path().join("empty");
        tokio::fs::create_dir_all(&empty).await.expect("dir");

        let error = host
            .stager(host.config())
            .build(&VmBuildRequest {
                source_dir: empty.to_string_lossy().into_owned(),
                name: "web01-restored".to_owned(),
                image_dir: host
                    .root
                    .path()
                    .join("images-restored")
                    .to_string_lossy()
                    .into_owned(),
                action: shared::vm::VmBuildAction::Define,
            })
            .await
            .expect_err("not a staged domain");

        assert!(error.to_string().contains("chain.txt"), "{error}");
    }

    #[test]
    fn libvirt_block_device_columns_parse_into_enums() {
        assert_eq!(BlockDeviceKind::from_str("disk"), Ok(BlockDeviceKind::Disk));
        assert_eq!(
            BlockDeviceKind::from_str("cdrom"),
            Ok(BlockDeviceKind::Cdrom)
        );
        assert_eq!(
            BlockDeviceKind::from_str("nvme"),
            Ok(BlockDeviceKind::Unknown)
        );
        assert_eq!(BlockSource::from_str("-"), Ok(BlockSource(None)));
        assert_eq!(BlockSource::from_str(""), Ok(BlockSource(None)));
        assert_eq!(
            BlockSource::from_str("/var/lib/libvirt/images/a.qcow2"),
            Ok(BlockSource(Some(PathBuf::from(
                "/var/lib/libvirt/images/a.qcow2"
            ))))
        );
    }

    #[test]
    fn qemu_img_formats_and_libvirt_job_types_parse_into_enums() {
        assert_eq!(DiskFormat::from_str("qcow2"), Ok(DiskFormat::Qcow2));
        assert_eq!(DiskFormat::from_str("raw"), Ok(DiskFormat::Other));
        assert_eq!(DiskFormat::from_str(""), Ok(DiskFormat::Other));

        assert_eq!(JobType::from_str(""), Ok(JobType::Absent));
        assert_eq!(JobType::from_str(" None"), Ok(JobType::None));
        assert_eq!(JobType::from_str("Completed"), Ok(JobType::Completed));
        assert_eq!(JobType::from_str("Bounded"), Ok(JobType::Bounded));
        assert_eq!(JobType::from_str("Sideways"), Ok(JobType::Unknown));

        assert!(JobType::Bounded.is_running());
        assert!(JobType::Unbounded.is_running());
        assert!(!JobType::None.is_running());
        assert!(!JobType::Absent.is_running());
        assert!(!JobType::Completed.is_running());
    }

    #[test]
    fn libvirt_states_map_onto_the_shared_enum() {
        assert_eq!(parse_domain_state("running"), VmState::Running);
        assert_eq!(parse_domain_state("shut off"), VmState::ShutOff);
        assert_eq!(parse_domain_state("paused\n"), VmState::Paused);
        assert_eq!(parse_domain_state("pmsuspended"), VmState::Suspended);
        assert_eq!(parse_domain_state("in shutdown"), VmState::Unknown);
        // `idle` is a running domain that is off CPU, usually waiting on I/O -
        // what a busy machine reports much of the time. Reading it as unknown
        // refused to stage the domain, so a database VM's backup failed or not
        // depending on what `virsh domstate` caught it doing.
        assert_eq!(parse_domain_state("idle"), VmState::Running);
        assert!(parse_domain_state("idle").is_live());
        // A crashed domain is not executing, so its disks are static and it
        // copies like a shut off one rather than failing the backup.
        assert_eq!(parse_domain_state("crashed"), VmState::Crashed);
        assert!(!parse_domain_state("crashed").is_live());
    }

    #[tokio::test]
    async fn a_full_backup_is_refused_only_when_the_disks_do_not_fit() {
        let host = FakeHost::new().await;
        let source = host.root.path().join("images").join("web01.qcow2");
        tokio::fs::create_dir_all(host.root.path().join("images"))
            .await
            .expect("images dir");
        tokio::fs::write(&source, vec![0u8; 64 * 1024])
            .await
            .expect("write image");
        let disks = vec![Disk {
            target: "vda".to_owned(),
            source,
        }];

        assert!(VmStager::check_full_fits("web01", &disks, 0).await.is_ok());
        assert!(
            VmStager::check_full_fits("web01", &disks, 1024 * 1024)
                .await
                .is_ok()
        );
        assert!(
            VmStager::check_full_fits("web01", &disks, 1024)
                .await
                .is_err()
        );
    }

    #[cfg(unix)]
    #[test]
    fn the_backup_document_asks_for_an_increment_only_when_there_is_one() {
        let disks = vec![Disk {
            target: "vda".to_owned(),
            source: PathBuf::from("/var/lib/libvirt/images/web01.qcow2"),
        }];
        let full = VmStager::backup_xml(Path::new("/stage/web01"), &disks, None, "full.qcow2");
        assert!(!full.contains("<incremental>"));
        assert!(full.contains("/stage/web01/vda.full.qcow2"));

        let increment = VmStager::backup_xml(
            Path::new("/stage/web01"),
            &disks,
            Some("assimilate-20260903T020000Z"),
            "20260904T020000Z.qcow2",
        );
        assert!(increment.contains("<incremental>assimilate-20260903T020000Z</incremental>"));
        assert!(increment.contains("/stage/web01/vda.20260904T020000Z.qcow2"));
    }

    #[test]
    fn the_checkpoint_document_names_every_disk() {
        let disks = vec![
            Disk {
                target: "vda".to_owned(),
                source: PathBuf::from("/images/a.qcow2"),
            },
            Disk {
                target: "vdb".to_owned(),
                source: PathBuf::from("/images/b.qcow2"),
            },
        ];
        let xml = VmStager::checkpoint_xml(&disks, "assimilate-20260904T020000Z");
        assert!(xml.contains("<name>assimilate-20260904T020000Z</name>"));
        assert!(xml.contains("<disk name=\"vda\" checkpoint=\"bitmap\"/>"));
        assert!(xml.contains("<disk name=\"vdb\" checkpoint=\"bitmap\"/>"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_domain_with_no_writable_disks_stages_only_its_definition() {
        // A machine whose only device is a CD-ROM still has a definition worth
        // keeping, so it is staged rather than failed or skipped.
        let host = FakeHost::new().await;
        append(&host.state().join("domains"), "iso-only\n").await;
        append(&host.state().join("states"), "iso-only shut off\n").await;
        tokio::fs::write(host.state().join("disks-iso-only"), "file cdrom sda -\n")
            .await
            .expect("disks");

        let outcomes = host.stager(host.config()).stage_all().await.unwrap();
        let outcome = only(&outcomes);

        assert_eq!(outcome.action, VmRunAction::Unchanged);
        assert_eq!(outcome.mode, VmSnapshotMode::OfflineCopy);
        assert_eq!(outcome.chain_length, 0);
        assert!(outcome.error.is_none());
        assert!(is_file(&host.staged("iso-only").join("domain.xml")).await);
        assert_eq!(host.chain("iso-only").await, "");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_uefi_domains_nvram_is_staged_beside_its_definition() {
        // Without the variables file a restored UEFI machine boots to defaults
        // and loses its boot entries, so it is staged with the images.
        let host = FakeHost::new().await;
        host.define("uefi01", "shut off", "uefi01.qcow2", 64).await;
        let vars = host.root.path().join("images").join("uefi01_VARS.fd");
        tokio::fs::write(&vars, vec![7u8; 2048])
            .await
            .expect("nvram");
        tokio::fs::write(
            host.state().join("nvram-uefi01"),
            vars.to_string_lossy().as_bytes(),
        )
        .await
        .expect("nvram pointer");

        let outcomes = host.stager(host.config()).stage_all().await.unwrap();

        assert!(only(&outcomes).error.is_none());
        let staged = host.staged("uefi01").join("nvram.fd");
        assert!(is_file(&staged).await, "nvram staged");
        assert_eq!(
            tokio::fs::read(&staged).await.expect("read nvram"),
            vec![7u8; 2048]
        );
    }

    /// The restored image of an LVM volume is a regular file. Defined as a
    /// block device, it would keep the restored domain from starting.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_restored_block_device_disk_is_defined_as_an_image_file() {
        let host = FakeHost::new().await;
        let source = restored_domain(&host, "vda vda.full.qcow2\nvdc vdc.img\n").await;
        let images = host.root.path().join("images-restored");

        host.stager(host.config())
            .build(&restore_request(
                &source,
                &images,
                shared::vm::VmBuildAction::Define,
            ))
            .await
            .expect("build");

        let defined = DomainXml::new(
            tokio::fs::read_to_string(host.state().join("last-defined.xml"))
                .await
                .expect("definition"),
        );
        let disk = defined.disk_block("vdc").expect("the volume's disk");
        let image = images.join("web01-restored-vdc.img");
        assert!(
            disk.starts_with("<disk type='file' device='disk'>"),
            "{disk}"
        );
        assert!(
            disk.contains(&format!("<source file='{}'/>", image.display())),
            "{disk}"
        );
        assert!(
            disk.contains("<target dev='vdc' bus='virtio'/>"),
            "the guest still sees the disk as vdc: {disk}"
        );
    }

    #[test]
    fn only_a_block_device_disk_is_rewritten_as_a_file() {
        let mut xml = DomainXml::new(DOMAIN_XML.to_owned());
        xml.use_image_file("vda");
        xml.use_image_file("vdb");
        xml.use_image_file("vdz");
        assert_eq!(xml.text, DOMAIN_XML);

        let mut quoted = DomainXml::new(
            "<disk type=\"block\" device=\"disk\">\n  <source dev=\"/dev/vg/lv\" index=\"1\"/>\n  \
             <target dev=\"vda\"/>\n</disk>"
                .to_owned(),
        );
        quoted.use_image_file("vda");
        assert_eq!(
            quoted.text,
            "<disk type=\"file\" device=\"disk\">\n  <source file=\"/dev/vg/lv\" index=\"1\"/>\n  \
             <target dev=\"vda\"/>\n</disk>"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_uefi_domains_nvram_is_placed_and_repathed_on_restore() {
        // The restored machine points at its own copy of the variables, not at
        // the path the original domain used.
        let host = FakeHost::new().await;
        let source = restored_domain(&host, "vda vda.full.qcow2\n").await;
        tokio::fs::write(source.join("nvram.fd"), vec![9u8; 1024])
            .await
            .expect("nvram");
        let images = host.root.path().join("images-restored");

        host.stager(host.config())
            .build(&restore_request(
                &source,
                &images,
                shared::vm::VmBuildAction::Define,
            ))
            .await
            .expect("build");

        let placed = images.join("web01-restored-nvram.fd");
        assert!(is_file(&placed).await, "nvram placed");
        let defined = tokio::fs::read_to_string(host.state().join("last-defined.xml"))
            .await
            .expect("definition");
        assert!(defined.contains(&placed.to_string_lossy().into_owned()));
        assert!(!defined.contains("/var/lib/libvirt/qemu/nvram/web01_VARS.fd"));
    }

    #[tokio::test]
    async fn a_staged_domain_whose_chain_is_empty_is_refused() {
        let host = FakeHost::new().await;
        let source = restored_domain(&host, "vda vda.full.qcow2\n").await;
        tokio::fs::write(source.join(CHAIN_FILE), "\n   \n")
            .await
            .expect("chain");

        let error = host
            .stager(host.config())
            .build(&VmBuildRequest {
                source_dir: source.to_string_lossy().into_owned(),
                name: "web01-restored".to_owned(),
                image_dir: host
                    .root
                    .path()
                    .join("images-restored")
                    .to_string_lossy()
                    .into_owned(),
                action: shared::vm::VmBuildAction::Define,
            })
            .await
            .expect_err("no chain entries");

        assert!(error.to_string().contains("chain.txt"), "{error}");
    }

    #[tokio::test]
    async fn a_disk_whose_base_image_is_missing_is_refused() {
        let host = FakeHost::new().await;
        let source = restored_domain(&host, "vda vda.full.qcow2\n").await;
        tokio::fs::remove_file(source.join("vda.full.qcow2"))
            .await
            .expect("remove base");
        let images = host.root.path().join("images-restored");

        let error = host
            .stager(host.config())
            .build(&restore_request(
                &source,
                &images,
                shared::vm::VmBuildAction::Define,
            ))
            .await
            .expect_err("missing base image");

        assert!(error.to_string().contains("missing"), "{error}");
        // Refused before anything was placed, so a half-built domain is not
        // left behind for the operator to clean up.
        assert!(!is_file(&images.join("web01-restored-vda.qcow2")).await);
    }

    /// The headroom the free-space tests keep: large against the tiny images
    /// the doubles write, so a filesystem rounding allocations up to its
    /// block size cannot tip a figure across it.
    #[cfg(unix)]
    const TEST_HEADROOM: u64 = 16 * 1024;

    #[cfg(unix)]
    impl FakeHost {
        /// Where the stager reads the staging filesystem's space from.
        fn space_file(&self) -> PathBuf {
            self.state().join("space")
        }

        /// Records `available` free bytes on a 100 KiB filesystem, small
        /// enough that its 2 % share stays below [`TEST_HEADROOM`].
        async fn set_free(&self, available: u64) {
            tokio::fs::write(self.space_file(), format!("{available} 102400\n"))
                .await
                .expect("write space");
        }

        /// One run with `available` bytes free that writes 96 KiB images,
        /// starting a new chain once `full_interval` increments are written.
        async fn stage_full_with_room(
            &self,
            available: u64,
            full_interval: u32,
        ) -> Vec<VmSnapshotOutcome> {
            self.set_free(available).await;
            self.measured_stager(
                VmSnapshotConfig {
                    full_interval,
                    ..self.config()
                },
                backup_kib(96),
            )
            .stage_all()
            .await
            .unwrap()
        }

        /// One run that is refused for lack of space, and the calls the
        /// doubles received.
        async fn refused_for_space(&self) -> String {
            let outcomes = self
                .measured_stager(self.config(), Vec::new())
                .stage_all()
                .await
                .unwrap();
            let error = only(&outcomes).error.as_deref().expect("refused");
            assert!(error.contains("not enough free space"), "{error}");
            self.calls().await
        }

        /// A stager that reads the staging filesystem's space from
        /// [`Self::space_file`].
        fn measured_stager(
            &self,
            config: VmSnapshotConfig,
            extra_env: Vec<(String, String)>,
        ) -> VmStager {
            self.stager_with_env(config, extra_env)
                .with_recorded_space(self.space_file(), TEST_HEADROOM)
        }
    }

    #[cfg(unix)]
    fn backup_kib(kib: u32) -> Vec<(String, String)> {
        vec![("MOCK_VIRT_BACKUP_KIB".to_owned(), kib.to_string())]
    }

    /// A host with plenty of room whose one 64 KiB domain has been staged
    /// twice, so its chain holds a full image and one increment.
    #[cfg(unix)]
    async fn host_with_a_chain_of_two() -> FakeHost {
        let host = FakeHost::new().await;
        host.define("truenas", "running", "truenas.qcow2", 64).await;
        host.set_free(10 * 1024 * 1024).await;
        let stager = host.measured_stager(host.config(), backup_kib(96));
        stager.stage_all().await.unwrap();
        stager.stage_all().await.unwrap();
        assert_eq!(host.chain("truenas").await.lines().count(), 2);
        host
    }

    /// A chain that can only be replaced by giving its space back first is
    /// replaced, rather than kept beside a new full image that runs the disk
    /// full. Keeping both is what left old backups in place, filled the
    /// staging disk and failed every run after.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_full_image_that_only_fits_in_place_of_the_chain_replaces_it() {
        let host = host_with_a_chain_of_two().await;

        // Room for neither the chain and a new 64 KiB full image beside it,
        // nor the new image alone, only for the new image in its place.
        let outcomes = host.stage_full_with_room(40 * 1024, 1).await;

        assert_eq!(only(&outcomes).error, None);
        assert_eq!(only(&outcomes).action, VmRunAction::FullImage);
        assert_eq!(host.chain("truenas").await.trim(), "vda vda.full.qcow2");
        assert_eq!(
            staged_names(&host, "truenas").await,
            vec![
                "chain.txt",
                "checkpoint.txt",
                "domain.xml",
                "vda.full.qcow2"
            ],
            "the increments of the replaced chain must be gone"
        );
    }

    /// When the chain had to go to make room and the job then fails, the
    /// domain is left with no local images and no chain, never a chain
    /// naming images that are gone, and the next run starts over with a
    /// full image rather than an increment from a checkpoint it no longer
    /// has images for.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_failed_job_after_the_chain_made_room_recovers_with_a_full_image() {
        let host = host_with_a_chain_of_two().await;

        // Room for the new full only in place of the chain, and libvirt then
        // refuses to start the job.
        host.set_free(40 * 1024).await;
        let mut failing = backup_kib(96);
        failing.push(("MOCK_VIRT_FAIL_BACKUP".to_owned(), "1".to_owned()));
        let outcomes = host
            .measured_stager(
                VmSnapshotConfig {
                    full_interval: 1,
                    ..host.config()
                },
                failing,
            )
            .stage_all()
            .await
            .unwrap();

        assert!(
            only(&outcomes).error.is_some(),
            "the refused job fails the run"
        );
        assert_eq!(
            staged_names(&host, "truenas").await,
            vec!["domain.xml"],
            "the chain made room and nothing replaced it, so no chain may name it"
        );

        host.set_free(10 * 1024 * 1024).await;
        let outcomes = host
            .measured_stager(host.config(), backup_kib(96))
            .stage_all()
            .await
            .unwrap();

        assert_eq!(only(&outcomes).error, None);
        assert_eq!(only(&outcomes).action, VmRunAction::FullImage);
        assert!(
            !host
                .last_backup_xml("truenas")
                .await
                .contains("<incremental>"),
            "the run after the failure must not continue a chain it has no images for"
        );
        assert_eq!(host.chain("truenas").await.trim(), "vda vda.full.qcow2");
    }

    /// A chain that cannot be deleted keeps every image it names: deleting
    /// them first would leave exactly the chain-naming-missing-images state
    /// the order exists to prevent.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_chain_that_cannot_be_deleted_keeps_its_images_and_refuses_the_run() {
        let host = FakeHost::new().await;
        host.define("truenas", "running", "truenas.qcow2", 64).await;
        host.set_free(10 * 1024 * 1024).await;
        host.measured_stager(host.config(), backup_kib(96))
            .stage_all()
            .await
            .unwrap();
        // Swap the chain for a directory holding the same text, which
        // `remove_file` refuses.
        let chain = host.staged("truenas").join(CHAIN_FILE);
        tokio::fs::remove_file(&chain).await.unwrap();
        tokio::fs::create_dir(&chain).await.unwrap();

        let outcomes = host.stage_full_with_room(40 * 1024, 0).await;

        let error = only(&outcomes).error.as_deref().expect("refused");
        assert!(error.contains("could not be deleted"), "{error}");
        assert!(error.contains(CHAIN_FILE), "{error}");
        assert!(
            is_file(&host.staged("truenas").join("vda.full.qcow2")).await,
            "no image may go while the chain naming it stays"
        );
    }

    /// Space a previous image could not give back is not there for the new
    /// one, so a run where one of them cannot be deleted is refused instead
    /// of carrying on as though the room had been made - and refused before
    /// any is deleted, so the run costs none of the others.
    #[cfg(unix)]
    #[tokio::test]
    async fn an_image_that_cannot_be_deleted_to_make_room_refuses_the_run() {
        let host = FakeHost::new().await;
        host.define("truenas", "running", "truenas.qcow2", 64).await;
        host.set_free(10 * 1024 * 1024).await;
        host.measured_stager(host.config(), backup_kib(96))
            .stage_all()
            .await
            .unwrap();
        // A directory where an image would be: it counts towards the space
        // the run could reclaim, and `remove_file` refuses it.
        let stuck = host.staged("truenas").join("vda.stuck.qcow2");
        tokio::fs::create_dir(&stuck).await.unwrap();
        tokio::fs::write(stuck.join("data"), vec![0u8; 64 * 1024])
            .await
            .unwrap();

        let outcomes = host.stage_full_with_room(40 * 1024, 0).await;

        let error = only(&outcomes).error.as_deref().expect("refused");
        assert!(error.contains("cannot all be deleted"), "{error}");
        assert!(error.contains("vda.stuck.qcow2"), "{error}");
        assert!(error.contains("Nothing was deleted"), "{error}");
        let calls = host.calls().await;
        assert_eq!(
            calls.matches("virsh backup-begin").count(),
            1,
            "no job may start into space that was never freed: {calls}"
        );
        assert!(
            is_file(&host.staged("truenas").join("vda.full.qcow2")).await,
            "a refused run must not cost the images that could have been deleted"
        );
        assert_eq!(
            host.chain("truenas").await.trim(),
            "vda vda.full.qcow2",
            "nothing was deleted, so the chain still names a complete set"
        );
    }

    /// A full image that does not fit even once the chain is gone is refused
    /// before anything is deleted, with the figures in the reason.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_full_image_that_cannot_fit_on_the_filesystem_is_refused_and_keeps_the_chain() {
        let host = FakeHost::new().await;
        host.define("truenas", "running", "truenas.qcow2", 64).await;
        host.set_free(10 * 1024 * 1024).await;
        host.measured_stager(host.config(), Vec::new())
            .stage_all()
            .await
            .unwrap();
        let checkpoints = host.checkpoints("truenas").await;

        host.set_free(4 * 1024).await;
        let outcomes = host
            .measured_stager(
                VmSnapshotConfig {
                    full_interval: 0,
                    ..host.config()
                },
                Vec::new(),
            )
            .stage_all()
            .await
            .unwrap();

        let error = only(&outcomes).error.as_deref().expect("refused");
        assert!(error.contains("not enough free space"), "{error}");
        assert!(error.contains("Nothing was deleted"), "{error}");
        assert!(error.contains(&host.staging_dir()), "{error}");
        assert_eq!(host.chain("truenas").await.trim(), "vda vda.full.qcow2");
        assert!(is_file(&host.staged("truenas").join("vda.full.qcow2")).await);
        assert_eq!(
            host.checkpoints("truenas").await,
            checkpoints,
            "a refused run must not cost the chain its checkpoints"
        );
    }

    /// The first run of a domain has no chain to give back, so a filesystem
    /// without room for its full image refuses it outright, before libvirt
    /// is asked to write anything.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_first_full_image_without_room_never_starts_a_job() {
        let host = FakeHost::new().await;
        host.define("truenas", "running", "truenas.qcow2", 64).await;
        host.set_free(32 * 1024).await;

        let calls = host.refused_for_space().await;
        assert!(!calls.contains("virsh backup-begin"), "{calls}");
    }

    /// An increment the filesystem has no room for is replaced by a full
    /// image that takes the chain's place, since adding to the chain can
    /// only make the shortage worse.
    #[cfg(unix)]
    #[tokio::test]
    async fn an_increment_without_room_becomes_a_full_image_in_place_of_the_chain() {
        let host = FakeHost::new().await;
        host.define("truenas", "running", "truenas.qcow2", 64).await;
        host.set_free(10 * 1024 * 1024).await;
        let stager = host.measured_stager(host.config(), backup_kib(96));
        stager.stage_all().await.unwrap();

        host.set_free(20 * 1024).await;
        let outcomes = stager.stage_all().await.unwrap();

        assert_eq!(only(&outcomes).error, None);
        assert_eq!(only(&outcomes).action, VmRunAction::FullImage);
        assert!(
            !host
                .last_backup_xml("truenas")
                .await
                .contains("<incremental>"),
            "the run must not have asked for an increment"
        );
        assert_eq!(host.chain("truenas").await.trim(), "vda vda.full.qcow2");
    }

    /// A job that is running the staging filesystem out of space is aborted
    /// before the disk is full, because a full target makes QEMU fail the
    /// guest's own writes - the `TrueNAS` boot pool errors and crash.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_job_filling_the_staging_filesystem_is_aborted_before_it_is_full() {
        let host = FakeHost::new().await;
        host.define("truenas", "running", "truenas.qcow2", 64).await;
        host.set_free(10 * 1024 * 1024).await;
        let stager = host.measured_stager(
            host.config(),
            vec![
                ("MOCK_VIRT_JOB_RUNNING".to_owned(), "1".to_owned()),
                (
                    "MOCK_VIRT_SPACE_AFTER_BEGIN".to_owned(),
                    "4096 102400".to_owned(),
                ),
            ],
        );

        let outcomes = tokio::time::timeout(Duration::from_secs(30), stager.stage_all())
            .await
            .expect("the space watch must end the run, not the snapshot timeout")
            .unwrap();

        let error = only(&outcomes).error.as_deref().expect("aborted");
        assert!(
            error.contains("aborted because the staging filesystem"),
            "{error}"
        );
        let calls = host.calls().await;
        assert!(calls.contains("virsh domjobabort truenas"), "{calls}");
        assert!(
            !is_file(&host.staged("truenas").join("vda.full.qcow2.part")).await,
            "the aborted job's partial image must not stay behind"
        );
    }

    /// A failed job is reported with the reason libvirt gives, rather than
    /// only the job type "Failed".
    #[cfg(unix)]
    #[tokio::test]
    async fn a_failed_job_reports_the_reason_libvirt_gives() {
        let host = FakeHost::new().await;
        host.define("truenas", "running", "truenas.qcow2", 8).await;
        let stager = host.stager_with_env(
            host.config(),
            vec![
                ("MOCK_VIRT_JOB_FAILED".to_owned(), "1".to_owned()),
                (
                    "MOCK_VIRT_JOB_ERROR".to_owned(),
                    "operation failed: job 'backup' failed in QEMU".to_owned(),
                ),
            ],
        );

        let outcomes = stager.stage_all().await.unwrap();

        let error = only(&outcomes).error.as_deref().expect("failed");
        assert_eq!(
            error,
            "libvirt's backup job for truenas failed: operation failed: job 'backup' failed in \
             QEMU"
        );
    }

    /// A job that failed with the staging filesystem nearly full says that
    /// is the likely cause, whether or not libvirt does.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_failed_job_on_a_nearly_full_filesystem_names_the_space() {
        let host = FakeHost::new().await;
        host.define("truenas", "running", "truenas.qcow2", 8).await;
        host.set_free(10 * 1024 * 1024).await;
        let stager = host.measured_stager(
            host.config(),
            vec![
                ("MOCK_VIRT_JOB_FAILED".to_owned(), "1".to_owned()),
                (
                    "MOCK_VIRT_SPACE_AFTER_BEGIN".to_owned(),
                    "12288 102400".to_owned(),
                ),
            ],
        );

        let outcomes = stager.stage_all().await.unwrap();

        let error = only(&outcomes).error.as_deref().expect("failed");
        assert!(
            error.starts_with("libvirt's backup job for truenas failed."),
            "{error}"
        );
        assert!(
            error.contains("/var/log/libvirt/qemu/truenas.log"),
            "{error}"
        );
        assert!(error.contains("has only 12.0 KiB free"), "{error}");
    }

    /// A shut off domain whose disk changed, on a filesystem with room for
    /// the new copy only in place of the previous one, gets the previous
    /// copy deleted first and is copied, rather than refused.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_changed_shut_off_domain_that_only_fits_in_place_replaces_its_copy() {
        let host = FakeHost::new().await;
        let source = host.define("mail01", "shut_off", "mail01.raw", 64).await;
        host.set_free(10 * 1024 * 1024).await;
        let stager = host.measured_stager(host.config(), Vec::new());
        assert_eq!(
            only(&stager.stage_all().await.unwrap()).action,
            VmRunAction::Copy
        );

        // The disk changes after the copy, so the next run must copy again.
        tokio::time::sleep(Duration::from_millis(20)).await;
        tokio::fs::write(&source, vec![1u8; 64 * 1024])
            .await
            .unwrap();

        // Room for the new 64 KiB copy plus the headroom only once the
        // previous copy is gone; without that, the run would be refused.
        host.set_free(40 * 1024).await;
        let outcomes = stager.stage_all().await.unwrap();

        assert_eq!(only(&outcomes).error, None);
        assert_eq!(only(&outcomes).action, VmRunAction::Copy);
        assert_eq!(
            tokio::fs::read(host.staged("mail01").join("vda.img"))
                .await
                .unwrap(),
            vec![1u8; 64 * 1024],
            "the copy is of the changed disk"
        );
        assert_eq!(host.chain("mail01").await.trim(), "vda vda.img");
    }

    /// The offline-copy counterpart of the chain and fallback-copy recovery
    /// tests: when the previous copies had to go to make room and a disk's
    /// copy then fails, the run leaves no chain naming copies that are gone,
    /// and the next run with room copies what is missing and writes a chain
    /// again.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_failed_offline_copy_after_making_room_recovers_on_the_next_run() {
        let host = FakeHost::new().await;
        let vda = host
            .define("mail01", "shut_off", "mail01-vda.raw", 32)
            .await;
        host.add_disk("mail01", "vdb", "mail01-vdb.raw", 32).await;
        let vdb = host.root.path().join("images").join("mail01-vdb.raw");
        host.set_free(10 * 1024 * 1024).await;
        let stager = host.measured_stager(host.config(), Vec::new());
        stager.stage_all().await.unwrap();

        // Both disks change; vdb's source turns into something `copy` cannot
        // read, so its copy fails after make_room has deleted both old copies.
        tokio::time::sleep(Duration::from_millis(20)).await;
        tokio::fs::write(&vda, vec![1u8; 32 * 1024]).await.unwrap();
        tokio::fs::remove_file(&vdb).await.unwrap();
        tokio::fs::create_dir(&vdb).await.unwrap();
        tokio::fs::write(vdb.join("data"), vec![2u8; 32 * 1024])
            .await
            .unwrap();
        host.set_free(40 * 1024).await;

        let outcomes = stager.stage_all().await.unwrap();

        assert!(
            only(&outcomes).error.is_some(),
            "the failed copy fails the run"
        );
        assert!(
            !is_file(&host.staged("mail01").join(CHAIN_FILE)).await,
            "no chain may name the copy that is gone"
        );
        assert!(!is_file(&host.staged("mail01").join("vdb.img")).await);

        tokio::fs::remove_dir_all(&vdb).await.unwrap();
        tokio::fs::write(&vdb, vec![3u8; 32 * 1024]).await.unwrap();
        host.set_free(10 * 1024 * 1024).await;
        let outcomes = stager.stage_all().await.unwrap();

        assert_eq!(only(&outcomes).error, None);
        assert_eq!(
            tokio::fs::read(host.staged("mail01").join("vdb.img"))
                .await
                .unwrap(),
            vec![3u8; 32 * 1024]
        );
        assert_eq!(
            host.chain("mail01").await,
            "vda vda.img\nvdb vdb.img\n",
            "the recovered run names every disk again"
        );
    }

    /// A shut off domain whose disks exceed its limit is refused before
    /// anything is copied, the same as a running one.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_shut_off_domain_over_its_limit_is_refused_before_copying() {
        let host = FakeHost::new().await;
        host.define("mail01", "shut_off", "mail01.raw", 64).await;
        let mut config = host.config();
        config.default_limit_bytes = 16 * 1024;

        let outcomes = host.stager(config).stage_all().await.unwrap();

        let error = only(&outcomes).error.as_deref().expect("refused");
        assert!(error.contains("exceeds the limit"), "{error}");
        assert!(!is_file(&host.staged("mail01").join("vda.img")).await);
    }

    /// A shut off domain whose disks did not change writes nothing, so a full
    /// staging filesystem is no reason to fail it.
    #[cfg(unix)]
    #[tokio::test]
    async fn an_unchanged_shut_off_domain_needs_no_free_space() {
        let host = FakeHost::new().await;
        host.define("mail01", "shut_off", "mail01.raw", 64).await;
        host.set_free(10 * 1024 * 1024).await;
        let stager = host.measured_stager(host.config(), Vec::new());
        assert_eq!(
            only(&stager.stage_all().await.unwrap()).action,
            VmRunAction::Copy
        );

        host.set_free(0).await;
        let outcomes = stager.stage_all().await.unwrap();

        assert_eq!(only(&outcomes).error, None);
        assert_eq!(only(&outcomes).action, VmRunAction::Unchanged);
    }

    /// A running domain copied from a snapshot whose new copy only fits in
    /// place of the previous one gets the previous one deleted first, rather
    /// than refused or left to fill the disk beside it.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_fallback_copy_that_only_fits_in_place_replaces_the_previous_copy() {
        let host = FakeHost::new().await;
        host.define("build01", "running", "build01.raw", 64).await;
        host.set_free(10 * 1024 * 1024).await;
        let stager = host.measured_stager(host.config(), Vec::new());
        assert_eq!(
            only(&stager.stage_all().await.unwrap()).action,
            VmRunAction::Copy
        );
        assert!(is_file(&host.staged("build01").join("vda.img")).await);

        // Room for the new 64 KiB copy plus the headroom only once the
        // previous 64 KiB copy is gone.
        host.set_free(40 * 1024).await;
        let outcomes = stager.stage_all().await.unwrap();

        assert_eq!(only(&outcomes).error, None);
        assert_eq!(only(&outcomes).action, VmRunAction::Copy);
        assert_eq!(
            staged_names(&host, "build01").await,
            vec!["chain.txt", "domain.xml", "vda.img"]
        );
        assert_eq!(host.chain("build01").await.trim(), "vda vda.img");
    }

    /// The fallback-copy counterpart of the chain case: when the previous
    /// copy had to go to make room and libvirt then refuses the snapshot,
    /// the domain is left without a copy or a chain naming one, and the
    /// next run with room copies it again.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_failed_snapshot_after_the_copy_made_room_recovers_with_a_new_copy() {
        let host = FakeHost::new().await;
        host.define("build01", "running", "build01.raw", 64).await;
        host.set_free(10 * 1024 * 1024).await;
        host.measured_stager(host.config(), Vec::new())
            .stage_all()
            .await
            .unwrap();
        assert!(is_file(&host.staged("build01").join("vda.img")).await);

        host.set_free(40 * 1024).await;
        let outcomes = host
            .measured_stager(
                host.config(),
                vec![("MOCK_VIRT_FAIL_SNAPSHOT".to_owned(), "1".to_owned())],
            )
            .stage_all()
            .await
            .unwrap();

        assert!(
            only(&outcomes).error.is_some(),
            "the refused snapshot fails the run"
        );
        assert_eq!(
            staged_names(&host, "build01").await,
            vec!["domain.xml"],
            "the copy made room and nothing replaced it, so no chain may name it"
        );

        host.set_free(10 * 1024 * 1024).await;
        let outcomes = host
            .measured_stager(host.config(), Vec::new())
            .stage_all()
            .await
            .unwrap();

        assert_eq!(only(&outcomes).error, None);
        assert_eq!(only(&outcomes).action, VmRunAction::Copy);
        assert_eq!(host.chain("build01").await.trim(), "vda vda.img");
    }

    /// A running domain copied from a snapshot is refused before the snapshot
    /// is taken when its copy cannot fit, so the guest is never moved onto an
    /// overlay for a copy that would only fill the disk.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_fallback_copy_without_room_is_refused_before_the_snapshot() {
        let host = FakeHost::new().await;
        host.define("build01", "running", "build01.raw", 64).await;
        host.set_free(4 * 1024).await;

        let calls = host.refused_for_space().await;
        assert!(!calls.contains("snapshot-create-as"), "{calls}");
    }

    /// A domain directory that does not exist yet holds no images to replace.
    #[tokio::test]
    async fn a_missing_domain_directory_has_no_stored_images() {
        let root = TempDir::new().unwrap();
        assert_eq!(
            VmStager::stored_images(&root.path().join("never-staged")).await,
            Vec::<PathBuf>::new()
        );
    }

    /// The stager the agent builds for real backups measures the real
    /// filesystem and keeps the full headroom, rather than the test settings.
    #[tokio::test]
    async fn a_stager_for_real_backups_measures_the_staging_filesystem() {
        let stager = VmStager::new(VmSnapshotConfig::default(), TaskRegistry::default());
        assert!(matches!(stager.space, SpaceProbe::Filesystem));
        assert_eq!(stager.min_headroom, MIN_HEADROOM_BYTES);
    }
}
