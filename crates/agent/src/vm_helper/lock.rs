// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! A lock file the helper holds while a snapshot is taken or read, so the
//! host's updater does not restart the agent in the middle of one.

use std::{fs::File, io, path::Path};

/// The file the helper holds locked. Beside its socket, in a folder only
/// root can write.
pub const VM_LOCK_FILE: &str = "/run/assimilate/vm.lock";

/// The lock, held until this process ends.
#[derive(Debug)]
pub struct SnapshotLock {
    _file: File,
}

impl SnapshotLock {
    /// Takes the lock at `path`, creating the file if need be.
    pub async fn take(path: &Path) -> io::Result<Self> {
        let file = open(path, true).await?;
        file.try_lock()?;
        Ok(Self { _file: file })
    }

    /// Whether some process holds the lock at `path`. A host without a
    /// helper has no such file.
    pub async fn is_held(path: &Path) -> io::Result<bool> {
        let file = match open(path, false).await {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e),
        };
        is_locked(&file)
    }
}

/// Whether some other process holds `file` locked.
fn is_locked(file: &File) -> io::Result<bool> {
    match file.try_lock_shared() {
        Ok(()) => Ok(false),
        Err(std::fs::TryLockError::WouldBlock) => Ok(true),
        Err(std::fs::TryLockError::Error(e)) => Err(e),
    }
}

async fn open(path: &Path, create: bool) -> io::Result<File> {
    let file = tokio::fs::OpenOptions::new()
        .read(true)
        .write(create)
        .create(create)
        .mode(0o600)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_CLOEXEC)
        .open(path)
        .await?;
    Ok(file.into_std().await)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_lock_is_seen_for_as_long_as_it_is_held() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vm.lock");
        assert!(!SnapshotLock::is_held(&path).await.unwrap());

        let held = SnapshotLock::take(&path).await.unwrap();
        assert!(SnapshotLock::is_held(&path).await.unwrap());
        assert!(SnapshotLock::take(&path).await.is_err());

        drop(held);
        assert!(!SnapshotLock::is_held(&path).await.unwrap());
    }

    #[tokio::test]
    async fn a_link_in_place_of_the_lock_is_not_followed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vm.lock");
        tokio::fs::symlink("/etc/hostname", &path).await.unwrap();

        assert!(SnapshotLock::take(&path).await.is_err());
        assert!(SnapshotLock::is_held(&path).await.is_err());
    }

    #[tokio::test]
    async fn a_file_that_cannot_be_locked_is_an_error() {
        // A file opened only by its path takes no locks.
        let file = tokio::fs::OpenOptions::new()
            .read(true)
            .custom_flags(nix::libc::O_PATH)
            .open("/")
            .await
            .unwrap()
            .into_std()
            .await;
        assert!(is_locked(&file).is_err());
    }
}
