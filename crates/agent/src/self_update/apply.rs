// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! `assimilate-agent apply-update`: the host's updater, run as root by
//! `assimilate-agent-update.service` once the agent has staged a build.
//!
//! The running binary is the old, root-owned build, so it is the one trusted
//! to decide: the staged files sit in a directory the agent's user can
//! write, and are read once, without following links, into memory, where
//! the signature is checked against the release key and the build against
//! this binary's own identity. Only those bytes are installed.
//!
//! Synchronous: it runs before, and instead of, the agent's async runtime.
//! Every file is reached relative to a directory opened without following a
//! link, so the agent's user cannot redirect a write as root elsewhere.

use std::{
    ffi::OsStr,
    io::{Read as _, Write as _},
    os::fd::OwnedFd,
    path::{Path, PathBuf},
};

use nix::{
    errno::Errno,
    fcntl::{OFlag, open, openat, renameat},
    sys::stat::{Mode, fchmod},
    unistd::{UnlinkatFlags, unlinkat},
};

use super::{
    LAST_ERROR, MAX_BUILD_BYTES, MAX_SIGNATURE_BYTES, ReleaseKey, STAGED_BUILD, STAGED_SIGNATURE,
    UPDATE_REQUEST,
    signature::{self, BuildIdentity, Refusal},
};

/// The most of a failure's reason the updater records, in bytes.
const MAX_ERROR_BYTES: usize = 1024;

/// Why the updater did not install a build.
#[derive(Debug, thiserror::Error)]
pub enum ApplyError {
    #[error("{what}: {source}")]
    Io { what: String, source: Errno },
    #[error("{what}: {source}")]
    File {
        what: String,
        source: std::io::Error,
    },
    #[error("{} is not a regular file", .0.display())]
    NotAFile(PathBuf),
    #[error("{} is larger than {limit} bytes", path.display())]
    TooLarge { path: PathBuf, limit: u64 },
    #[error("refusing the staged build: {0}")]
    Refused(#[from] Refusal),
    #[error("the agent binary {} has no parent directory or name", .0.display())]
    BadExecutable(PathBuf),
}

fn io(what: impl std::fmt::Display) -> impl FnOnce(Errno) -> ApplyError {
    move |source| ApplyError::Io {
        what: what.to_string(),
        source,
    }
}

fn file_io(what: String) -> impl FnOnce(std::io::Error) -> ApplyError {
    move |source| ApplyError::File { what, source }
}

/// What the updater installs, and with what.
pub struct Installer<'a> {
    /// Where the agent staged the build.
    pub update_dir: &'a Path,
    /// The binary to replace: the one running.
    pub executable: &'a Path,
    pub key: &'a ReleaseKey,
    pub running: &'a BuildIdentity,
}

impl Installer<'_> {
    /// Installs the staged build in place of the executable, keeping the old
    /// one as `<executable>.previous`, and clears the staged files. Returns
    /// the installed build.
    pub fn install(&self) -> Result<BuildIdentity, ApplyError> {
        let staged = open_dir(self.update_dir)?;
        let build = read_staged(&staged, self.update_dir, STAGED_BUILD, MAX_BUILD_BYTES)?;
        let signature = read_staged(
            &staged,
            self.update_dir,
            STAGED_SIGNATURE,
            MAX_SIGNATURE_BYTES,
        )?;
        let signed = signature::verify(self.key, &build, &signature)?;
        signature::accept(&signed, self.running, None)?;

        let (bin_dir_path, name) = self
            .executable
            .parent()
            .zip(self.executable.file_name())
            .ok_or_else(|| ApplyError::BadExecutable(self.executable.to_owned()))?;
        let bin_dir = open_dir(bin_dir_path)?;
        let sibling = |suffix: &str| {
            let mut sibling = name.to_owned();
            sibling.push(suffix);
            sibling
        };
        let (new, previous) = (sibling(".new"), sibling(".previous"));

        write_new(&bin_dir, &new, &build)?;
        let current = read_at(&bin_dir, bin_dir_path, name, MAX_BUILD_BYTES)?;
        write_new(&bin_dir, &previous, &current)?;
        renameat(&bin_dir, new.as_os_str(), &bin_dir, name)
            .map_err(io(format!("installing {}", self.executable.display())))?;
        nix::unistd::fsync(&bin_dir).map_err(io("syncing the agent's directory"))?;

        [STAGED_BUILD, STAGED_SIGNATURE, UPDATE_REQUEST, LAST_ERROR]
            .into_iter()
            .try_for_each(|name| remove(&staged, OsStr::new(name)))?;
        Ok(signed)
    }
}

/// Records why the update failed for the agent and the admin to read, and
/// removes the request so the path unit does not start the updater again.
/// Best effort: the updater is failing already.
pub fn record_failure(update_dir: &Path, error: &impl std::fmt::Display) {
    let Ok(dir) = open_dir(update_dir) else {
        return;
    };
    let mut message = error.to_string();
    let mut end = MAX_ERROR_BYTES.min(message.len());
    while !message.is_char_boundary(end) {
        end = end.saturating_sub(1);
    }
    message.truncate(end);
    message.push('\n');
    let recorded = remove(&dir, OsStr::new(LAST_ERROR))
        .and_then(|()| write_new(&dir, OsStr::new(LAST_ERROR), message.as_bytes()));
    if let Err(e) = recorded {
        tracing::warn!("could not record the update failure: {e}");
    }
    if let Err(e) = remove(&dir, OsStr::new(UPDATE_REQUEST)) {
        tracing::warn!("could not remove the update request: {e}");
    }
}

fn open_dir(path: &Path) -> Result<OwnedFd, ApplyError> {
    open(
        path,
        OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC,
        Mode::empty(),
    )
    .map_err(io(format!("opening {}", path.display())))
}

fn read_staged(
    dir: &OwnedFd,
    dir_path: &Path,
    name: &str,
    limit: u64,
) -> Result<Vec<u8>, ApplyError> {
    read_at(dir, dir_path, OsStr::new(name), limit)
}

/// Reads the regular file `name` in `dir`, without following a link, of at
/// most `limit` bytes.
fn read_at(
    dir: &OwnedFd,
    dir_path: &Path,
    name: &OsStr,
    limit: u64,
) -> Result<Vec<u8>, ApplyError> {
    let path = dir_path.join(name);
    let fd = openat(
        dir,
        name,
        OFlag::O_RDONLY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC | OFlag::O_NONBLOCK,
        Mode::empty(),
    )
    .map_err(io(format!("opening {}", path.display())))?;
    let stat = nix::sys::stat::fstat(&fd).map_err(io(format!("reading {}", path.display())))?;
    if nix::sys::stat::SFlag::from_bits_truncate(stat.st_mode) & nix::sys::stat::SFlag::S_IFMT
        != nix::sys::stat::SFlag::S_IFREG
    {
        return Err(ApplyError::NotAFile(path));
    }
    let mut bytes = Vec::new();
    std::fs::File::from(fd)
        .take(limit.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(file_io(format!("reading {}", path.display())))?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > limit {
        return Err(ApplyError::TooLarge { path, limit });
    }
    Ok(bytes)
}

/// Removes `name` from `dir` if it is there. Never follows a link.
fn remove(dir: &OwnedFd, name: &OsStr) -> Result<(), ApplyError> {
    match unlinkat(dir, name, UnlinkatFlags::NoRemoveDir) {
        Ok(()) | Err(Errno::ENOENT) => Ok(()),
        Err(e) => Err(io(format!("removing {}", name.display()))(e)),
    }
}

/// Writes `bytes` to a new file `name` in `dir`, executable and readable by
/// all, and flushed to disk. Whatever was there before is removed first, and
/// the file is created exclusively, so a link planted in its place is never
/// written through.
fn write_new(dir: &OwnedFd, name: &OsStr, bytes: &[u8]) -> Result<(), ApplyError> {
    let what = || format!("writing {}", name.display());
    remove(dir, name)?;
    let fd = openat(
        dir,
        name,
        OFlag::O_WRONLY | OFlag::O_CREAT | OFlag::O_EXCL | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC,
        Mode::from_bits_truncate(0o755),
    )
    .map_err(io(what()))?;
    fchmod(&fd, Mode::from_bits_truncate(0o755)).map_err(io(what()))?;
    let mut file = std::fs::File::from(fd);
    file.write_all(bytes)
        .and_then(|()| file.sync_all())
        .map_err(file_io(what()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        self_update::signature::tests::{BUILD, X86_64, key, older_x86_64},
        tests::files::{count, exists, mode},
    };

    struct Setup {
        _dir: tempfile::TempDir,
        update_dir: PathBuf,
        executable: PathBuf,
    }

    async fn setup(signature: &str) -> Setup {
        let dir = tempfile::tempdir().unwrap();
        let update_dir = dir.path().join("update");
        let bin = dir.path().join("bin");
        tokio::fs::create_dir(&update_dir).await.unwrap();
        tokio::fs::create_dir(&bin).await.unwrap();
        let write = |name: &str, contents: &[u8]| {
            tokio::fs::write(update_dir.join(name), contents.to_vec())
        };
        write(STAGED_BUILD, BUILD).await.unwrap();
        write(STAGED_SIGNATURE, signature.as_bytes()).await.unwrap();
        write(UPDATE_REQUEST, b"0.9.4").await.unwrap();
        let executable = bin.join("assimilate-agent");
        tokio::fs::write(&executable, "old build").await.unwrap();
        Setup {
            _dir: dir,
            update_dir,
            executable,
        }
    }

    fn installer<'a>(
        setup: &'a Setup,
        key: &'a ReleaseKey,
        running: &'a BuildIdentity,
    ) -> Installer<'a> {
        Installer {
            update_dir: &setup.update_dir,
            executable: &setup.executable,
            key,
            running,
        }
    }

    async fn read(path: &Path) -> Vec<u8> {
        tokio::fs::read(path).await.unwrap()
    }

    #[tokio::test]
    async fn a_signed_newer_build_replaces_the_binary() {
        let setup = setup(X86_64).await;
        let (key, running) = (key(), older_x86_64());

        let installed = installer(&setup, &key, &running).install().unwrap();

        assert_eq!(installed.version, "0.9.4");
        assert_eq!(read(&setup.executable).await, BUILD);
        assert_eq!(mode(&setup.executable).await, 0o755);
        let previous = setup.executable.with_file_name("assimilate-agent.previous");
        assert_eq!(read(&previous).await, b"old build");
        assert_eq!(count(&setup.update_dir).await, 0);
    }

    #[tokio::test]
    async fn a_forged_build_leaves_the_binary_alone_and_says_why() {
        let setup = setup(&X86_64.replace("commit=1234", "commit=9999")).await;
        let (key, running) = (key(), older_x86_64());

        let error = installer(&setup, &key, &running).install().unwrap_err();
        record_failure(&setup.update_dir, &error);

        assert!(matches!(
            error,
            ApplyError::Refused(Refusal::BadSignature(_))
        ));
        assert_eq!(read(&setup.executable).await, b"old build");
        assert!(!exists(&setup.update_dir.join(UPDATE_REQUEST)).await);
        let recorded = read(&setup.update_dir.join(LAST_ERROR)).await;
        let recorded = String::from_utf8(recorded).unwrap();
        assert!(recorded.contains("signature"), "{recorded}");
    }

    #[tokio::test]
    async fn a_build_that_is_not_newer_is_refused() {
        let setup = setup(X86_64).await;
        let key = key();
        let running = BuildIdentity {
            commit: Some(1234),
            ..older_x86_64()
        };

        let error = installer(&setup, &key, &running).install().unwrap_err();

        assert!(matches!(
            error,
            ApplyError::Refused(Refusal::NotNewer { .. })
        ));
        assert_eq!(read(&setup.executable).await, b"old build");
    }

    #[tokio::test]
    async fn a_staged_link_is_not_followed() {
        let setup = setup(X86_64).await;
        let elsewhere = setup.update_dir.with_file_name("elsewhere");
        tokio::fs::write(&elsewhere, BUILD).await.unwrap();
        let staged = setup.update_dir.join(STAGED_BUILD);
        tokio::fs::remove_file(&staged).await.unwrap();
        tokio::fs::symlink(&elsewhere, &staged).await.unwrap();
        let (key, running) = (key(), older_x86_64());

        let error = installer(&setup, &key, &running).install().unwrap_err();

        assert!(
            matches!(
                error,
                ApplyError::Io {
                    source: Errno::ELOOP,
                    ..
                }
            ),
            "{error}"
        );
    }

    #[tokio::test]
    async fn a_planted_error_file_link_is_replaced_not_followed() {
        let setup = setup(X86_64).await;
        let target = setup.update_dir.with_file_name("target");
        tokio::fs::write(&target, "keep").await.unwrap();
        tokio::fs::symlink(&target, setup.update_dir.join(LAST_ERROR))
            .await
            .unwrap();

        record_failure(
            &setup.update_dir,
            &ApplyError::BadExecutable(PathBuf::from("/")),
        );

        assert_eq!(read(&target).await, b"keep");
        let recorded = read(&setup.update_dir.join(LAST_ERROR)).await;
        assert!(
            String::from_utf8(recorded)
                .unwrap()
                .contains("no parent directory")
        );
    }

    #[tokio::test]
    async fn a_long_failure_is_cut_to_a_kibibyte() {
        let setup = setup(X86_64).await;

        record_failure(
            &setup.update_dir,
            &ApplyError::NotAFile(PathBuf::from("\u{e9}".repeat(2000))),
        );

        let recorded = read(&setup.update_dir.join(LAST_ERROR)).await;
        assert!(recorded.len() <= MAX_ERROR_BYTES.saturating_add(1));
        assert!(String::from_utf8(recorded).is_ok());
    }

    #[tokio::test]
    async fn a_build_without_its_signature_is_not_installed() {
        let setup = setup(X86_64).await;
        tokio::fs::remove_file(setup.update_dir.join(STAGED_SIGNATURE))
            .await
            .unwrap();
        let (key, running) = (key(), older_x86_64());

        let error = installer(&setup, &key, &running).install().unwrap_err();

        assert!(
            matches!(
                &error,
                ApplyError::Io {
                    source: Errno::ENOENT,
                    what,
                } if what.contains(STAGED_SIGNATURE)
            ),
            "{error}"
        );
        assert_eq!(read(&setup.executable).await, b"old build");
    }

    #[tokio::test]
    async fn a_staged_directory_is_not_a_build() {
        let setup = setup(X86_64).await;
        let staged = setup.update_dir.join(STAGED_BUILD);
        tokio::fs::remove_file(&staged).await.unwrap();
        tokio::fs::create_dir(&staged).await.unwrap();
        let (key, running) = (key(), older_x86_64());

        let error = installer(&setup, &key, &running).install().unwrap_err();

        assert!(
            matches!(&error, ApplyError::NotAFile(path) if *path == staged),
            "{error}"
        );
    }

    #[tokio::test]
    async fn a_file_over_the_limit_is_too_large() {
        let setup = setup(X86_64).await;
        let dir = open_dir(&setup.update_dir).unwrap();

        let error = read_at(&dir, &setup.update_dir, OsStr::new(STAGED_BUILD), 2).unwrap_err();

        assert!(
            matches!(error, ApplyError::TooLarge { limit: 2, .. }),
            "{error}"
        );
    }

    /// Reading the start of a process's own memory fails: nothing is mapped
    /// at address zero.
    #[test]
    fn a_file_that_cannot_be_read_says_which() {
        let proc_dir = PathBuf::from(format!("/proc/{}", std::process::id()));
        let dir = open_dir(&proc_dir).unwrap();

        let error = read_at(&dir, &proc_dir, OsStr::new("mem"), 16).unwrap_err();

        assert!(
            matches!(&error, ApplyError::File { what, .. } if what.ends_with("/mem")),
            "{error}"
        );
    }

    #[tokio::test]
    async fn a_failure_without_its_directory_is_not_recorded() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("update");

        record_failure(&missing, &ApplyError::BadExecutable(PathBuf::from("/")));

        assert!(!exists(&missing).await);
    }

    #[tokio::test]
    async fn a_failure_that_cannot_be_recorded_is_logged() {
        let setup = setup(X86_64).await;
        // Directories where the files go cannot be removed as files.
        tokio::fs::create_dir(setup.update_dir.join(LAST_ERROR))
            .await
            .unwrap();
        tokio::fs::remove_file(setup.update_dir.join(UPDATE_REQUEST))
            .await
            .unwrap();
        tokio::fs::create_dir(setup.update_dir.join(UPDATE_REQUEST))
            .await
            .unwrap();

        let ((), logs) = crate::tests::logs::logs_while(async {
            record_failure(
                &setup.update_dir,
                &ApplyError::BadExecutable(PathBuf::from("/")),
            );
        })
        .await;

        assert!(
            logs.contains("could not record the update failure"),
            "{logs}"
        );
        assert!(
            logs.contains("could not remove the update request"),
            "{logs}"
        );
    }

    #[tokio::test]
    async fn a_failure_is_cut_on_a_character_boundary() {
        let setup = setup(X86_64).await;
        // One byte ahead of the two-byte characters, so the cut at a
        // kibibyte falls inside one.
        let path = format!("a{}", "\u{e9}".repeat(2000));

        record_failure(
            &setup.update_dir,
            &ApplyError::NotAFile(PathBuf::from(path)),
        );

        let recorded = read(&setup.update_dir.join(LAST_ERROR)).await;
        let recorded = String::from_utf8(recorded).unwrap();
        assert_eq!(recorded.len(), MAX_ERROR_BYTES);
        assert!(recorded.ends_with("\u{e9}\n"), "{recorded}");
    }
}
