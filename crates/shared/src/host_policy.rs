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

use std::path::{Component, Path};

use serde::{Deserialize, Serialize};
use ts_rs::TS;
use utoipa::ToSchema;

use crate::repo_address::RepoAddressError;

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

/// Where an admin's approvals of destructive operations live, one file per
/// approval, named by its [`approval_id`]. Root-owned, like [`POLICY_FILE`].
pub const APPROVALS_DIR: &str = "/etc/assimilate/approvals.d";

/// Where the agent describes the destructive operations waiting for an
/// admin's approval, one file per operation, for `assimilate-agent approve`
/// to show.
pub const PENDING_APPROVALS_DIR: &str = "/var/lib/assimilate/approvals";

/// The socket the host's virtual machine helper answers on. systemd listens
/// there and starts the helper, as root, for an agent that is not.
pub const VM_HELPER_SOCKET: &str = "/run/assimilate/vm.sock";

/// The most destinations, backup roots or virtual machines a policy may list.
pub const MAX_POLICY_ENTRIES: usize = 256;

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

/// Whether the agent deletes archives when the server asks.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum DestructivePolicy {
    /// It deletes them.
    #[default]
    Allow,
    /// Only once an admin on the host has approved that exact deletion with
    /// `assimilate-agent approve`; until then the request fails, naming the
    /// approval it needs.
    Approve,
    /// Never: archives are deleted on the repository's host, or not at all.
    Off,
}

/// A repository host the agent may back up to. A repository matches when
/// its host is this one and every other field that is set matches too.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[serde(deny_unknown_fields)]
#[ts(export)]
pub struct Destination {
    /// The SSH host, a name or an address, compared without regard to case.
    pub host: String,
    /// The SSH port; any when not set.
    #[serde(default)]
    pub port: Option<u16>,
    /// The SSH user; any when not set.
    #[serde(default)]
    pub user: Option<String>,
    /// The folder repositories must lie in, compared by whole path
    /// components; any when not set.
    #[serde(default)]
    pub path: Option<String>,
    /// The host's SSH public key (`ssh-ed25519 AAAA...`). When set, the agent
    /// trusts this key for the host and ignores the one the server sends.
    #[serde(default)]
    pub host_key: Option<String>,
}

/// Where a repository is, as far as [`Destination`] matching goes.
#[derive(Debug, Clone, Copy)]
pub struct RepoLocation<'a> {
    /// The SSH user.
    pub user: &'a str,
    /// The SSH host.
    pub host: &'a str,
    /// The SSH port.
    pub port: u16,
    /// The repository's path on the host.
    pub path: &'a str,
}

impl Destination {
    /// Whether the repository at `repo` is one this entry allows.
    #[must_use]
    pub fn allows(&self, repo: RepoLocation<'_>) -> bool {
        same_host(&self.host, repo.host)
            && self.port.is_none_or(|port| port == repo.port)
            && self.user.as_deref().is_none_or(|user| user == repo.user)
            && self
                .path
                .as_deref()
                .is_none_or(|prefix| is_within(repo.path, prefix))
    }

    /// Why the entry cannot be used, if it cannot.
    fn problem(&self) -> Option<String> {
        let host = self.host.trim_start_matches('[').trim_end_matches(']');
        if host.is_empty()
            || !host
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || ".-_:".contains(c))
        {
            return Some(format!(
                "destination host {:?} is not a host name or address",
                self.host
            ));
        }
        if self
            .path
            .as_deref()
            .is_some_and(|path| path.is_empty() || has_parent_component(path))
        {
            return Some(format!(
                "destination path of {} must be a folder without \"..\"",
                self.host
            ));
        }
        if let Some(key) = &self.host_key
            && !is_host_key(key)
        {
            return Some(format!(
                "host_key of {} must be one public key line, such as \"ssh-ed25519 AAAA...\"",
                self.host
            ));
        }
        None
    }
}

/// Whether `a` and `b` name the same host: without regard to case, and with
/// an IPv6 address in brackets or without.
fn same_host(a: &str, b: &str) -> bool {
    let bare = |host: &str| {
        host.trim_start_matches('[')
            .trim_end_matches(']')
            .to_ascii_lowercase()
    };
    bare(a) == bare(b)
}

/// Whether `path` has a `..` component, which could lead it out of a folder
/// it seems to be in.
fn has_parent_component(path: &str) -> bool {
    Path::new(path)
        .components()
        .any(|component| matches!(component, Component::ParentDir))
}

/// The components of `p`, without `.` ones.
fn components(p: &str) -> Vec<Component<'_>> {
    Path::new(p)
        .components()
        .filter(|c| !matches!(c, Component::CurDir))
        .collect()
}

/// Whether `path` is `folder` or lies inside it, comparing whole components:
/// `/srv/borg-other` is not inside `/srv/borg`. A path with a `..` component
/// is inside nothing.
#[must_use]
pub fn is_within(path: &str, folder: &str) -> bool {
    if has_parent_component(path) {
        return false;
    }
    // The root component keeps an absolute path from lying inside a
    // relative folder and the other way round.
    components(path).starts_with(&components(folder))
}

/// Whether `key` is one SSH public key: a known key type and its base64 blob,
/// with an optional comment, on one line.
fn is_host_key(key: &str) -> bool {
    use base64::Engine as _;
    const TYPES: [&str; 7] = [
        "ssh-ed25519",
        "ssh-rsa",
        "ecdsa-sha2-nistp256",
        "ecdsa-sha2-nistp384",
        "ecdsa-sha2-nistp521",
        "sk-ssh-ed25519@openssh.com",
        "sk-ecdsa-sha2-nistp256@openssh.com",
    ];
    if key.chars().any(char::is_control) {
        return false;
    }
    let mut fields = key.split_whitespace();
    let (Some(kind), Some(blob)) = (fields.next(), fields.next()) else {
        return false;
    };
    TYPES.contains(&kind)
        && base64::engine::general_purpose::STANDARD
            .decode(blob)
            .is_ok_and(|bytes| !bytes.is_empty())
}

/// What the host lets the server make its agent do.
///
/// The file format: every key is optional and defaults to what agents have
/// always allowed, and an unknown key is an error, so a typo never silently
/// leaves a feature on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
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
    /// The repository hosts the agent may back up to; any when not set, and
    /// none when the list is empty.
    #[serde(default)]
    pub destinations: Option<Vec<Destination>>,
    /// The folders a schedule may back up; any when not set.
    #[serde(default)]
    pub sources: Option<Vec<String>>,
    /// Whether the agent deletes archives when the server asks.
    pub destructive: DestructivePolicy,
    /// The folder virtual machines are staged in; any the server says when
    /// not set. The virtual machine helper works only with one set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional = nullable)]
    pub vm_staging_dir: Option<String>,
    /// The virtual machines that may be staged, by their libvirt names; any
    /// when not set. The virtual machine helper works only with a list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional = nullable)]
    pub vm_domains: Option<Vec<String>>,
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
            destinations: None,
            sources: None,
            destructive: DestructivePolicy::Allow,
            vm_staging_dir: None,
            vm_domains: None,
        }
    }
}

/// Whether `name` can name a virtual machine in the host's policy, or in a
/// request to the virtual machine helper: nothing `virsh` could take for an
/// option, and nothing that could lead out of a folder.
#[must_use]
pub fn is_vm_domain_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_VM_DOMAIN_NAME_BYTES
        && !name.starts_with('-')
        && !name.contains(['/', '\\'])
        && !name.chars().any(char::is_control)
        && name.trim().len() == name.len()
        && Path::new(name)
            .components()
            .all(|component| matches!(component, Component::Normal(_)))
}

/// The longest virtual machine name [`is_vm_domain_name`] accepts, in bytes:
/// one file name's worth, which is what its staging folder needs.
const MAX_VM_DOMAIN_NAME_BYTES: usize = 255;

/// Whether `path` is an absolute folder of a Linux host other than the root,
/// without `..`. Windows calls such a path rooted but not absolute, and a
/// server there reads the policies of Linux hosts too.
fn is_plain_folder(path: &str) -> bool {
    Path::new(path).has_root()
        && Path::new(path).parent().is_some()
        && !has_parent_component(path)
        && !path.chars().any(char::is_control)
}

/// Why a repository or a schedule is refused by the host's policy.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LocationRefusal {
    #[error("the agent does not connect to a repository whose {0}")]
    /// The SSH user, host or path is not one: `ssh` could take it for an
    /// option. Refused whatever the policy says.
    Address(#[from] RepoAddressError),
    #[error(
        "this host's policy ({POLICY_FILE}) does not list {location} among the destinations it \
         backs up to"
    )]
    /// The repository is not at a listed destination.
    Destination {
        /// Where the repository is, as `user@host:port/path`.
        location: String,
    },
    #[error(
        "this host's policy ({POLICY_FILE}) only backs up folders inside {allowed}; {folder} is \
         not"
    )]
    /// A schedule backs up a folder outside the listed sources.
    Source {
        /// The folder the schedule backs up.
        folder: String,
        /// The folders the policy lists.
        allowed: String,
    },
}

impl HostPolicy {
    /// Whether this policy is narrower than the default in any way.
    #[must_use]
    pub fn is_restricted(&self) -> bool {
        *self != Self::default()
    }

    /// Why the policy cannot be used as written, if it cannot: a host must
    /// not run with less than its admin meant.
    ///
    /// # Errors
    ///
    /// Returns what is wrong with the first entry that is.
    pub fn validate(&self) -> Result<(), String> {
        let destinations = self.destinations.as_deref().unwrap_or_default();
        let sources = self.sources.as_deref().unwrap_or_default();
        if destinations.len() > MAX_POLICY_ENTRIES || sources.len() > MAX_POLICY_ENTRIES {
            return Err(format!(
                "at most {MAX_POLICY_ENTRIES} destinations and sources may be listed"
            ));
        }
        if let Some(problem) = destinations.iter().find_map(Destination::problem) {
            return Err(problem);
        }
        if let Some(source) = sources
            .iter()
            .find(|source| !source.starts_with('/') || has_parent_component(source))
        {
            return Err(format!(
                "source {source:?} must be an absolute folder without \"..\""
            ));
        }
        self.validate_vms()
    }

    /// The virtual machine half of [`Self::validate`].
    fn validate_vms(&self) -> Result<(), String> {
        if let Some(dir) = self
            .vm_staging_dir
            .as_deref()
            .filter(|dir| !is_plain_folder(dir))
        {
            return Err(format!(
                "vm_staging_dir {dir:?} must be an absolute folder without \"..\""
            ));
        }
        let domains = self.vm_domains.as_deref().unwrap_or_default();
        if domains.len() > MAX_POLICY_ENTRIES {
            return Err(format!(
                "at most {MAX_POLICY_ENTRIES} vm_domains may be listed"
            ));
        }
        domains
            .iter()
            .find(|name| !is_vm_domain_name(name))
            .map_or(Ok(()), |name| {
                Err(format!(
                    "vm_domains entry {name:?} is not a usable virtual machine name: it must not \
                     be empty, start with \"-\" or contain \"/\""
                ))
            })
    }

    /// The destination entry that allows `repo`: `Ok(None)` when the policy
    /// lists none, so any is allowed.
    ///
    /// # Errors
    ///
    /// Returns the refusal when the policy lists destinations and none of
    /// them is `repo`'s.
    pub fn destination_for(
        &self,
        repo: RepoLocation<'_>,
    ) -> Result<Option<&Destination>, LocationRefusal> {
        let Some(destinations) = &self.destinations else {
            return Ok(None);
        };
        destinations
            .iter()
            .find(|destination| destination.allows(repo))
            .map(Some)
            .ok_or_else(|| LocationRefusal::Destination {
                location: format!(
                    "{}@{}:{}{}",
                    repo.user,
                    repo.host,
                    repo.port,
                    display_path(repo.path)
                ),
            })
    }

    /// Whether the policy lets a schedule back up `source`.
    ///
    /// # Errors
    ///
    /// Returns the refusal when the policy lists sources and `source` is in
    /// none of them.
    pub fn check_source(&self, source: &str) -> Result<(), LocationRefusal> {
        let Some(sources) = &self.sources else {
            return Ok(());
        };
        if sources.iter().any(|allowed| is_within(source, allowed)) {
            Ok(())
        } else {
            Err(LocationRefusal::Source {
                folder: source.to_owned(),
                allowed: if sources.is_empty() {
                    "no folder".to_owned()
                } else {
                    sources.join(", ")
                },
            })
        }
    }
}

/// A repository path after the `:port` of a location: a relative path gets
/// a `/` in front, as in an `ssh://` URL.
fn display_path(path: &str) -> String {
    if path.starts_with('/') {
        path.to_owned()
    } else {
        format!("/{path}")
    }
}

/// The name of the approval an admin gives for deleting `archives` from the
/// repository at `repo`: the same for the same deletion, whichever order the
/// archives come in, so asking again after the approval finds it.
///
/// It is short enough to type, and so short enough for whoever controls the
/// server to find two deletions that share one. It only finds an approval;
/// [`deletion_digest`] says whether that approval is for this deletion.
#[must_use]
pub fn approval_id(repo: &str, archives: &[String]) -> String {
    use sha2::{Digest, Sha256};
    let mut sorted: Vec<&String> = archives.iter().collect();
    sorted.sort();
    sorted.dedup();
    let mut hasher = Sha256::new();
    hasher.update(b"delete-archives\0");
    hasher.update(repo.as_bytes());
    for archive in sorted {
        hasher.update(b"\0");
        hasher.update(archive.as_bytes());
    }
    hasher
        .finalize()
        .into_iter()
        .take(6)
        .fold(String::with_capacity(12), push_hex)
}

fn push_hex(mut hex: String, byte: u8) -> String {
    use std::fmt::Write as _;
    let _ = write!(hex, "{byte:02x}");
    hex
}

/// What an approval binds to: a full SHA-256 over the repository and the
/// archives, in any order. Each is preceded by its length, so no two
/// deletions are hashed as the same bytes.
#[must_use]
pub fn deletion_digest(repo: &str, archives: &[String]) -> String {
    use sha2::{Digest, Sha256};
    let sorted: std::collections::BTreeSet<&str> = archives.iter().map(String::as_str).collect();
    std::iter::once(repo)
        .chain(sorted)
        .fold(
            Sha256::new_with_prefix(b"assimilate-delete-archives-v2\n"),
            |hasher, part| {
                hasher
                    .chain_update(part.len().to_string())
                    .chain_update(b":")
                    .chain_update(part)
            },
        )
        .finalize()
        .into_iter()
        .fold(String::with_capacity(64), push_hex)
}

/// Whether `text` would not look like what it is on a terminal: it holds a
/// control character, or one that hides or reorders the text around it.
#[must_use]
pub fn is_deceptive(text: &str) -> bool {
    text.chars().any(|c| {
        c.is_control()
            || matches!(
                c,
                '\u{200b}'..='\u{200f}'
                    | '\u{2028}'..='\u{202e}'
                    | '\u{2060}'..='\u{2069}'
                    | '\u{feff}'
            )
    })
}

/// Whether `id` can name an approval: twelve lowercase hex digits.
#[must_use]
pub fn is_approval_id(id: &str) -> bool {
    id.len() == 12 && id.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f'))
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
    /// The agent can fetch and verify a new build and hand it to its updater,
    /// or on Windows install it.
    Ready,
    /// The host's policy turns updates from the server off.
    DisabledByHost,
    /// The host has no updater installed: one upgrade over SSH installs it.
    NoUpdater,
    /// The agent has no release key to check a build against.
    NoReleaseKey,
    /// The agent's platform has no updater (macOS, a container, or a Windows
    /// agent that is not the service).
    Unsupported,
}

/// How a host's agent gets at the host's virtual machines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum VmHelperStatus {
    /// The agent does it itself, as root.
    NotNeeded,
    /// The agent is not root and the host has the helper that does it.
    Ready,
    /// The agent is not root and the host has no helper, so its virtual
    /// machines cannot be backed up.
    Missing,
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
    /// How the agent gets at the host's virtual machines. An older agent
    /// does not say.
    #[serde(default)]
    pub vm_helper: Option<VmHelperStatus>,
}

impl HostPolicyReport {
    /// Whether the agent runs on Windows, the one system without policy files.
    #[must_use]
    pub const fn is_windows(&self) -> bool {
        matches!(self.source, PolicySource::Unsupported)
    }

    /// Whether the agent runs where a deploy over SSH can install it, which
    /// takes Linux with systemd: not on Windows, on macOS or in a container.
    #[must_use]
    pub const fn can_install_over_ssh(&self) -> bool {
        !self.is_windows() && !matches!(self.self_update, SelfUpdateStatus::Unsupported)
    }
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

    fn repo<'a>(user: &'a str, host: &'a str, port: u16, path: &'a str) -> RepoLocation<'a> {
        RepoLocation {
            user,
            host,
            port,
            path,
        }
    }

    fn pinned(toml_text: &str) -> HostPolicy {
        let policy: HostPolicy = toml_from(toml_text);
        policy.validate().unwrap();
        policy
    }

    fn toml_from(text: &str) -> HostPolicy {
        serde_json::from_value(toml_like(text)).unwrap()
    }

    /// The tests write policies as JSON; the agent's TOML maps onto the same
    /// serde model.
    fn toml_like(text: &str) -> serde_json::Value {
        serde_json::from_str(text).unwrap()
    }

    #[test]
    fn without_destinations_any_repository_is_allowed() {
        let policy = HostPolicy::default();
        assert_eq!(
            policy.destination_for(repo("borg", "anywhere.example", 22, "/x")),
            Ok(None)
        );
    }

    #[test]
    fn an_empty_destination_list_allows_none() {
        let policy = pinned(r#"{"destinations": []}"#);
        let refusal = policy
            .destination_for(repo("borg", "nas.lan", 22, "srv/borg"))
            .unwrap_err();
        assert_eq!(
            refusal.to_string(),
            "this host's policy (/etc/assimilate/policy.toml) does not list \
             borg@nas.lan:22/srv/borg among the destinations it backs up to"
        );
    }

    #[test]
    fn a_destination_matches_on_every_field_it_sets() {
        let policy = pinned(
            r#"{"destinations": [
                {"host": "Backup.Example", "port": 2222, "user": "borg", "path": "/srv/borg"},
                {"host": "2001:db8::1"}
            ]}"#,
        );
        let allowed = |location| policy.destination_for(location).is_ok();
        assert!(allowed(repo(
            "borg",
            "backup.example",
            2222,
            "/srv/borg/web"
        )));
        assert!(allowed(repo("borg", "backup.example", 2222, "/srv/borg")));
        assert!(!allowed(repo(
            "borg",
            "backup.example",
            22,
            "/srv/borg/web"
        )));
        assert!(!allowed(repo(
            "root",
            "backup.example",
            2222,
            "/srv/borg/web"
        )));
        assert!(!allowed(repo(
            "borg",
            "backup.example",
            2222,
            "/srv/borg-other"
        )));
        assert!(!allowed(repo(
            "borg",
            "backup.example",
            2222,
            "/srv/borg/../etc"
        )));
        assert!(!allowed(repo(
            "borg",
            "evil.example",
            2222,
            "/srv/borg/web"
        )));
        assert!(allowed(repo("anyone", "[2001:db8::1]", 2200, "anything")));
    }

    #[test]
    fn relative_and_absolute_paths_are_not_mixed() {
        assert!(is_within("srv/borg/web", "srv/borg"));
        assert!(is_within("./srv/borg/web", "srv/borg"));
        assert!(!is_within("srv/borg/web", "/srv/borg"));
        assert!(!is_within("/srv/borg/web", "srv/borg"));
        assert!(is_within("/srv/borg/", "/srv/borg"));
        assert!(is_within("/anything", "/"));
    }

    #[test]
    fn sources_must_lie_in_an_allowed_folder() {
        assert_eq!(HostPolicy::default().check_source("/root"), Ok(()));
        let policy = pinned(r#"{"sources": ["/etc", "/srv/www"]}"#);
        assert_eq!(policy.check_source("/etc/nginx"), Ok(()));
        assert_eq!(policy.check_source("/srv/www"), Ok(()));
        assert_eq!(
            policy
                .check_source("/srv/www/../../root")
                .unwrap_err()
                .to_string(),
            "this host's policy (/etc/assimilate/policy.toml) only backs up folders inside /etc, \
             /srv/www; /srv/www/../../root is not"
        );
        let none = pinned(r#"{"sources": []}"#);
        assert!(
            none.check_source("/etc")
                .unwrap_err()
                .to_string()
                .contains("inside no folder")
        );
    }

    #[test]
    fn a_policy_with_an_unusable_entry_is_rejected() {
        let problem = |text: &str| toml_from(text).validate().unwrap_err();
        assert!(problem(r#"{"destinations": [{"host": ""}]}"#).contains("not a host name"));
        assert!(
            problem(r#"{"destinations": [{"host": "-oProxyCommand=x"}]}"#)
                .contains("not a host name")
        );
        assert!(problem(r#"{"destinations": [{"host": "a b"}]}"#).contains("not a host name"));
        assert!(
            problem(r#"{"destinations": [{"host": "nas", "path": "/srv/../etc"}]}"#)
                .contains("without \"..\"")
        );
        assert!(
            problem(r#"{"destinations": [{"host": "nas", "host_key": "nope"}]}"#)
                .contains("host_key of nas")
        );
        assert!(
            problem(concat!(
                r#"{"destinations": [{"host": "nas", "host_key": "#,
                r#""ssh-ed25519 AAAA\n@cert-authority * ssh-rsa AAAA"}]}"#
            ))
            .contains("host_key of nas")
        );
        assert!(problem(r#"{"sources": ["etc"]}"#).contains("absolute"));
        let many = format!(
            r#"{{"sources": [{}]}}"#,
            vec![r#""/a""#; MAX_POLICY_ENTRIES + 1].join(",")
        );
        assert!(problem(&many).contains("at most"));
        pinned(concat!(
            r#"{"destinations": [{"host": "nas", "host_key": "ssh-ed25519 "#,
            r#"AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl nas"}]}"#,
        ));
    }

    #[test]
    fn a_deletion_digest_tells_every_two_deletions_apart() {
        let digest = |repo: &str, names: &[&str]| {
            deletion_digest(
                repo,
                &names.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>(),
            )
        };
        let whole = digest("repo", &["a", "b"]);
        assert_eq!(whole.len(), 64);
        assert_eq!(whole, digest("repo", &["b", "a", "a"]));
        for (repo, names) in [
            ("repo", ["a"].as_slice()),
            ("other", &["a", "b"]),
            ("repo", &["a\0b"]),
            ("repo", &["ab"]),
            ("repo", &["a1:b"]),
            ("repoa", &["b"]),
        ] {
            assert_ne!(whole, digest(repo, names), "{repo} {names:?}");
        }
    }

    #[test]
    fn text_that_a_terminal_would_not_show_as_it_is_is_deceptive() {
        for text in ["web-2026-11-03T02:00:00", "b\u{fc}ro-1", "a b"] {
            assert!(!is_deceptive(text), "{text:?}");
        }
        for text in [
            "a\nb",
            "a\0b",
            "\u{1b}[2K",
            "a\u{202e}b",
            "a\u{200b}b",
            "a\u{2066}b",
        ] {
            assert!(is_deceptive(text), "{text:?}");
        }
    }

    #[test]
    fn an_approval_names_one_deletion() {
        let archives = |names: &[&str]| names.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>();
        let id = approval_id("ssh://borg@nas:22/srv/borg", &archives(&["a", "b"]));
        assert!(is_approval_id(&id), "{id}");
        assert_eq!(
            id,
            approval_id("ssh://borg@nas:22/srv/borg", &archives(&["b", "a", "a"]))
        );
        assert_ne!(
            id,
            approval_id("ssh://borg@nas:22/srv/borg", &archives(&["a"]))
        );
        assert_ne!(
            id,
            approval_id("ssh://borg@nas:22/srv/other", &archives(&["a", "b"]))
        );
        assert!(!is_approval_id("../etc/passwd"));
        assert!(!is_approval_id("ABCDEF012345"));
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
            vm_helper: Some(VmHelperStatus::Ready),
        };
        let json = serde_json::to_string(&report).unwrap();
        let back: HostPolicyReport = serde_json::from_str(&json).unwrap();
        assert_eq!(back, report);
    }

    #[test]
    fn only_linux_with_systemd_is_installed_over_ssh() {
        let report = |source, self_update| HostPolicyReport {
            policy: HostPolicy::default(),
            source,
            hook_scripts: Vec::new(),
            runs_as_root: true,
            user: None,
            self_update,
            release_key: None,
            vm_helper: None,
        };
        assert!(report(PolicySource::File, SelfUpdateStatus::NoUpdater).can_install_over_ssh());
        assert!(!report(PolicySource::File, SelfUpdateStatus::Unsupported).can_install_over_ssh());
        assert!(!report(PolicySource::Unsupported, SelfUpdateStatus::Ready).can_install_over_ssh());
    }

    #[test]
    fn virtual_machine_names_a_command_could_misread_are_refused() {
        for name in ["web01", "build 01", "db.example", "\u{fc}ber"] {
            assert!(is_vm_domain_name(name), "{name:?}");
        }
        let long = "a".repeat(256);
        for name in [
            "", "-all", "--name", "a/b", "/etc", "a\\b", ".", "..", "a\nb", " web01", "web01 ",
            &long,
        ] {
            assert!(!is_vm_domain_name(name), "{name:?}");
        }
    }

    #[test]
    fn a_policy_lists_the_virtual_machines_and_their_folder() {
        let policy = pinned(r#"{"vm_staging_dir": "/srv/vm-staging", "vm_domains": ["web01"]}"#);
        assert!(policy.is_restricted());
        assert_eq!(policy.vm_staging_dir.as_deref(), Some("/srv/vm-staging"));
        assert_eq!(
            policy.vm_domains.as_deref(),
            Some(&["web01".to_owned()][..])
        );
    }

    #[test]
    fn an_unusable_virtual_machine_entry_is_rejected() {
        let problem = |text: &str| toml_from(text).validate().unwrap_err();
        for dir in ["", "/", "srv/vm", "/srv/../etc", "/srv/a\\nb"] {
            let text = format!(r#"{{"vm_staging_dir": "{dir}"}}"#);
            assert!(problem(&text).contains("vm_staging_dir"), "{dir:?}");
        }
        assert!(problem(r#"{"vm_domains": ["web01", "-x"]}"#).contains("\"-x\""));
        let many = format!(
            r#"{{"vm_domains": [{}]}}"#,
            vec![r#""a""#; MAX_POLICY_ENTRIES + 1].join(",")
        );
        assert!(problem(&many).contains("at most"));
    }

    /// A server that does not know the two keys refuses a policy holding
    /// them, so one that sets neither must not name them.
    #[test]
    fn unset_virtual_machine_limits_are_not_sent() {
        let json = serde_json::to_string(&HostPolicy::default()).unwrap();
        assert!(!json.contains("vm_"), "{json}");
    }
}
