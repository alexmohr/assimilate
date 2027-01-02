// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The limits this host puts on what the server can make the agent do,
//! from the root-owned [`POLICY_FILE`]. The server is not trusted to keep
//! them: they are read on the host, enforced on the host, and only reported
//! to the server so its UI can say what the host refuses.

use std::{
    future::Future,
    path::{Path, PathBuf},
};

#[cfg(unix)]
use shared::{borg::log_json::truncate_chars, hooks::HookPhase};
use shared::{
    host_policy::{HostPolicy, HostPolicyReport, LocationRefusal, POLICY_FILE, PolicySource},
    vm::VmSnapshotConfig,
};

use crate::backup::BackupTarget;

mod approvals;
mod databases;
mod hooks;
mod locations;
mod restore;
#[cfg(unix)]
mod trust;

#[cfg(all(unix, any(target_os = "linux", test)))]
pub use self::approvals::Approvals;
#[cfg(target_os = "linux")]
pub use self::approvals::{ApproveError, approve_command};
#[cfg(unix)]
pub use self::databases::DatabaseSetting;
#[cfg(all(unix, test))]
pub use self::databases::Guard;
#[cfg(all(unix, test))]
pub use self::hooks::LocalHooks;
pub(crate) use self::restore::create_private_dir;
#[cfg(target_os = "linux")]
pub use self::trust::{Expect, check_path};
#[cfg(unix)]
pub use self::trust::{TrustError, TrustedOwner, read_trusted};
pub use self::{
    approvals::DeletionRules, databases::DatabaseRules, hooks::HookRules, locations::Refusals,
    restore::RestoreRules,
};

/// The largest policy file the agent reads.
#[cfg(unix)]
const MAX_POLICY_BYTES: u64 = 64 * 1024;

/// How much of a hook command a refusal quotes.
#[cfg(unix)]
const MAX_QUOTED_COMMAND_CHARS: usize = 80;

/// The host's policy and what enforcing it takes.
#[derive(Debug, Clone)]
pub struct HostLimits {
    pub policy: HostPolicy,
    pub source: PolicySource,
    pub hooks: HookRules,
    pub restore: RestoreRules,
    pub deletions: DeletionRules,
    pub databases: DatabaseRules,
}

impl HostLimits {
    pub fn new(policy: HostPolicy, source: PolicySource) -> Self {
        Self {
            hooks: HookRules::new(policy.hooks),
            restore: RestoreRules::new(policy.restore),
            deletions: DeletionRules::new(policy.destructive),
            databases: DatabaseRules::new(&policy),
            policy,
            source,
        }
    }

    /// Whether everything a backup of `target` does before borg runs is
    /// allowed: its hooks, dumping databases and staging virtual machines,
    /// and every folder it reads. The schedule's own folders were screened
    /// when it arrived; the staging folder only joins them afterwards.
    /// Checked before any of it runs, so a refused backup changes nothing.
    pub async fn check_backup(&self, target: &BackupTarget) -> Result<(), PolicyRefusal> {
        self.check_hooks(target).await?;
        if let Some(config) = &target.database_backup {
            self.databases.check(config).await?;
        }
        if let Some(config) = &target.vm_snapshot {
            self.check_vm_staging(config)?;
        }
        target
            .backup_sources
            .iter()
            .try_for_each(|source| self.policy.check_source(source))
            .map_err(PolicyRefusal::Location)
    }

    /// Whether virtual machines may be staged as `config` says: at all, and
    /// into its folder. A host whose policy names no folder takes any
    /// absolute one, whatever the server says.
    ///
    /// # Errors
    ///
    /// Returns the refusal, which names both folders when they differ.
    pub fn check_vm_staging(&self, config: &VmSnapshotConfig) -> Result<(), PolicyRefusal> {
        if !self.policy.vms {
            return Err(PolicyRefusal::VmsOff);
        }
        match &self.policy.vm_staging_dir {
            Some(allowed) if Path::new(allowed) != Path::new(&config.staging_dir) => {
                Err(PolicyRefusal::VmStagingDir {
                    asked: config.staging_dir.clone(),
                    allowed: allowed.clone(),
                })
            }
            // The policy's own folder was checked when it was read.
            Some(_) => Ok(()),
            None if shared::host_policy::is_plain_folder(&config.staging_dir) => Ok(()),
            None => Err(PolicyRefusal::VmStagingDirUnusable {
                asked: config.staging_dir.clone(),
            }),
        }
    }

    /// The hook half of [`Self::check_backup`]. Only a Unix host awaits in
    /// it, for its `hooks.d` scripts.
    #[cfg(unix)]
    async fn check_hooks(&self, target: &BackupTarget) -> Result<(), PolicyRefusal> {
        let hooks = || {
            target
                .pre_backup_commands
                .iter()
                .map(|cmd| (HookPhase::PreBackup, cmd))
                .chain(
                    target
                        .post_backup_commands
                        .iter()
                        .map(|cmd| (HookPhase::PostBackup, cmd)),
                )
        };
        match &self.hooks {
            HookRules::Off if hooks().next().is_some() => return Err(PolicyRefusal::HooksOff),
            HookRules::Any | HookRules::Off => {}
            HookRules::Local(local) => {
                let mut problems = Vec::new();
                for (phase, cmd) in hooks() {
                    if let Err(e) = local.resolve(&cmd.command).await {
                        let quoted = truncate_chars(cmd.command.clone(), MAX_QUOTED_COMMAND_CHARS);
                        problems.push(format!("{phase} command {quoted:?}: {e}"));
                    }
                }
                if !problems.is_empty() {
                    return Err(PolicyRefusal::HooksNotLocal {
                        dir: local.dir().to_owned(),
                        problems,
                    });
                }
            }
        }
        Ok(())
    }

    /// The hook half of [`Self::check_backup`], which has nothing to wait
    /// for on a host without `hooks.d` scripts.
    #[cfg(not(unix))]
    fn check_hooks(&self, target: &BackupTarget) -> std::future::Ready<Result<(), PolicyRefusal>> {
        let has_hooks =
            !target.pre_backup_commands.is_empty() || !target.post_backup_commands.is_empty();
        std::future::ready(match &self.hooks {
            HookRules::Off if has_hooks => Err(PolicyRefusal::HooksOff),
            HookRules::Any | HookRules::Off => Ok(()),
        })
    }

    /// What the agent tells the server about its host on every connection.
    pub async fn report(&self) -> HostPolicyReport {
        let key = crate::self_update::release_key().await;
        let host = crate::self_update::Host::probe().await;
        let (runs_as_root, user) = whoami().await;
        HostPolicyReport {
            policy: self.policy.clone(),
            source: self.source,
            hook_scripts: self.hook_scripts().await,
            runs_as_root,
            user,
            self_update: crate::self_update::status(host, &self.policy, key.as_ref()),
            release_key: key.map(|key| key.fingerprint().to_owned()),
            vm_helper: Some(crate::vm_access::VmAccess::of_this_host().await.status()),
        }
    }

    async fn hook_scripts(&self) -> Vec<String> {
        match &self.hooks {
            #[cfg(unix)]
            HookRules::Local(local) => local.list().await,
            HookRules::Any | HookRules::Off => std::future::ready(Vec::new()).await,
        }
    }
}

impl Default for HostLimits {
    fn default() -> Self {
        Self::new(HostPolicy::default(), PolicySource::Default)
    }
}

/// Whether the agent runs as root, and the name of the user it runs as.
#[cfg(unix)]
async fn whoami() -> (bool, Option<String>) {
    let uid = nix::unistd::geteuid();
    // Looking a user up may read files or ask a directory service.
    let name = tokio::task::spawn_blocking(move || {
        nix::unistd::User::from_uid(uid)
            .ok()
            .flatten()
            .map(|user| user.name)
    })
    .await
    .ok()
    .flatten();
    (uid.is_root(), name)
}

/// A Windows agent runs as `LocalSystem`.
#[cfg(not(unix))]
async fn whoami() -> (bool, Option<String>) {
    std::future::ready((true, None)).await
}

/// What the host's policy refuses. Every message names the policy file, so
/// the operator knows it is the host, not the server, that says no.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PolicyRefusal {
    #[error(
        "this host's policy ({POLICY_FILE}) turns hook commands off; remove the pre-/post-backup \
         commands from the schedule"
    )]
    HooksOff,
    #[error(
        "this host's policy ({POLICY_FILE}) only runs scripts from {dir}, named by the \
         schedule's pre-/post-backup commands: {problems}",
        dir = dir.display(),
        problems = problems.join("; ")
    )]
    #[cfg(unix)]
    HooksNotLocal { dir: PathBuf, problems: Vec<String> },
    #[error("this host's policy ({POLICY_FILE}) turns file restores off")]
    RestoreOff,
    #[error(
        "this host's policy ({POLICY_FILE}) only restores files into {staging}; {destination} is \
         outside it",
        staging = staging.display()
    )]
    RestoreOutsideStaging {
        destination: String,
        staging: PathBuf,
    },
    #[error("this host's policy ({POLICY_FILE}) turns database dumps off")]
    DatabaseDumpsOff,
    /// Only a Unix host has a policy file to limit them in.
    #[cfg(unix)]
    #[error(
        "this host's policy ({POLICY_FILE}) limits hook commands, so the agent takes no database \
         setting that could run one: {setting} is refused, {problem}"
    )]
    DatabaseSetting {
        setting: DatabaseSetting,
        problem: String,
    },
    #[error("this host's policy ({POLICY_FILE}) turns virtual machine backups off")]
    VmsOff,
    #[error(
        "this host's policy ({POLICY_FILE}) stages virtual machines in {allowed}, but the server \
         is set to {asked}; set the host's staging directory on the server to {allowed}, or \
         change vm_staging_dir in the policy"
    )]
    VmStagingDir { asked: String, allowed: String },
    #[error(
        "virtual machines cannot be staged in {asked:?}: the staging directory must be an \
         absolute folder other than /, without \"..\"; change the host's staging directory on the \
         server"
    )]
    VmStagingDirUnusable { asked: String },
    #[error(transparent)]
    Location(LocationRefusal),
}

/// Why the agent will not start: its host has a policy file it cannot use.
#[derive(Debug, thiserror::Error)]
pub enum PolicyLoadError {
    #[cfg(unix)]
    #[error(
        "the host's policy file is not trusted: {0}; it must be a regular file owned by root that \
         only root can write, in a directory only root can write"
    )]
    Untrusted(TrustError),
    #[cfg(unix)]
    #[error("the host's policy file {} is not UTF-8 text", .0.display())]
    NotText(PathBuf),
    #[cfg(unix)]
    #[error("the host's policy file {} is invalid: {source}", path.display())]
    Invalid {
        path: PathBuf,
        source: toml::de::Error,
    },
    #[cfg(unix)]
    #[error("the host's policy file {} cannot be used: {reason}", path.display())]
    Unusable { path: PathBuf, reason: String },
}

/// Reads the host's policy. A host without a policy file gets the defaults;
/// one with a file the agent cannot trust or parse gets an error, and the
/// agent must not start: running with less than the admin meant is worse
/// than not running.
pub fn load() -> impl Future<Output = Result<HostLimits, PolicyLoadError>> {
    #[cfg(unix)]
    {
        load_from(PathBuf::from(POLICY_FILE), TrustedOwner::ROOT)
    }
    #[cfg(not(unix))]
    {
        std::future::ready(Ok(HostLimits::new(
            HostPolicy::default(),
            PolicySource::Unsupported,
        )))
    }
}

#[cfg(unix)]
pub(crate) async fn load_from(
    path: PathBuf,
    owner: TrustedOwner,
) -> Result<HostLimits, PolicyLoadError> {
    let Some(bytes) = read_trusted(&path, owner, MAX_POLICY_BYTES)
        .await
        .map_err(PolicyLoadError::Untrusted)?
    else {
        return Ok(HostLimits::default());
    };
    let text = String::from_utf8(bytes).map_err(|_| PolicyLoadError::NotText(path.clone()))?;
    let policy: HostPolicy = toml::from_str(&text).map_err(|source| PolicyLoadError::Invalid {
        path: path.clone(),
        source,
    })?;
    policy
        .validate()
        .and_then(|()| honoured_here(&policy, CAN_APPROVE))
        .map_err(|reason| PolicyLoadError::Unusable { path, reason })?;
    Ok(HostLimits::new(policy, PolicySource::File))
}

/// Whether this build has `assimilate-agent approve`: without it, a
/// deletion the host holds back for approval could never be approved.
#[cfg(unix)]
const CAN_APPROVE: bool = cfg!(target_os = "linux");

/// Refuses what `policy` asks that this build cannot do, rather than
/// enforce a limit nobody can ever lift.
#[cfg(unix)]
fn honoured_here(policy: &HostPolicy, can_approve: bool) -> Result<(), String> {
    if matches!(
        policy.destructive,
        shared::host_policy::DestructivePolicy::Approve
    ) && !can_approve
    {
        return Err(
            "destructive = \"approve\" needs `assimilate-agent approve`, which only Linux agents \
             have; use \"off\" or \"allow\" on this host"
                .to_owned(),
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests;
