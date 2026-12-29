// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! `assimilate-agent apply-update`: what the updater checks before it
//! installs anything, and what it leaves behind when it does not.

use std::{
    path::{Path, PathBuf},
    process::ExitCode,
};

use shared::host_policy::{POLICY_FILE, RELEASE_KEY_FILE, UpdatePolicy};

use super::{
    ReleaseKeyError, UPDATE_DIR,
    apply::{ApplyError, Installer, record_failure},
    load_release_key,
    signature::BuildIdentity,
};
use crate::{
    host_policy::{PolicyLoadError, TrustedOwner, load_from},
    vm_helper::{SnapshotLock, VM_LOCK_FILE},
};

/// Why the updater did not install the staged build.
#[derive(Debug, thiserror::Error)]
enum UpdaterError {
    #[error("the updater must run as root")]
    NotRoot,
    #[error(transparent)]
    Policy(#[from] PolicyLoadError),
    #[error(
        "this host's policy ({}) turns updates from the server off",
        shared::host_policy::POLICY_FILE
    )]
    UpdatesOff,
    #[error(transparent)]
    Key(#[from] ReleaseKeyError),
    #[error("there is no release key to check the build against")]
    NoKey,
    #[error("cannot tell which binary to replace: {0}")]
    Executable(std::io::Error),
    #[error(
        "a virtual machine snapshot is running on this host, or a backup is still reading one; \
         update again once it has finished"
    )]
    SnapshotRunning,
    #[error("could not tell whether a virtual machine snapshot is running: {0}")]
    SnapshotLock(std::io::Error),
    #[error(transparent)]
    Apply(#[from] ApplyError),
}

/// What the updater reads and replaces: the host's own files, or in tests
/// a temporary directory's.
pub(crate) struct Updater<'a> {
    update_dir: &'a Path,
    policy_file: &'a Path,
    release_key_file: &'a Path,
    /// Held locked by the virtual machine helper while it has work: the
    /// restart that follows an update would interrupt it.
    vm_lock: &'a Path,
    /// Who must own the policy and the release key.
    owner: TrustedOwner,
    /// Whether the updater runs as root.
    root: bool,
    /// The binary to replace, asked for only once the build may be installed.
    executable: &'a dyn Fn() -> std::io::Result<PathBuf>,
    /// The build running now, which the staged one must be newer than.
    running: BuildIdentity,
}

impl Updater<'static> {
    /// The updater for this host: its own files, held to root's ownership,
    /// replacing the binary that runs.
    pub(crate) fn of_this_host() -> Self {
        Self {
            update_dir: Path::new(UPDATE_DIR),
            policy_file: Path::new(POLICY_FILE),
            release_key_file: Path::new(RELEASE_KEY_FILE),
            vm_lock: Path::new(VM_LOCK_FILE),
            owner: TrustedOwner::ROOT,
            root: nix::unistd::geteuid().is_root(),
            executable: &std::env::current_exe,
            running: BuildIdentity::running(),
        }
    }
}

impl Updater<'_> {
    /// Installs the staged build, or records why not. A failure exits
    /// non-zero, so the unit's restart of the agent does not run.
    pub(crate) fn run(&self, runtime: &tokio::runtime::Runtime) -> ExitCode {
        match self.check_and_install(runtime) {
            Ok(build) => {
                tracing::info!(version = %build.version, "installed a new agent build");
                ExitCode::SUCCESS
            }
            Err(e) => {
                tracing::error!("the agent was not updated: {e}");
                record_failure(self.update_dir, &e);
                ExitCode::FAILURE
            }
        }
    }

    fn check_and_install(
        &self,
        runtime: &tokio::runtime::Runtime,
    ) -> Result<BuildIdentity, UpdaterError> {
        if !self.root {
            return Err(UpdaterError::NotRoot);
        }
        let (limits, key) = runtime.block_on(async {
            (
                load_from(self.policy_file.to_owned(), self.owner).await,
                load_release_key(self.release_key_file, self.owner).await,
            )
        });
        match limits?.policy.updates {
            UpdatePolicy::Signed => {}
            UpdatePolicy::Off => return Err(UpdaterError::UpdatesOff),
        }
        let key = key?.ok_or(UpdaterError::NoKey)?;
        if runtime
            .block_on(SnapshotLock::is_held(self.vm_lock))
            .map_err(UpdaterError::SnapshotLock)?
        {
            return Err(UpdaterError::SnapshotRunning);
        }
        let executable = (self.executable)().map_err(UpdaterError::Executable)?;
        Ok(Installer {
            update_dir: self.update_dir,
            executable: &executable,
            key: &key,
            running: &self.running,
        }
        .install()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        self_update::{
            LAST_ERROR, STAGED_BUILD, STAGED_SIGNATURE, UPDATE_REQUEST, signature::tests as vectors,
        },
        tests::files::{exists, set_mode, trusted_dir, write},
    };

    /// The updater the unit starts works on the host's own files, trusts
    /// only root's, and replaces the binary that runs.
    #[test]
    fn the_hosts_updater_works_on_the_hosts_own_files() {
        let updater = Updater::of_this_host();

        assert_eq!(updater.update_dir, Path::new(UPDATE_DIR));
        assert_eq!(updater.policy_file, Path::new(POLICY_FILE));
        assert_eq!(updater.release_key_file, Path::new(RELEASE_KEY_FILE));
        assert_eq!(updater.owner, TrustedOwner::ROOT);
        assert_eq!(updater.root, nix::unistd::geteuid().is_root());
        assert_eq!(
            (updater.executable)().unwrap(),
            std::env::current_exe().unwrap()
        );
        assert_eq!(updater.running, BuildIdentity::running());
    }

    /// A host for the updater in a temporary directory: a policy file
    /// saying `policy`, the test release key, a staged build signed for
    /// x86-64 and a binary to replace.
    struct Host {
        dir: tempfile::TempDir,
        runtime: tokio::runtime::Runtime,
    }

    impl Host {
        fn new(policy: &str) -> Self {
            let runtime = tokio::runtime::Runtime::new().unwrap();
            let dir = runtime.block_on(async {
                let dir = trusted_dir().await;
                write(&dir.path().join("policy.toml"), policy, 0o644).await;
                write(&dir.path().join("release.pub"), vectors::PUBLIC_KEY, 0o644).await;
                let update = dir.path().join("update");
                tokio::fs::create_dir(&update).await.unwrap();
                tokio::fs::write(update.join(STAGED_BUILD), vectors::BUILD)
                    .await
                    .unwrap();
                tokio::fs::write(update.join(STAGED_SIGNATURE), vectors::X86_64)
                    .await
                    .unwrap();
                tokio::fs::write(update.join(UPDATE_REQUEST), "0.9.4")
                    .await
                    .unwrap();
                tokio::fs::write(dir.path().join("assimilate-agent"), "old build")
                    .await
                    .unwrap();
                dir
            });
            Self { dir, runtime }
        }

        fn path(&self, name: &str) -> PathBuf {
            self.dir.path().join(name)
        }

        /// The updater, running as root unless `root` is false, replacing
        /// the binary `executable` names.
        fn updater<'a>(
            paths: &'a [PathBuf; 4],
            root: bool,
            executable: &'a dyn Fn() -> std::io::Result<PathBuf>,
        ) -> Updater<'a> {
            let [update_dir, policy_file, release_key_file, vm_lock] = paths;
            Updater {
                update_dir,
                policy_file,
                release_key_file,
                vm_lock,
                owner: TrustedOwner::current(),
                root,
                executable,
                running: vectors::older_x86_64(),
            }
        }

        /// Checks the staged build as the updater would, then runs the
        /// updater, which records why it failed.
        fn update(
            &self,
            root: bool,
            executable: &dyn Fn() -> std::io::Result<PathBuf>,
        ) -> (ExitCode, Result<BuildIdentity, UpdaterError>) {
            let paths = self.paths();
            let updater = Self::updater(&paths, root, executable);
            let checked = updater.check_and_install(&self.runtime);
            (updater.run(&self.runtime), checked)
        }

        fn paths(&self) -> [PathBuf; 4] {
            [
                self.path("update"),
                self.path("policy.toml"),
                self.path("release.pub"),
                self.path("vm.lock"),
            ]
        }

        fn last_error(&self) -> String {
            self.runtime
                .block_on(tokio::fs::read_to_string(
                    self.path("update").join(LAST_ERROR),
                ))
                .unwrap()
        }

        fn binary(&self) -> Vec<u8> {
            self.runtime
                .block_on(tokio::fs::read(self.path("assimilate-agent")))
                .unwrap()
        }
    }

    fn binary_in(host: &Host) -> impl Fn() -> std::io::Result<PathBuf> {
        let path = host.path("assimilate-agent");
        move || Ok(path.clone())
    }

    /// The test vectors are signed for x86-64 Linux.
    #[cfg(target_arch = "x86_64")]
    #[test]
    fn a_signed_newer_build_is_installed() {
        let host = Host::new("");

        let paths = host.paths();
        let executable = binary_in(&host);

        let code = Host::updater(&paths, true, &executable).run(&host.runtime);

        assert_eq!(code, ExitCode::SUCCESS);
        assert_eq!(host.binary(), vectors::BUILD);
        assert!(
            !host
                .runtime
                .block_on(exists(&host.path("update").join(UPDATE_REQUEST)))
        );
    }

    #[test]
    fn only_root_updates_the_agent() {
        let host = Host::new("");

        let (code, checked) = host.update(false, &binary_in(&host));

        assert_eq!(code, ExitCode::FAILURE);
        assert!(matches!(checked, Err(UpdaterError::NotRoot)), "{checked:?}");
        assert!(host.last_error().contains("must run as root"));
        assert_eq!(host.binary(), b"old build");
    }

    #[test]
    fn a_host_with_updates_off_is_not_updated() {
        let host = Host::new("updates = \"off\"\n");

        let (code, checked) = host.update(true, &binary_in(&host));

        assert_eq!(code, ExitCode::FAILURE);
        assert!(
            matches!(checked, Err(UpdaterError::UpdatesOff)),
            "{checked:?}"
        );
        assert!(
            host.last_error()
                .contains("turns updates from the server off")
        );
        assert_eq!(host.binary(), b"old build");
    }

    #[test]
    fn an_untrusted_policy_stops_the_update() {
        let host = Host::new("");
        host.runtime
            .block_on(set_mode(&host.path("policy.toml"), 0o666));

        let (code, checked) = host.update(true, &binary_in(&host));

        assert_eq!(code, ExitCode::FAILURE);
        assert!(
            matches!(checked, Err(UpdaterError::Policy(_))),
            "{checked:?}"
        );
        assert_eq!(host.binary(), b"old build");
    }

    #[test]
    fn an_invalid_or_missing_release_key_stops_the_update() {
        let host = Host::new("");
        host.runtime
            .block_on(tokio::fs::write(
                host.path("release.pub"),
                "untrusted comment: only\n",
            ))
            .unwrap();

        let (_, invalid) = host.update(true, &binary_in(&host));

        assert!(
            matches!(invalid, Err(UpdaterError::Key(ReleaseKeyError::Invalid(_)))),
            "{invalid:?}"
        );

        host.runtime
            .block_on(tokio::fs::remove_file(host.path("release.pub")))
            .unwrap();
        let (_, missing) = host.update(true, &binary_in(&host));

        // Without a pinned key the agent falls back to the one built in,
        // and a test build has none unless its builder set one.
        let built_in = super::super::ReleaseKey::built_in().is_some();
        assert!(
            built_in || matches!(missing, Err(UpdaterError::NoKey)),
            "{missing:?}"
        );
        assert_eq!(host.binary(), b"old build");
    }

    #[test]
    fn an_unknown_binary_is_not_replaced() {
        let host = Host::new("");

        let (code, checked) = host.update(true, &|| Err(std::io::Error::other("gone")));

        assert_eq!(code, ExitCode::FAILURE);
        assert!(
            matches!(checked, Err(UpdaterError::Executable(_))),
            "{checked:?}"
        );
        assert!(host.last_error().contains("cannot tell which binary"));
    }

    /// The restart after an update would interrupt the snapshot, or change
    /// the images under a borg that reads them.
    #[test]
    fn a_running_snapshot_puts_the_update_off() {
        let host = Host::new("");
        let held = host
            .runtime
            .block_on(SnapshotLock::take(&host.path("vm.lock")))
            .unwrap();

        let (code, checked) = host.update(true, &binary_in(&host));

        assert_eq!(code, ExitCode::FAILURE);
        assert!(
            matches!(checked, Err(UpdaterError::SnapshotRunning)),
            "{checked:?}"
        );
        assert!(host.last_error().contains("once it has finished"));
        assert_eq!(host.binary(), b"old build");

        drop(held);
        let (_, checked) = host.update(true, &binary_in(&host));
        assert!(
            !matches!(checked, Err(UpdaterError::SnapshotRunning)),
            "{checked:?}"
        );
    }

    #[test]
    fn a_snapshot_lock_that_cannot_be_read_stops_the_update() {
        let host = Host::new("");
        host.runtime
            .block_on(tokio::fs::symlink("nowhere", host.path("vm.lock")))
            .unwrap();

        let (_, checked) = host.update(true, &binary_in(&host));

        assert!(
            matches!(checked, Err(UpdaterError::SnapshotLock(_))),
            "{checked:?}"
        );
        assert_eq!(host.binary(), b"old build");
    }
}
