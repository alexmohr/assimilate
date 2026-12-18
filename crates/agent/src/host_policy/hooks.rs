// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Which hook commands a host runs, and for a host that runs only its own
//! scripts, finding the script a hook names.

#[cfg(unix)]
use std::path::{Path, PathBuf};

use shared::host_policy::HookPolicy;
#[cfg(unix)]
use shared::host_policy::{HOOKS_DIR, MAX_REPORTED_HOOK_SCRIPTS, is_hook_script_name};

#[cfg(unix)]
use super::trust::{Expect, TrustError, TrustedOwner, Untrusted, check_metadata, check_path};

/// How the backup engine runs a hook command.
#[derive(Debug, Clone, Default)]
pub enum HookRules {
    /// Through the shell, as the server sent it.
    #[default]
    Any,
    /// Only scripts in the host's hook directory, by name, with no shell.
    #[cfg(unix)]
    Local(LocalHooks),
    /// Not at all.
    Off,
}

impl HookRules {
    pub fn new(policy: HookPolicy) -> Self {
        match policy {
            HookPolicy::Any => Self::Any,
            #[cfg(unix)]
            HookPolicy::Local => Self::Local(LocalHooks::default()),
            // There is no telling who owns a script elsewhere, so none runs.
            #[cfg(not(unix))]
            HookPolicy::Local => Self::Off,
            HookPolicy::Off => Self::Off,
        }
    }
}

/// The host's hook directory and who must own the scripts in it.
#[cfg(unix)]
#[derive(Debug, Clone)]
pub struct LocalHooks {
    dir: PathBuf,
    owner: TrustedOwner,
}

#[cfg(unix)]
impl Default for LocalHooks {
    fn default() -> Self {
        Self {
            dir: PathBuf::from(HOOKS_DIR),
            owner: TrustedOwner::ROOT,
        }
    }
}

/// Why a hook does not name a script the host runs.
#[cfg(unix)]
#[derive(Debug, thiserror::Error)]
pub enum HookRefusal {
    #[error(
        "it is not the name of a script in {dir}: one name of letters, digits, '.', '_' and '-', \
         not starting with '.'",
        dir = .0.display()
    )]
    BadName(PathBuf),
    #[error("there is no script {} on this host", .0.display())]
    Missing(PathBuf),
    #[error("{0}")]
    Untrusted(TrustError),
}

#[cfg(unix)]
impl LocalHooks {
    /// Scripts in `dir` owned by `owner`, for tests.
    #[cfg(test)]
    pub fn in_dir(dir: PathBuf, owner: TrustedOwner) -> Self {
        Self { dir, owner }
    }

    /// The script `command` names: a root-owned executable in the hook
    /// directory that no one else can write, in a directory no one else can
    /// write, reached without a link.
    pub async fn resolve(&self, command: &str) -> Result<PathBuf, HookRefusal> {
        let name = command.trim();
        if !is_hook_script_name(name) {
            return Err(HookRefusal::BadName(self.dir.clone()));
        }
        check_path(&self.dir, Expect::Directory, self.owner)
            .await
            .map_err(HookRefusal::Untrusted)?;
        let path = self.dir.join(name);
        match check_path(&path, Expect::Executable, self.owner).await {
            Ok(()) => Ok(path),
            Err(TrustError {
                reason: Untrusted::Io(e),
                ..
            }) if e.kind() == std::io::ErrorKind::NotFound => Err(HookRefusal::Missing(path)),
            Err(e) => Err(HookRefusal::Untrusted(e)),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The scripts the host would run, by name and sorted, at most
    /// [`MAX_REPORTED_HOOK_SCRIPTS`]. Empty when the directory is missing or
    /// not trusted.
    pub async fn list(&self) -> Vec<String> {
        if let Err(e) = check_path(&self.dir, Expect::Directory, self.owner).await {
            tracing::warn!("not listing local hook scripts: {e}");
            return Vec::new();
        }
        let Ok(mut entries) = tokio::fs::read_dir(&self.dir).await else {
            return Vec::new();
        };
        let mut names = Vec::new();
        while let Ok(Some(entry)) = entries.next_entry().await {
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if !is_hook_script_name(&name) {
                continue;
            }
            // `DirEntry::metadata` does not follow a link.
            let trusted = entry
                .metadata()
                .await
                .is_ok_and(|meta| check_metadata(&meta, Expect::Executable, self.owner).is_ok());
            if trusted {
                names.push(name);
            }
        }
        names.sort();
        names.truncate(MAX_REPORTED_HOOK_SCRIPTS);
        names
    }
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;
    use crate::tests::files::{set_mode, trusted_dir, write};

    async fn hooks_with(scripts: &[(&str, u32)]) -> (tempfile::TempDir, LocalHooks) {
        let dir = trusted_dir().await;
        for (name, mode) in scripts {
            write(&dir.path().join(name), "#!/bin/sh\necho hi\n", *mode).await;
        }
        let hooks = LocalHooks::in_dir(dir.path().to_owned(), TrustedOwner::current());
        (dir, hooks)
    }

    #[tokio::test]
    async fn a_trusted_script_resolves_to_its_path() {
        let (dir, hooks) = hooks_with(&[("pre-backup.sh", 0o755)]).await;

        let path = hooks.resolve("  pre-backup.sh\n").await.unwrap();

        assert_eq!(path, dir.path().join("pre-backup.sh"));
    }

    #[tokio::test]
    async fn a_command_line_is_not_a_script_name() {
        let (_dir, hooks) = hooks_with(&[("pre-backup.sh", 0o755)]).await;

        for command in [
            "pre-backup.sh --now",
            "../pre-backup.sh",
            ".hidden",
            "rm -rf /",
        ] {
            assert!(
                matches!(hooks.resolve(command).await, Err(HookRefusal::BadName(_))),
                "{command}"
            );
        }
    }

    #[tokio::test]
    async fn a_missing_script_is_named() {
        let (_dir, hooks) = hooks_with(&[]).await;

        let refusal = hooks.resolve("dump-db").await.unwrap_err();

        assert!(matches!(refusal, HookRefusal::Missing(_)));
        assert!(refusal.to_string().contains("dump-db"), "{refusal}");
    }

    #[tokio::test]
    async fn a_script_others_can_write_is_refused() {
        let (_dir, hooks) = hooks_with(&[("pre", 0o757)]).await;

        let refusal = hooks.resolve("pre").await.unwrap_err();

        assert!(matches!(
            refusal,
            HookRefusal::Untrusted(TrustError {
                reason: Untrusted::Writable { .. },
                ..
            })
        ));
    }

    #[tokio::test]
    async fn a_script_in_a_writable_directory_is_refused() {
        let (dir, hooks) = hooks_with(&[("pre", 0o755)]).await;
        set_mode(dir.path(), 0o777).await;

        assert!(matches!(
            hooks.resolve("pre").await,
            Err(HookRefusal::Untrusted(_))
        ));
        assert_eq!(hooks.list().await, Vec::<String>::new());
    }

    #[tokio::test]
    async fn a_linked_script_is_refused() {
        let (dir, hooks) = hooks_with(&[("real", 0o755)]).await;
        tokio::fs::symlink(dir.path().join("real"), dir.path().join("pre"))
            .await
            .unwrap();

        assert!(matches!(
            hooks.resolve("pre").await,
            Err(HookRefusal::Untrusted(TrustError {
                reason: Untrusted::Symlink,
                ..
            }))
        ));
    }

    #[tokio::test]
    async fn only_trusted_scripts_are_listed() {
        let (dir, hooks) = hooks_with(&[
            ("b-post", 0o755),
            ("a-pre", 0o700),
            ("not-executable", 0o644),
            ("writable", 0o775),
            (".hidden", 0o755),
        ])
        .await;
        tokio::fs::symlink(dir.path().join("a-pre"), dir.path().join("link"))
            .await
            .unwrap();

        assert_eq!(hooks.list().await, vec!["a-pre", "b-post"]);
    }

    /// A directory the agent's user may not read lists nothing. Root reads
    /// it anyway, and sees the script.
    #[tokio::test]
    async fn an_unreadable_directory_lists_nothing() {
        let (dir, hooks) = hooks_with(&[("pre", 0o755)]).await;
        set_mode(dir.path(), 0o311).await;

        let listed = hooks.list().await;

        set_mode(dir.path(), 0o755).await;
        if nix::unistd::geteuid().is_root() {
            assert_eq!(listed, vec!["pre"]);
        } else {
            assert_eq!(listed, Vec::<String>::new());
        }
    }

    /// A name that is not UTF-8 cannot be a hook's, so it is never listed.
    /// Only Linux lets a file have one.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_name_that_is_not_text_is_not_listed() {
        use std::os::unix::ffi::OsStrExt as _;

        let (dir, hooks) = hooks_with(&[("pre", 0o755)]).await;
        let name = std::ffi::OsStr::from_bytes(b"pre-\xff");
        write(&dir.path().join(name), "#!/bin/sh\n", 0o755).await;

        assert_eq!(hooks.list().await, vec!["pre"]);
    }
}
