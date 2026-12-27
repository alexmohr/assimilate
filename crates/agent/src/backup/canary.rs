// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The canary file a canary-enabled backup writes into its first source
//! directory and reads back from the archive afterwards.
//!
//! The agent runs as root and that directory is often writable by an
//! ordinary user, so the file is only ever created fresh: under a name unique
//! to the run, never through a symlink and never over anything already there.
//! A planted link cannot redirect the write onto another file, and two
//! schedules sharing a source cannot overwrite each other's nonce.
//!
//! It is written after the pre-backup commands and removed before the
//! post-backup ones, either of which may mount the source, and removed too
//! when the run is cancelled or fails.

use std::{
    collections::HashSet,
    ffi::OsStr,
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use shared::task_registry::TaskRegistry;
use tokio::{
    fs::{DirEntry, File},
    io::{AsyncWrite, AsyncWriteExt},
};
use tracing::{info, warn};
use uuid::Uuid;

use super::{BackupEngine, BackupError, CanaryToken};

/// The start of every canary file name; the run's nonce follows it.
pub(crate) const CANARY_FILE_PREFIX: &str = ".assimilate-canary-";

/// Creates `path` for writing, failing if anything, a symlink included,
/// already has that name.
pub(crate) async fn create_canary_file(path: &Path) -> std::io::Result<File> {
    let mut options = tokio::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options
        .custom_flags(nix::fcntl::OFlag::O_NOFOLLOW.bits())
        .mode(0o600);
    options.open(path).await
}

/// The directory a run's canary file goes to: the first of `backup_sources`
/// that is one. Named as the source is, so borg archives the two alike.
async fn canary_dir(backup_sources: &[String]) -> Result<&Path, BackupError> {
    for source in backup_sources {
        if !source.starts_with('!') && tokio::fs::metadata(source).await.is_ok_and(|m| m.is_dir()) {
            // borg strips what comes before a `/./`. A source that only ends
            // in `/.` has none, so adding the name must not make one.
            let source = source.strip_suffix("/.").unwrap_or(source);
            let dir = if source.is_empty() { "/" } else { source };
            return Ok(Path::new(dir));
        }
    }
    Err(BackupError::BorgFailed(
        "no usable backup source directory for canary file".to_owned(),
    ))
}

fn new_canary(dir: &Path) -> CanaryToken {
    let nonce = Uuid::new_v4().to_string();
    CanaryToken {
        canary_path: dir.join(format!("{CANARY_FILE_PREFIX}{nonce}")),
        expected_content: format!("{{\"nonce\":\"{nonce}\"}}"),
        nonce,
    }
}

/// How old a canary file must be to count as left behind. This agent knows
/// its own runs, but another host may be backing up the same network share.
const LEFTOVER_AGE: Duration = Duration::from_hours(24);

/// The nonces of the canary files runs of this agent have in place.
static IN_PLACE: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Mutex::default);

fn in_place() -> MutexGuard<'static, HashSet<String>> {
    IN_PLACE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The nonce in the name of a canary file; `None` for any other name.
fn nonce_in(name: &OsStr) -> Option<String> {
    let nonce = name.to_str()?.strip_prefix(CANARY_FILE_PREFIX)?;
    let written = Uuid::parse_str(nonce).ok()?.to_string();
    (written == nonce).then_some(written)
}

/// Removes the canary files that agents killed during a run left in `dir`.
pub(super) async fn remove_leftovers(dir: &Path) {
    let mut entries = match tokio::fs::read_dir(dir).await {
        Ok(entries) => entries,
        Err(e) => {
            warn!(path = %dir.display(), error = %e, "could not look for old canary files");
            return;
        }
    };
    while let Ok(Some(entry)) = entries.next_entry().await {
        let left_behind =
            nonce_in(&entry.file_name()).is_some_and(|nonce| !in_place().contains(&nonce));
        if left_behind && is_old(&entry).await {
            info!(path = %entry.path().display(), "removing a canary file left behind");
            remove_canary_file(&entry.path()).await;
        }
    }
}

async fn is_old(entry: &DirEntry) -> bool {
    entry
        .metadata()
        .await
        .and_then(|metadata| metadata.modified())
        .is_ok_and(|modified| {
            modified
                .elapsed()
                .is_ok_and(|elapsed| elapsed > LEFTOVER_AGE)
        })
}

/// Removes the canary file at `path`, unless what now has its name is no
/// longer a regular file: only a file a run created is ever deleted.
async fn remove_canary_file(path: &Path) {
    let metadata = match tokio::fs::symlink_metadata(path).await {
        Ok(metadata) => metadata,
        Err(e) => {
            warn!(path = %path.display(), error = %e, "failed to inspect canary file");
            return;
        }
    };
    if !metadata.file_type().is_file() {
        warn!(path = %path.display(), "canary path is not a regular file, leaving it in place");
        return;
    }
    if let Err(e) = tokio::fs::remove_file(path).await {
        warn!(path = %path.display(), error = %e, "failed to remove canary file");
    }
}

/// The canary of one run: its token, once written, and its file for as long
/// as borg needs it. Dropping it, as a cancel does, removes the file too.
pub struct RunCanary {
    token: Option<CanaryToken>,
    file: Option<CanaryFile>,
    task_registry: TaskRegistry,
}

impl RunCanary {
    /// A canary that is not written yet. A cancelled run's file is removed by
    /// a task registered with `task_registry`.
    #[must_use]
    pub fn new(task_registry: TaskRegistry) -> Self {
        Self {
            token: None,
            file: None,
            task_registry,
        }
    }

    /// The canary `token` stands for, whose file is the caller's.
    #[cfg(test)]
    pub(super) fn written(token: CanaryToken) -> Self {
        Self {
            token: Some(token),
            ..Self::new(TaskRegistry::default())
        }
    }

    /// What to look for in the archive; `None` when no file was written.
    #[must_use]
    pub fn token(&self) -> Option<&CanaryToken> {
        self.token.as_ref()
    }

    /// Writes the file into the first directory of `backup_sources`. A
    /// failure is logged, and the backup goes on without a canary.
    pub(super) async fn write(&mut self, backup_sources: &[String]) {
        if self.token.is_some() {
            return;
        }
        if let Err(e) = self.try_write(backup_sources).await {
            warn!(error = %e, "canary write failed, proceeding without");
        }
    }

    async fn try_write(&mut self, backup_sources: &[String]) -> Result<(), BackupError> {
        let dir = canary_dir(backup_sources).await?;
        remove_leftovers(dir).await;
        let token = new_canary(dir);
        // From here on a cancel has a file to remove.
        let file = self
            .file
            .insert(CanaryFile::new(&token, self.task_registry.clone()));
        let written = match create_canary_file(&token.canary_path).await {
            Ok(created) => BackupEngine::fill_canary(created, token).await,
            Err(e) => Err(e.into()),
        };
        // One that could not be written is gone already, or not this run's.
        if written.is_err() {
            file.path = None;
        }
        self.token = Some(written?);
        Ok(())
    }

    /// Removes the file, if it is there; the token stays.
    pub async fn remove(&mut self) {
        if let Some(mut file) = self.file.take()
            && let Some(path) = file.path.clone()
        {
            remove_canary_file(&path).await;
            file.path = None;
        }
    }
}

/// A canary file on the disk, which no other run takes for a leftover.
struct CanaryFile {
    nonce: String,
    /// The file to remove; `None` once there is none.
    path: Option<PathBuf>,
    task_registry: TaskRegistry,
}

impl CanaryFile {
    fn new(token: &CanaryToken, task_registry: TaskRegistry) -> Self {
        in_place().insert(token.nonce.clone());
        Self {
            nonce: token.nonce.clone(),
            path: Some(token.canary_path.clone()),
            task_registry,
        }
    }
}

impl Drop for CanaryFile {
    fn drop(&mut self) {
        in_place().remove(&self.nonce);
        // Without a runtime the agent is gone; a later run removes the file.
        if let Some(path) = self.path.take()
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            self.task_registry
                .register(runtime.spawn(async move { remove_canary_file(&path).await }));
        }
    }
}

impl BackupEngine {
    #[cfg(test)]
    pub async fn write_canary(backup_sources: &[String]) -> Result<CanaryToken, BackupError> {
        let token = new_canary(canary_dir(backup_sources).await?);
        let file = create_canary_file(&token.canary_path).await?;
        Self::fill_canary(file, token).await
    }

    /// Writes the token's content into the canary file just created for it,
    /// removing that file again if the write fails.
    pub(super) async fn fill_canary(
        mut file: impl AsyncWrite + Unpin,
        token: CanaryToken,
    ) -> Result<CanaryToken, BackupError> {
        let written = async {
            file.write_all(token.expected_content.as_bytes()).await?;
            file.flush().await
        }
        .await;
        if let Err(e) = written {
            remove_canary_file(&token.canary_path).await;
            return Err(e.into());
        }
        info!(path = %token.canary_path.display(), "canary file written");

        Ok(token)
    }

    /// Removes the file of `canary`.
    #[cfg(test)]
    pub async fn cleanup_canary(canary: &CanaryToken) {
        remove_canary_file(&canary.canary_path).await;
    }
}
