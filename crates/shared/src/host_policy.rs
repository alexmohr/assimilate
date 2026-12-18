// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The limits an agent host puts on what the server can make it do.
//!
//! The policy lives in a root-owned file on the host ([`POLICY_FILE`]) that
//! the server can neither write nor override: anything the agent checks
//! against configuration the server sends is no defence against the server.
//! The agent reads it once at start, enforces it, and reports it with a
//! [`HostPolicyReport`] so the UI can grey out what the host refuses instead
//! of failing at run time.
//!
//! A host without the file gets [`HostPolicy::default`], which allows what
//! agents have always allowed.

use serde::{Deserialize, Serialize};
use ts_rs::TS;
use utoipa::ToSchema;

/// Where the agent reads its policy from. Root-owned and writable by no one
/// else, like the directory holding it.
pub const POLICY_FILE: &str = "/etc/assimilate/policy.toml";

/// The scripts a host with [`HookPolicy::Local`] runs, by name.
pub const HOOKS_DIR: &str = "/etc/assimilate/hooks.d";

/// Where a host with [`RestorePolicy::Staging`] puts restored files.
pub const RESTORE_STAGING_DIR: &str = "/var/lib/assimilate/restore";

/// The release public key a host pins in place of the one built into the
/// agent, for builds signed with another key.
pub const RELEASE_KEY_FILE: &str = "/etc/assimilate/release.pub";

/// The most local hook scripts an agent lists in its report.
pub const MAX_REPORTED_HOOK_SCRIPTS: usize = 256;

/// Whether the server may update the agent.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum UpdatePolicy {
    /// The server may hand the agent a new build. The host's updater
    /// installs it only if it carries a valid signature from the pinned
    /// release key and is newer than the build it replaces.
    #[default]
    Signed,
    /// Updates are installed on the host only.
    Off,
}

/// Which pre- and post-backup hook commands the agent runs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum HookPolicy {
    /// Any command the server sends, through the shell.
    #[default]
    Any,
    /// Only scripts in [`HOOKS_DIR`], named by the server: it never sends
    /// command text the host runs.
    Local,
    /// None: a backup that has a hook fails, saying why.
    Off,
}

/// Where the agent restores files to.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum RestorePolicy {
    /// Any folder, the files' original paths included.
    #[default]
    Anywhere,
    /// Only into [`RESTORE_STAGING_DIR`], from where an admin on the host
    /// moves files into place.
    Staging,
    /// No file restores.
    Off,
}

/// What the host lets the server make its agent do.
///
/// The file format: every key is optional and defaults to what agents have
/// always allowed, and an unknown key is an error, so a typo never silently
/// leaves a feature on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[serde(default, deny_unknown_fields)]
#[ts(export)]
pub struct HostPolicy {
    /// Whether the server may update the agent.
    pub updates: UpdatePolicy,
    /// Which hook commands the agent runs.
    pub hooks: HookPolicy,
    /// Where the agent restores files to.
    pub restore: RestorePolicy,
    /// Whether the agent dumps and restores databases.
    pub database_dumps: bool,
    /// Whether the agent snapshots and builds virtual machines.
    pub vms: bool,
    /// Whether the server may deploy the agent over SSH. The real control is
    /// the server's admin key not being authorised on the host; this only
    /// makes the server refuse to try.
    pub ssh_deploy: bool,
}

impl Default for HostPolicy {
    fn default() -> Self {
        Self {
            updates: UpdatePolicy::Signed,
            hooks: HookPolicy::Any,
            restore: RestorePolicy::Anywhere,
            database_dumps: true,
            vms: true,
            ssh_deploy: true,
        }
    }
}

impl HostPolicy {
    /// Whether this policy is narrower than the default in any way.
    #[must_use]
    pub fn is_restricted(&self) -> bool {
        *self != Self::default()
    }
}

/// Where the agent's policy came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum PolicySource {
    /// The host has no policy file; the defaults apply.
    Default,
    /// Read from [`POLICY_FILE`].
    File,
    /// The platform has no policy file support (Windows); the defaults apply.
    Unsupported,
}

/// Whether the server can update the agent without SSH, and why not.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum SelfUpdateStatus {
    /// The agent can fetch, verify and hand a new build to its updater.
    Ready,
    /// The host's policy turns updates from the server off.
    DisabledByHost,
    /// The host has no updater installed: one upgrade over SSH installs it.
    NoUpdater,
    /// The agent has no release key to check a build against.
    NoReleaseKey,
    /// The agent's platform has no updater (macOS, Windows, or a container).
    Unsupported,
}

/// What an agent tells the server about its host's policy, right after it
/// has logged in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[ts(export)]
pub struct HostPolicyReport {
    /// The policy in force.
    pub policy: HostPolicy,
    /// Where it came from.
    pub source: PolicySource,
    /// The scripts in [`HOOKS_DIR`] the agent would run, by name, when hooks
    /// are [`HookPolicy::Local`]. Empty otherwise.
    #[serde(default)]
    pub hook_scripts: Vec<String>,
    /// Whether the agent runs as root.
    pub runs_as_root: bool,
    /// The user the agent runs as, when it could tell.
    #[serde(default)]
    pub user: Option<String>,
    /// Whether the server can update the agent without SSH.
    pub self_update: SelfUpdateStatus,
    /// A short fingerprint of the release key the agent checks builds
    /// against, when it has one.
    #[serde(default)]
    pub release_key: Option<String>,
}

/// Whether `name` can name a script in [`HOOKS_DIR`]: one path component of
/// letters, digits, `.`, `_` and `-`, not starting with a dot.
#[must_use]
pub fn is_hook_script_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && !name.starts_with('.')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_allows_everything() {
        let policy = HostPolicy::default();
        assert!(!policy.is_restricted());
        assert_eq!(policy.hooks, HookPolicy::Any);
        assert_eq!(policy.restore, RestorePolicy::Anywhere);
    }

    #[test]
    fn any_narrowing_is_restricted() {
        let policy = HostPolicy {
            vms: false,
            ..HostPolicy::default()
        };
        assert!(policy.is_restricted());
    }

    #[test]
    fn hook_script_names() {
        assert!(is_hook_script_name("pre-mail-flush.sh"));
        assert!(is_hook_script_name("dump_db"));
        assert!(!is_hook_script_name(""));
        assert!(!is_hook_script_name(".hidden"));
        assert!(!is_hook_script_name("../etc/passwd"));
        assert!(!is_hook_script_name("a/b"));
        assert!(!is_hook_script_name("rm -rf /"));
        assert!(!is_hook_script_name(&"a".repeat(129)));
    }

    #[test]
    fn report_round_trips() {
        let report = HostPolicyReport {
            policy: HostPolicy {
                hooks: HookPolicy::Local,
                ..HostPolicy::default()
            },
            source: PolicySource::File,
            hook_scripts: vec!["pre.sh".to_owned()],
            runs_as_root: false,
            user: Some("assimilate".to_owned()),
            self_update: SelfUpdateStatus::Ready,
            release_key: Some("RWQ3f9a2".to_owned()),
        };
        let json = serde_json::to_string(&report).unwrap();
        let back: HostPolicyReport = serde_json::from_str(&json).unwrap();
        assert_eq!(back, report);
    }
}
