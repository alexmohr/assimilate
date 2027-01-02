// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Whether a file on the host can be trusted to say what the host's admin
//! wants: owned by root, writable by no one else, and reached without a
//! symbolic link, like the directory holding it. Anything the server or the
//! agent's own user can write is no defence against them. Unix only: there
//! is no policy file elsewhere.

use std::{
    io,
    path::{Path, PathBuf},
};

/// Who must own the files the agent trusts: root, or in tests the user
/// running them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrustedOwner {
    uid: u32,
}

impl TrustedOwner {
    /// Root, who alone may set the host's policy.
    pub const ROOT: Self = Self { uid: 0 };

    /// The user running this process: who the agent's own directories belong
    /// to, and in tests who makes the trusted files.
    #[cfg(any(target_os = "linux", test))]
    pub fn current() -> Self {
        Self {
            uid: nix::unistd::geteuid().as_raw(),
        }
    }
}

/// Why a file is not trusted.
#[derive(Debug, thiserror::Error)]
pub enum Untrusted {
    #[error("it is a symbolic link")]
    Symlink,
    #[error("it is not a regular file")]
    NotAFile,
    #[error("it is not a directory")]
    NotADirectory,
    #[error("it is owned by uid {actual}, not uid {expected}")]
    Owner { actual: u32, expected: u32 },
    #[error("it is writable by its group or by others (mode {mode:o})")]
    Writable { mode: u32 },
    #[error("it is not executable")]
    NotExecutable,
    #[error("it is larger than {limit} bytes")]
    TooLarge { limit: u64 },
    #[error("{0}")]
    Io(io::Error),
}

/// A file that is not trusted, and why.
#[derive(Debug, thiserror::Error)]
#[error("{}: {reason}", path.display())]
pub struct TrustError {
    pub path: PathBuf,
    pub reason: Untrusted,
}

impl TrustError {
    fn new(path: &Path, reason: Untrusted) -> Self {
        Self {
            path: path.to_owned(),
            reason,
        }
    }

    fn io(path: &Path, error: io::Error) -> Self {
        Self::new(path, io_reason(error))
    }

    /// Whether the file is not trusted only because there is none.
    #[cfg(target_os = "linux")]
    #[must_use]
    pub fn is_not_found(&self) -> bool {
        matches!(&self.reason, Untrusted::Io(error) if error.kind() == io::ErrorKind::NotFound)
    }
}

/// What a trusted path must be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Expect {
    File,
    Directory,
    Executable,
}

fn io_reason(error: io::Error) -> Untrusted {
    // O_NOFOLLOW reports a symbolic link as ELOOP.
    if error.raw_os_error() == Some(nix::libc::ELOOP) {
        Untrusted::Symlink
    } else {
        Untrusted::Io(error)
    }
}

/// Checks `meta`, read without following a link, against what a trusted
/// path must be.
pub fn check_metadata(
    meta: &std::fs::Metadata,
    expect: Expect,
    owner: TrustedOwner,
) -> Result<(), Untrusted> {
    use std::os::unix::fs::MetadataExt as _;

    let file_type = meta.file_type();
    if file_type.is_symlink() {
        return Err(Untrusted::Symlink);
    }
    match expect {
        Expect::File | Expect::Executable if !file_type.is_file() => {
            return Err(Untrusted::NotAFile);
        }
        Expect::Directory if !file_type.is_dir() => return Err(Untrusted::NotADirectory),
        Expect::File | Expect::Executable | Expect::Directory => {}
    }
    if meta.uid() != owner.uid {
        return Err(Untrusted::Owner {
            actual: meta.uid(),
            expected: owner.uid,
        });
    }
    let mode = meta.mode() & 0o7777;
    if mode & 0o022 != 0 {
        return Err(Untrusted::Writable { mode });
    }
    if expect == Expect::Executable && mode & 0o111 == 0 {
        return Err(Untrusted::NotExecutable);
    }
    Ok(())
}

/// Checks the path itself, without following it if it is a link.
pub async fn check_path(
    path: &Path,
    expect: Expect,
    owner: TrustedOwner,
) -> Result<(), TrustError> {
    let meta = tokio::fs::symlink_metadata(path)
        .await
        .map_err(|e| TrustError::io(path, e))?;
    check_metadata(&meta, expect, owner).map_err(|reason| TrustError::new(path, reason))
}

/// Reads a file the host's admin wrote: a regular file opened without
/// following a link, trusted like the directory it is in, of at most `limit`
/// bytes. `Ok(None)` when there is no such file.
pub async fn read_trusted(
    path: &Path,
    owner: TrustedOwner,
    limit: u64,
) -> Result<Option<Vec<u8>>, TrustError> {
    let file = match open_nofollow(path).await {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(TrustError::io(path, e)),
    };
    let meta = file.metadata().await.map_err(|e| TrustError::io(path, e))?;
    check_metadata(&meta, Expect::File, owner).map_err(|reason| TrustError::new(path, reason))?;
    let parent = path.parent().unwrap_or_else(|| Path::new("/"));
    check_path(parent, Expect::Directory, owner).await?;
    read_capped(file, limit)
        .await
        .map(Some)
        .map_err(|reason| TrustError::new(path, reason))
}

/// Opens `path` for reading, unless it is a symbolic link. Never waits for a
/// writer where a pipe is in the file's place.
pub(super) async fn open_nofollow(path: &Path) -> io::Result<tokio::fs::File> {
    tokio::fs::OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_CLOEXEC | nix::libc::O_NONBLOCK)
        .open(path)
        .await
}

/// Reads `file` to its end, failing once it holds more than `limit` bytes.
async fn read_capped(file: tokio::fs::File, limit: u64) -> Result<Vec<u8>, Untrusted> {
    use tokio::io::AsyncReadExt as _;

    let mut bytes = Vec::new();
    file.take(limit.saturating_add(1))
        .read_to_end(&mut bytes)
        .await
        .map_err(Untrusted::Io)?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > limit {
        return Err(Untrusted::TooLarge { limit });
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::files::{set_mode, trusted_file};

    #[tokio::test]
    async fn a_file_only_its_owner_can_write_is_read() {
        let (_dir, path) = trusted_file("policy.toml", "hooks = \"off\"\n").await;

        let read = read_trusted(&path, TrustedOwner::current(), 1024).await;

        assert_eq!(read.unwrap().unwrap(), b"hooks = \"off\"\n");
    }

    #[tokio::test]
    async fn a_missing_file_is_none() {
        let dir = tempfile::tempdir().unwrap();

        let read = read_trusted(&dir.path().join("nope"), TrustedOwner::current(), 1024).await;

        assert!(read.unwrap().is_none());
    }

    #[tokio::test]
    async fn a_group_writable_file_is_refused() {
        let (_dir, path) = trusted_file("policy.toml", "").await;
        set_mode(&path, 0o664).await;

        let read = read_trusted(&path, TrustedOwner::current(), 1024).await;

        assert!(matches!(
            read,
            Err(TrustError {
                reason: Untrusted::Writable { mode: 0o664 },
                ..
            })
        ));
    }

    #[tokio::test]
    async fn a_file_in_a_writable_directory_is_refused() {
        let (dir, path) = trusted_file("policy.toml", "").await;
        set_mode(dir.path(), 0o777).await;

        let read = read_trusted(&path, TrustedOwner::current(), 1024).await;

        assert!(
            matches!(
                &read,
                Err(TrustError { path, reason: Untrusted::Writable { .. } }) if path == dir.path()
            ),
            "{read:?}"
        );
    }

    #[tokio::test]
    async fn a_symbolic_link_is_refused() {
        let (dir, path) = trusted_file("real.toml", "").await;
        let link = dir.path().join("policy.toml");
        tokio::fs::symlink(&path, &link).await.unwrap();

        let read = read_trusted(&link, TrustedOwner::current(), 1024).await;

        assert!(
            matches!(
                read,
                Err(TrustError {
                    reason: Untrusted::Symlink,
                    ..
                })
            ),
            "{read:?}"
        );
    }

    #[tokio::test]
    async fn a_file_owned_by_someone_else_is_refused() {
        let (_dir, path) = trusted_file("policy.toml", "").await;
        let someone_else = TrustedOwner {
            uid: nix::unistd::geteuid().as_raw().wrapping_add(1),
        };

        let read = read_trusted(&path, someone_else, 1024).await;

        assert!(matches!(
            read,
            Err(TrustError {
                reason: Untrusted::Owner { .. },
                ..
            })
        ));
    }

    #[tokio::test]
    async fn a_file_over_the_limit_is_refused() {
        let (_dir, path) = trusted_file("policy.toml", "0123456789").await;

        let read = read_trusted(&path, TrustedOwner::current(), 9).await;

        assert!(matches!(
            read,
            Err(TrustError {
                reason: Untrusted::TooLarge { limit: 9 },
                ..
            })
        ));
    }

    #[tokio::test]
    async fn an_executable_must_have_an_execute_bit() {
        let (_dir, path) = trusted_file("hook", "#!/bin/sh\n").await;

        let plain = check_path(&path, Expect::Executable, TrustedOwner::current()).await;
        set_mode(&path, 0o755).await;
        let executable = check_path(&path, Expect::Executable, TrustedOwner::current()).await;

        assert!(matches!(
            plain,
            Err(TrustError {
                reason: Untrusted::NotExecutable,
                ..
            })
        ));
        assert!(executable.is_ok());
    }

    #[tokio::test]
    async fn a_directory_is_not_a_file() {
        let (dir, _path) = trusted_file("policy.toml", "").await;
        let meta = tokio::fs::symlink_metadata(dir.path()).await.unwrap();

        assert!(matches!(
            check_metadata(&meta, Expect::File, TrustedOwner::current()),
            Err(Untrusted::NotAFile)
        ));
        assert!(matches!(
            check_metadata(&meta, Expect::Executable, TrustedOwner::current()),
            Err(Untrusted::NotAFile)
        ));
    }
}
