// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use std::fs::{File, TryLockError};

use crate::paths::DesktopPaths;

/// Why the app may not use its data folder.
#[derive(Debug, thiserror::Error)]
pub enum InstanceError {
    /// Another copy of the app uses the folder.
    #[error(
        "Assimilate is already running. Open its window from the tray icon, or quit it there first"
    )]
    AlreadyRunning,
    /// The lock file couldn't be created or locked.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

impl From<TryLockError> for InstanceError {
    fn from(error: TryLockError) -> Self {
        match error {
            TryLockError::WouldBlock => Self::AlreadyRunning,
            TryLockError::Error(e) => Self::Io(e),
        }
    }
}

/// The right to use the data folder, for as long as this value lives. The
/// system gives it back if the app dies.
///
/// `PostgreSQL` guards its data by process id and shared memory. Neither works
/// between two Flatpak sandboxes or containers, which each have their own, so
/// two copies of the app would run two databases on the same files. A file
/// lock works across them.
#[derive(Debug)]
pub struct InstanceLock {
    _file: File,
}

impl InstanceLock {
    /// Claims the data folder, creating it if it's missing.
    ///
    /// # Errors
    ///
    /// Fails if another copy of the app has it, or if the lock file can't be
    /// used.
    pub async fn acquire(paths: &DesktopPaths) -> Result<Self, InstanceError> {
        tokio::fs::create_dir_all(paths.root()).await?;
        let mut options = tokio::fs::OpenOptions::new();
        options.write(true).create(true).truncate(false);
        let file = options
            .open(paths.instance_lock_file())
            .await?
            .into_std()
            .await;
        file.try_lock()?;
        Ok(Self { _file: file })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn only_one_copy_at_a_time_uses_the_data_folder() {
        let root = tempfile::tempdir().unwrap();
        let paths = DesktopPaths::at(root.path().join("data"));

        let first = InstanceLock::acquire(&paths).await.unwrap();
        let second = InstanceLock::acquire(&paths).await;
        assert!(
            matches!(second, Err(InstanceError::AlreadyRunning)),
            "{second:?}"
        );

        drop(first);
        InstanceLock::acquire(&paths).await.unwrap();
    }

    #[test]
    fn a_lock_that_fails_is_not_another_copy() {
        let error = TryLockError::Error(std::io::Error::other("no locks here"));

        let error = InstanceError::from(error);

        assert_eq!(error.to_string(), "io error: no locks here");
    }
}
