// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Files with the owner and mode a test needs, for the checks of what the
//! agent trusts on its host.

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
#[cfg(unix)]
use std::path::PathBuf;

#[cfg(unix)]
pub async fn set_mode(path: &Path, mode: u32) {
    tokio::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
        .await
        .unwrap();
}

#[cfg(unix)]
pub async fn mode(path: &Path) -> u32 {
    tokio::fs::symlink_metadata(path)
        .await
        .unwrap()
        .permissions()
        .mode()
        & 0o7777
}

#[cfg(unix)]
/// Writes `contents` to `path` with `mode`.
pub async fn write(path: &Path, contents: impl AsRef<[u8]>, mode: u32) {
    tokio::fs::write(path, contents).await.unwrap();
    set_mode(path, mode).await;
}

#[cfg(unix)]
/// A temporary directory only its owner, the test, can write.
pub async fn trusted_dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    set_mode(dir.path(), 0o755).await;
    dir
}

#[cfg(unix)]
/// A trusted directory holding `name` with `contents`, also only its owner
/// can write.
pub async fn trusted_file(name: &str, contents: &str) -> (tempfile::TempDir, PathBuf) {
    let dir = trusted_dir().await;
    let path = dir.path().join(name);
    write(&path, contents, 0o644).await;
    (dir, path)
}

/// Whether `path` exists. Only the Linux updater's tests ask.
#[cfg(target_os = "linux")]
pub async fn exists(path: &Path) -> bool {
    tokio::fs::try_exists(path).await.unwrap()
}

/// How many entries `dir` holds.
pub async fn count(dir: &Path) -> usize {
    let mut entries = tokio::fs::read_dir(dir).await.unwrap();
    let mut count: usize = 0;
    while entries.next_entry().await.unwrap().is_some() {
        count = count.saturating_add(1);
    }
    count
}
