// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Volume Shadow Copy snapshots, which a Windows backup reads from.
//!
//! The agent takes one snapshot set of every drive that holds a backup
//! source, and links each snapshot by its drive letter into a folder of its
//! own, the stage. borg runs in the stage and reads `C/Users/me` there, which
//! it archives under the same path as the live `C:\Users\me` (see [`paths`]).
//! The stage of a repository is always the same folder, because borg knows an
//! unchanged file by its full path: in a new folder each time, it would read
//! every file again.
//!
//! Windows deletes the snapshots by itself once the agent lets go of them or
//! its process ends. The record of a set, written before it is taken, is for
//! what a crash leaves behind all the same.
//!
//! What talks to Windows is behind [`ShadowCopies`], so the rest is tested on
//! every platform.

#[cfg(windows)]
mod com;
#[cfg(windows)]
pub mod host;
mod paths;
mod reason;
#[cfg(windows)]
mod volumes;

#[cfg(test)]
mod tests;
#[cfg(test)]
#[cfg(windows)]
mod windows_tests;

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock},
    time::Duration,
};

use serde::{Deserialize, Serialize};
use shared::{snapshot::FsSnapshotMode, types::RunEventType};
use tokio::sync::{Mutex, OwnedMutexGuard};
use uuid::Uuid;

pub use self::paths::Volume;
#[cfg(windows)]
pub use self::paths::archived_path;
use self::paths::{Plan, Source};
use super::{RunEvents, journal, report};

/// A snapshot set that is about to be taken.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prepared {
    /// What Windows knows the set by.
    pub set: Uuid,
    /// The volumes that cannot be in it, and why.
    pub refused: Vec<(String, String)>,
}

/// The snapshot of one volume.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShadowCopy {
    /// The [`Volume::name`] it was taken of.
    pub volume: String,
    /// The root folder of what it holds.
    pub root: PathBuf,
}

/// Takes one snapshot set. Dropped, it deletes the set it took.
pub trait ShadowCopies: Send + 'static {
    /// Starts a set of `volumes`, leaving out those that cannot be in it.
    fn prepare(
        &mut self,
        volumes: Vec<String>,
    ) -> impl Future<Output = Result<Prepared, String>> + Send;

    /// Takes the set that was prepared.
    fn take(&mut self) -> impl Future<Output = Result<Vec<ShadowCopy>, String>> + Send;

    /// Deletes the set `set`. One that does not exist is fine.
    fn delete(&mut self, set: Uuid) -> impl Future<Output = Result<(), String>> + Send;
}

/// What a backup asks to snapshot.
#[derive(Debug)]
pub struct Request {
    /// The backup sources.
    pub sources: Vec<String>,
    /// Never [`FsSnapshotMode::Off`].
    pub mode: FsSnapshotMode,
    /// Names the run's record.
    pub tag: String,
    /// Where the runs' records go.
    pub record_dir: PathBuf,
    /// The folder borg runs in: the same one for every run to the repository.
    pub stage: PathBuf,
    pub events: Option<RunEvents>,
    /// How long a dropped run waits for borg to stop before its snapshots go.
    pub reap_after: Duration,
}

/// What a run's record names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Noted {
    set: Uuid,
    stage: PathBuf,
}

/// Where borg reads the sources from, and what they are called there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Staged {
    /// The folder to run borg in.
    pub dir: PathBuf,
    pub sources: Vec<String>,
}

/// A set in use: taken, or about to be.
struct InUse<S> {
    copies: S,
    noted: Noted,
    record: journal::Record<Noted>,
    /// What it holds, in words, for the run's timeline.
    drives: Vec<String>,
    /// Keeps the next run to the repository out of the stage.
    _stage: OwnedMutexGuard<()>,
}

impl<S: ShadowCopies> InUse<S> {
    /// Takes the stage down and deletes the set, then the record. Returns why
    /// something could not be removed; the record is then kept for the
    /// agent's next start.
    async fn remove(mut self, events: Option<&RunEvents>) -> Vec<String> {
        let mut failures = Vec::new();
        if let Err(e) = remove_noted(&mut self.copies, &self.noted).await {
            let failure = format!("could not remove the snapshot of {}: {e}", self.describe());
            report(events, RunEventType::SnapshotFailed, &failure).await;
            failures.push(failure);
        } else {
            for drive in &self.drives {
                let message = format!("Volume shadow copy of {drive}");
                report(events, RunEventType::SnapshotRemoved, &message).await;
            }
            self.record.discard().await;
        }
        failures
    }

    fn describe(&self) -> String {
        self.drives.join(", ")
    }
}

/// The snapshots a run took. Remove them with [`Self::remove`] once borg is
/// done; dropped without that, as a cancelled run is, they are removed in the
/// background once borg has had time to stop.
pub struct Snapshots<S: ShadowCopies> {
    in_use: Option<InUse<S>>,
    staged: Option<Staged>,
    warnings: Vec<String>,
    events: Option<RunEvents>,
    reap_after: Duration,
}

impl<S: ShadowCopies> Snapshots<S> {
    /// Where borg runs and what it reads there, when a snapshot was taken.
    #[must_use]
    pub fn staged(&self) -> Option<&Staged> {
        self.staged.as_ref()
    }

    /// What the backup should say about sources it read live.
    #[must_use]
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    /// Removes the snapshots and the run's record. Returns why that failed;
    /// the record is then kept for the agent's next start.
    pub async fn remove(mut self) -> Vec<String> {
        self.remove_all().await
    }

    async fn remove_all(&mut self) -> Vec<String> {
        self.staged = None;
        match self.in_use.take() {
            Some(in_use) => in_use.remove(self.events.as_ref()).await,
            None => Vec::new(),
        }
    }

    /// Snapshots the drives of `request`'s sources and stages them. Returns
    /// why some sources, or all of them, are in no snapshot; in
    /// [`FsSnapshotMode::Required`] it stops at the first such reasons.
    async fn stage(
        &mut self,
        request: &Request,
        mut copies: S,
        volumes: &[Volume],
    ) -> Result<Vec<String>, String> {
        let mut plan = Plan::new(&request.sources, volumes);
        let enough = |plan: &Plan| {
            plan.drives.is_empty()
                || (request.mode == FsSnapshotMode::Required && !plan.reasons.is_empty())
        };
        if enough(&plan) {
            return Ok(plan.reasons);
        }
        let prepared = copies.prepare(plan.volumes()).await?;
        plan.refuse(&prepared.refused);
        if enough(&plan) {
            return Ok(plan.reasons);
        }
        let noted = Noted {
            set: prepared.set,
            stage: request.stage.clone(),
        };
        let mut record = journal::Record::new(&request.record_dir, &request.tag);
        record
            .note(noted.clone())
            .await
            .map_err(|e| format!("could not record the snapshot before taking it: {e}"))?;
        let drives: Vec<String> = plan
            .volumes()
            .iter()
            .map(|volume| plan.describe(volume))
            .collect();
        // Held from here on, so that whatever goes wrong, or a cancelled
        // run, still takes the set away.
        let in_use = self.in_use.insert(InUse {
            copies,
            noted,
            record,
            drives: drives.clone(),
            _stage: hold(&request.stage).await,
        });
        let taken = in_use.copies.take().await?;
        for drive in &drives {
            let message = format!("Snapshotted {drive} (volume shadow copy)");
            report(
                self.events.as_ref(),
                RunEventType::SnapshotCreated,
                &message,
            )
            .await;
        }
        let sources = link(&plan, &taken, &request.stage).await?;
        self.staged = Some(Staged {
            dir: request.stage.clone(),
            sources,
        });
        Ok(plan.reasons)
    }
}

impl<S: ShadowCopies> Drop for Snapshots<S> {
    fn drop(&mut self) {
        let Some(in_use) = self.in_use.take() else {
            return;
        };
        // Without a runtime the set goes with `in_use`, and the agent's next
        // start removes the stage.
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let (events, reap_after) = (self.events.take(), self.reap_after);
            handle.spawn(async move {
                // borg is being stopped, and must not go on to archive what
                // is left of a stage that is being taken down.
                tokio::time::sleep(reap_after).await;
                for failure in in_use.remove(events.as_ref()).await {
                    tracing::warn!("{failure}");
                }
            });
        }
    }
}

/// Snapshots the drives `request`'s sources lie on, with `opened`: what takes
/// the snapshots and the volumes of this host, or why there are none. With
/// [`FsSnapshotMode::Required`], a source that cannot be snapshotted fails
/// the run; otherwise it is read live and the result's warnings say so.
///
/// # Errors
///
/// Returns why a required snapshot could not be taken.
pub async fn take<S: ShadowCopies>(
    request: Request,
    opened: Result<(S, Vec<Volume>), String>,
) -> Result<Snapshots<S>, String> {
    let mut snapshots = Snapshots {
        in_use: None,
        staged: None,
        warnings: Vec::new(),
        events: request.events.clone(),
        reap_after: request.reap_after,
    };
    let staged = match opened {
        Ok((copies, volumes)) => snapshots.stage(&request, copies, &volumes).await,
        Err(e) => Err(e),
    };
    let (reasons, live) = match staged {
        Ok(reasons) => (reasons, "it was backed up live"),
        Err(e) => (
            vec![format!("could not snapshot the sources: {e}")],
            "they were backed up live",
        ),
    };
    for reason in &reasons {
        report(
            request.events.as_ref(),
            RunEventType::SnapshotFailed,
            reason,
        )
        .await;
    }
    let refused = request.mode == FsSnapshotMode::Required && !reasons.is_empty();
    if refused || snapshots.staged.is_none() {
        for failure in snapshots.remove_all().await {
            tracing::warn!("{failure}");
        }
    }
    if refused {
        return Err(reasons.join("; "));
    }
    snapshots.warnings = reasons
        .into_iter()
        .map(|reason| format!("{reason}; {live}"))
        .collect();
    Ok(snapshots)
}

/// Links each of `taken` into `stage` by the drives `plan` has for its
/// volume, and returns what borg is to read there.
async fn link(plan: &Plan, taken: &[ShadowCopy], stage: &Path) -> Result<Vec<String>, String> {
    let failed = |e: std::io::Error| format!("could not set up {}: {e}", stage.display());
    // What a run that was not cleaned up after left there.
    clear(stage).await.map_err(failed)?;
    tokio::fs::create_dir_all(stage).await.map_err(failed)?;
    for drive in &plan.drives {
        let copy = taken
            .iter()
            .find(|copy| copy.volume == drive.volume)
            .ok_or_else(|| format!("Windows took no snapshot of drive {}:", drive.letter))?;
        link_folder(&copy.root, &stage.join(drive.letter.to_string()))
            .await
            .map_err(failed)?;
    }
    let mut sources = Vec::new();
    for source in &plan.sources {
        match source {
            Source::Live(path) => sources.push(path.clone()),
            // borg would archive the link itself, so it is named what the
            // drive holds instead.
            Source::Snapshotted(path) if path.is_root() => {
                sources.extend(root_entries(stage, &path.archived()).await?);
            }
            Source::Snapshotted(path) => sources.push(path.archived()),
        }
    }
    Ok(sources)
}

/// How many characters the names in a drive's root may add up to. Windows
/// starts no program with a command line of more than 32767.
const MAX_ROOT_NAMES: usize = 16_000;

/// Everything in the root of the drive linked at `drive` in `stage`, as borg
/// is to be given it.
async fn root_entries(stage: &Path, drive: &str) -> Result<Vec<String>, String> {
    let failed = |e: std::io::Error| format!("could not list the root of drive {drive}: {e}");
    let mut entries = tokio::fs::read_dir(stage.join(drive))
        .await
        .map_err(failed)?;
    let mut names = Vec::new();
    while let Some(entry) = entries.next_entry().await.map_err(failed)? {
        let name = entry.file_name().into_string().map_err(|name| {
            format!(
                "the name of {} in the root of drive {drive} is not valid Unicode",
                name.display()
            )
        })?;
        names.push(format!("{drive}/{name}"));
    }
    names.sort_unstable();
    if names.iter().map(String::len).sum::<usize>() > MAX_ROOT_NAMES {
        return Err(format!(
            "the root of drive {drive} holds too many files to name them all to borg; configure \
             its folders as sources instead"
        ));
    }
    Ok(names)
}

/// Takes down the stage `noted` names and deletes its set.
async fn remove_noted(copies: &mut impl ShadowCopies, noted: &Noted) -> Result<(), String> {
    clear(&noted.stage)
        .await
        .map_err(|e| format!("could not remove {}: {e}", noted.stage.display()))?;
    copies.delete(noted.set).await
}

/// Removes `stage` and the links in it. Anything else in it is not the
/// agent's, and makes it fail: nothing is ever removed through a link.
async fn clear(stage: &Path) -> std::io::Result<()> {
    let mut links = match tokio::fs::read_dir(stage).await {
        Ok(links) => links,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    while let Some(link) = links.next_entry().await? {
        remove_link(&link.path()).await?;
    }
    tokio::fs::remove_dir(stage).await
}

/// Makes `at` a link to the folder `root`.
#[cfg(windows)]
async fn link_folder(root: &Path, at: &Path) -> std::io::Result<()> {
    tokio::fs::symlink_dir(root, at).await
}

/// Makes `at` a link to the folder `root`.
#[cfg(unix)]
async fn link_folder(root: &Path, at: &Path) -> std::io::Result<()> {
    tokio::fs::symlink(root, at).await
}

/// Removes the link to a folder at `at`, not what it points to. Windows
/// refuses to remove a folder that holds anything this way.
#[cfg(windows)]
async fn remove_link(at: &Path) -> std::io::Result<()> {
    tokio::fs::remove_dir(at).await
}

/// Removes the link at `at`, not what it points to.
#[cfg(unix)]
async fn remove_link(at: &Path) -> std::io::Result<()> {
    tokio::fs::remove_file(at).await
}

/// The stages in use by a run of this agent.
static STAGES: LazyLock<Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>> = LazyLock::new(Mutex::default);

/// Waits until no other run uses `stage`: a cancelled run's is taken down a
/// moment after the next run to the repository may start.
async fn hold(stage: &Path) -> OwnedMutexGuard<()> {
    let lock = Arc::clone(STAGES.lock().await.entry(stage.to_path_buf()).or_default());
    lock.lock_owned().await
}

/// Removes the snapshots runs left behind when the agent stopped mid-run, as
/// the records in `dir` name them, with what `open` returns. A record whose
/// snapshots cannot be removed is kept for the next attempt. Returns why each
/// removal failed.
async fn remove_leftovers<S: ShadowCopies>(
    dir: &Path,
    open: impl AsyncFnOnce() -> Result<S, String>,
) -> Vec<String> {
    let (records, mut failures) = journal::leftovers::<Noted>(dir).await;
    if records.is_empty() {
        return failures;
    }
    let mut copies = match open().await {
        Ok(copies) => copies,
        Err(e) => {
            failures.push(format!("could not remove leftover snapshots: {e}"));
            return failures;
        }
    };
    for record in records {
        let before = failures.len();
        for noted in &record.taken {
            let _stage = hold(&noted.stage).await;
            if let Err(e) = remove_noted(&mut copies, noted).await {
                failures.push(format!("could not remove a leftover snapshot: {e}"));
            }
        }
        if failures.len() == before {
            record.forget().await;
        }
    }
    failures
}

/// The folder the runs to `repository` stage their snapshots in, below
/// `root`. The name is short, because Windows by default finds no file whose
/// path is longer than 260 characters, and this adds to each one.
#[must_use]
pub fn stage_for(root: &Path, repository: &str) -> PathBuf {
    // FNV-1a: the same in every version of the agent, unlike the standard
    // library's hashes.
    let hash = repository.bytes().fold(0x811C_9DC5u32, |hash, byte| {
        (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193)
    });
    root.join(format!("{hash:08x}"))
}
