// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Updating the agent from the server, without SSH.
//!
//! The server is not trusted with the host: it hands the agent a build, but
//! only one signed with the release key the host pins is installed. The
//! agent fetches the build and its signature, checks them, and leaves them
//! in [`UPDATE_DIR`] for the host's updater: a systemd path unit that runs
//! `assimilate-agent apply-update` as root. That checks the build again
//! against the key, with the running binary's own idea of which build it is,
//! replaces the binary and restarts the agent. An agent that has been taken
//! over can therefore at most hand its updater a build the release key
//! signed and that is newer than the one installed.
//!
//! On Windows the service runs as `LocalSystem`, which nothing on the host
//! outranks, so there is no updater to hand the build to: the agent checks
//! the package the same way and installs it itself ([`package`]).

use std::path::Path;

use shared::host_policy::{HostPolicy, SelfUpdateStatus, UpdatePolicy};

#[cfg(target_os = "linux")]
mod apply;
mod download;
#[cfg(any(windows, test))]
mod package;
mod request;
mod signature;
#[cfg(target_os = "linux")]
pub mod updater;

pub use self::{request::handle_update_request, signature::ReleaseKey};

/// Where the agent leaves a build for the host's updater. Created by the
/// installer, owned by the user the agent runs as.
#[cfg(not(windows))]
pub const UPDATE_DIR: &str = "/var/lib/assimilate/update";

/// The systemd path unit that runs the updater when a build is staged.
pub const UPDATER_PATH_UNIT: &str = "/etc/systemd/system/assimilate-agent-update.path";

/// Whether the host runs systemd.
const SYSTEMD_RUNTIME_DIR: &str = "/run/systemd/system";

/// The staged build, its signature, the file that starts the updater, and
/// the reason the updater last failed.
pub const STAGED_BUILD: &str = "agent.new";
pub const STAGED_SIGNATURE: &str = "agent.new.minisig";
pub const UPDATE_REQUEST: &str = "request";
pub const LAST_ERROR: &str = "last-error";

/// The largest build the agent fetches or installs.
pub const MAX_BUILD_BYTES: u64 = 256 * 1024 * 1024;

/// The largest signature the agent fetches or installs.
pub const MAX_SIGNATURE_BYTES: u64 = 16 * 1024;

/// What the agent runs on, as far as updating it goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    /// Linux, where the host's updater installs a build.
    Linux,
    /// The Windows service, which installs its package itself.
    #[cfg(any(windows, test))]
    WindowsService,
    /// Anything else, such as macOS or an agent in a Windows console, which
    /// nothing would start again.
    Other,
}

impl Platform {
    /// What this agent was built for, leaving the Windows service aside.
    const BUILT_FOR: Self = if cfg!(target_os = "linux") {
        Self::Linux
    } else {
        Self::Other
    };

    /// What this agent runs on.
    fn current() -> Self {
        #[cfg(windows)]
        if crate::service::is_running() {
            return Self::WindowsService;
        }
        Self::BUILT_FOR
    }
}

/// What the host has for updating the agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Host {
    pub platform: Platform,
    /// Whether the host runs systemd; a container usually does not.
    pub systemd: bool,
    /// Whether the updater's path unit is installed.
    pub updater: bool,
}

impl Host {
    /// Looks at this host.
    pub async fn probe() -> Self {
        let exists = |path: &'static str| async move {
            tokio::fs::try_exists(Path::new(path))
                .await
                .unwrap_or(false)
        };
        Self {
            platform: Platform::current(),
            systemd: exists(SYSTEMD_RUNTIME_DIR).await,
            updater: exists(UPDATER_PATH_UNIT).await,
        }
    }
}

/// Whether the server can update this agent, and if not, why not.
pub fn status(host: Host, policy: &HostPolicy, key: Option<&ReleaseKey>) -> SelfUpdateStatus {
    let (supported, installer) = match host.platform {
        Platform::Linux => (host.systemd, host.updater),
        #[cfg(any(windows, test))]
        Platform::WindowsService => (true, true),
        Platform::Other => (false, false),
    };
    if !supported {
        return SelfUpdateStatus::Unsupported;
    }
    match policy.updates {
        UpdatePolicy::Off => SelfUpdateStatus::DisabledByHost,
        UpdatePolicy::Signed if key.is_none() => SelfUpdateStatus::NoReleaseKey,
        UpdatePolicy::Signed if !installer => SelfUpdateStatus::NoUpdater,
        UpdatePolicy::Signed => SelfUpdateStatus::Ready,
    }
}

/// Why an update request is refused before anything is fetched.
pub fn unavailable_reason(status: SelfUpdateStatus) -> Option<String> {
    let reason = match status {
        SelfUpdateStatus::Ready => return None,
        SelfUpdateStatus::DisabledByHost => format!(
            "this host's policy ({}) turns updates from the server off",
            shared::host_policy::POLICY_FILE
        ),
        SelfUpdateStatus::NoUpdater => format!(
            "this host has no updater ({UPDATER_PATH_UNIT} is missing); upgrade the agent over \
             SSH once to install it"
        ),
        SelfUpdateStatus::NoReleaseKey => format!(
            "this agent has no release key to check a build against: it was built without one and \
             {} does not exist",
            shared::host_policy::RELEASE_KEY_FILE
        ),
        SelfUpdateStatus::Unsupported => "this agent cannot update itself on its platform (only \
                                          Linux with systemd and the Windows service can); \
                                          upgrade it over SSH"
            .to_owned(),
    };
    Some(reason)
}

/// The release key the host pins in [`shared::host_policy::RELEASE_KEY_FILE`],
/// else the one built into the agent. An untrusted or invalid key file is an
/// error, never a reason to fall back to the built-in key.
#[cfg(unix)]
pub async fn load_release_key(
    path: &Path,
    owner: crate::host_policy::TrustedOwner,
) -> Result<Option<ReleaseKey>, ReleaseKeyError> {
    let pinned = crate::host_policy::read_trusted(path, owner, MAX_SIGNATURE_BYTES)
        .await
        .map_err(ReleaseKeyError::Untrusted)?;
    match pinned {
        Some(bytes) => {
            let text = std::str::from_utf8(&bytes).map_err(|_| ReleaseKeyError::NotText)?;
            ReleaseKey::from_pub_file(text)
                .map(Some)
                .map_err(ReleaseKeyError::Invalid)
        }
        None => ReleaseKey::built_in()
            .transpose()
            .map_err(ReleaseKeyError::Invalid),
    }
}

/// Why the release key could not be loaded.
#[derive(Debug, thiserror::Error)]
pub enum ReleaseKeyError {
    #[error("the pinned release key is not trusted: {0}")]
    #[cfg(unix)]
    Untrusted(crate::host_policy::TrustError),
    #[error("the pinned release key is not text")]
    #[cfg(unix)]
    NotText,
    #[error("the release key is invalid: {0}")]
    Invalid(signature::KeyError),
}

/// The release key the agent checks builds against, when it has a usable
/// one. A pinned key that cannot be used leaves the agent with none, so
/// nothing is installed that the host's admin did not mean to allow.
pub async fn release_key() -> Option<ReleaseKey> {
    #[cfg(unix)]
    let key = load_release_key(
        Path::new(shared::host_policy::RELEASE_KEY_FILE),
        crate::host_policy::TrustedOwner::ROOT,
    )
    .await;
    #[cfg(not(unix))]
    let key = std::future::ready(ReleaseKey::built_in().transpose())
        .await
        .map_err(ReleaseKeyError::Invalid);
    usable(key)
}

/// The key, if it could be loaded; else none, with the reason logged.
fn usable(key: Result<Option<ReleaseKey>, ReleaseKeyError>) -> Option<ReleaseKey> {
    key.unwrap_or_else(|e| {
        tracing::warn!("self-update unavailable: {e}");
        None
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const READY: Host = Host {
        platform: Platform::Linux,
        systemd: true,
        updater: true,
    };

    #[test]
    fn a_linux_host_with_its_updater_and_a_key_is_ready() {
        let key = signature::tests::key();
        let policy = HostPolicy::default();

        assert_eq!(status(READY, &policy, Some(&key)), SelfUpdateStatus::Ready);
        assert_eq!(status(READY, &policy, None), SelfUpdateStatus::NoReleaseKey);
        let no_updater = Host {
            updater: false,
            ..READY
        };
        assert_eq!(
            status(no_updater, &policy, Some(&key)),
            SelfUpdateStatus::NoUpdater
        );
        let off = HostPolicy {
            updates: UpdatePolicy::Off,
            ..HostPolicy::default()
        };
        assert_eq!(
            status(READY, &off, Some(&key)),
            SelfUpdateStatus::DisabledByHost
        );
    }

    #[test]
    fn a_container_or_another_platform_is_unsupported() {
        let key = signature::tests::key();
        let policy = HostPolicy::default();
        let container = Host {
            systemd: false,
            ..READY
        };
        let macos = Host {
            platform: Platform::Other,
            ..READY
        };

        assert_eq!(
            status(container, &policy, Some(&key)),
            SelfUpdateStatus::Unsupported
        );
        assert_eq!(
            status(macos, &policy, Some(&key)),
            SelfUpdateStatus::Unsupported
        );
        assert!(unavailable_reason(SelfUpdateStatus::Ready).is_none());
        assert!(
            unavailable_reason(SelfUpdateStatus::DisabledByHost)
                .unwrap()
                .contains("/etc/assimilate/policy.toml")
        );
    }

    #[test]
    fn a_windows_service_needs_a_key_and_no_updater() {
        let key = signature::tests::key();
        let service = Host {
            platform: Platform::WindowsService,
            systemd: false,
            updater: false,
        };

        assert_eq!(
            status(service, &HostPolicy::default(), Some(&key)),
            SelfUpdateStatus::Ready
        );
        assert_eq!(
            status(service, &HostPolicy::default(), None),
            SelfUpdateStatus::NoReleaseKey
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_pinned_key_file_takes_precedence() {
        use crate::tests::files::{set_mode, trusted_file};

        let (_dir, path) = trusted_file("release.pub", signature::tests::PUBLIC_KEY).await;
        let owner = crate::host_policy::TrustedOwner::current();

        let key = load_release_key(&path, owner).await.unwrap().unwrap();
        assert_eq!(key.fingerprint(), "RWSWjkosadSOin");

        set_mode(&path, 0o666).await;
        assert!(matches!(
            load_release_key(&path, owner).await,
            Err(ReleaseKeyError::Untrusted(_))
        ));
    }

    #[test]
    fn every_unavailable_status_says_why() {
        let reason = |status| unavailable_reason(status).unwrap();

        assert!(reason(SelfUpdateStatus::NoUpdater).contains(UPDATER_PATH_UNIT));
        assert!(
            reason(SelfUpdateStatus::NoReleaseKey).contains(shared::host_policy::RELEASE_KEY_FILE)
        );
        assert!(reason(SelfUpdateStatus::Unsupported).contains("upgrade it over SSH"));
    }

    #[tokio::test]
    async fn a_key_that_cannot_be_used_leaves_none_and_says_why() {
        let invalid = signature::ReleaseKey::from_base64("not a key")
            .map(Some)
            .map_err(ReleaseKeyError::Invalid);

        let (key, logs) = crate::tests::logs::logs_while(async { usable(invalid) }).await;

        assert!(key.is_none());
        assert!(logs.contains("self-update unavailable"), "{logs}");
        assert_eq!(
            usable(Ok(Some(signature::tests::key())))
                .unwrap()
                .fingerprint(),
            "RWSWjkosadSOin"
        );
    }
}
