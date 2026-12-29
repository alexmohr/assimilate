// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The host as the helper sees it: which user it answers, and what the
//! host's policy lets that user ask for.

use std::path::{Path, PathBuf};

use shared::{host_policy::POLICY_FILE, task_registry::TaskRegistry, vm::VmSnapshotConfig};

use super::{VM_LOCK_FILE, protocol::StageSettings, staging};
use crate::{
    host_policy::{HostLimits, TrustedOwner, load_from},
    vm::VmStager,
};

/// The most increments between two full images the helper accepts.
const MAX_FULL_INTERVAL: u32 = 10_000;

/// The longest a domain's snapshot may take: a week.
const MAX_TIMEOUT_SECONDS: u32 = 7 * 24 * 60 * 60;

/// Why the helper cannot run at all.
#[derive(Debug, thiserror::Error)]
pub enum HelperError {
    #[error("this host has no user named {0:?}")]
    NoSuchUser(String),
    #[error("the user {0:?} is root, whose agent needs no virtual machine helper")]
    UserIsRoot(String),
    #[error("could not look up the agent's user: {0}")]
    Lookup(#[from] nix::errno::Errno),
    #[error(
        "standard input is not the helper's socket: systemd starts this command through \
         assimilate-agent-vm.socket, see `assimilate-agent install-vm-helper` ({0})"
    )]
    NoSocket(std::io::Error),
}

/// What the helper reads on its host, and whom it answers.
#[derive(Debug, Clone)]
pub struct HelperHost {
    /// The host's policy.
    pub(super) policy_file: PathBuf,
    /// Where it says that a snapshot is running.
    pub(super) lock_file: PathBuf,
    /// Who must own the policy and the staging folder.
    pub(super) owner: TrustedOwner,
    /// The topmost folder above the staging folder that is checked.
    pub(super) anchor: PathBuf,
    /// The one user it answers.
    pub(super) agent_uid: u32,
    /// The libvirt doubles a test stages virtual machines with.
    #[cfg(test)]
    pub(super) tools: crate::vm::MockVmTools,
}

/// The user the agent runs as.
pub(super) fn agent_user(name: &str) -> Result<nix::unistd::User, HelperError> {
    let user = nix::unistd::User::from_name(name)?
        .ok_or_else(|| HelperError::NoSuchUser(name.to_owned()))?;
    if user.uid.is_root() {
        return Err(HelperError::UserIsRoot(name.to_owned()));
    }
    Ok(user)
}

impl HelperHost {
    /// This host, for the agent that runs as `user`.
    ///
    /// # Errors
    ///
    /// Returns [`HelperError`] when there is no such user, or it is root.
    pub fn for_agent(user: &str) -> Result<Self, HelperError> {
        Ok(Self {
            policy_file: PathBuf::from(POLICY_FILE),
            lock_file: PathBuf::from(VM_LOCK_FILE),
            owner: TrustedOwner::ROOT,
            anchor: PathBuf::from("/"),
            agent_uid: agent_user(user)?.uid.as_raw(),
            #[cfg(test)]
            tools: crate::vm::MockVmTools {
                state: PathBuf::new(),
            },
        })
    }

    /// A stager that does what `settings` ask within the host's policy, or
    /// one that only lists the domains without any.
    ///
    /// # Errors
    ///
    /// Returns why the host refuses.
    pub(super) async fn stager(
        &self,
        settings: Option<StageSettings>,
        task_registry: &TaskRegistry,
    ) -> Result<VmStager, String> {
        // Read for every request, so a change of the policy takes effect
        // without anything being restarted.
        let limits = load_from(self.policy_file.clone(), self.owner)
            .await
            .map_err(|e| e.to_string())?;
        let (dir, domains) = Self::listed(&limits)?;
        let config = match settings {
            Some(settings) => {
                check_bounds(&settings)?;
                let config = VmSnapshotConfig::from(settings);
                limits
                    .check_vm_staging(&config)
                    .map_err(|refusal| refusal.to_string())?;
                staging::check(Path::new(&dir), &domains, &self.anchor, self.owner)
                    .await
                    .map_err(|e| e.to_string())?;
                config
            }
            None => VmSnapshotConfig::default(),
        };
        // The policy's own spelling of the folder is the one that was
        // checked.
        let config = VmSnapshotConfig {
            staging_dir: dir,
            ..config
        };
        let stager = VmStager::new(config, task_registry.clone());
        #[cfg(test)]
        let stager = self.tools.measuring_for(stager);
        Ok(stager.limited_to(Some(domains)).needing_known_space())
    }

    /// The staging folder and the domains the policy lists. The helper does
    /// nothing on a host whose admin has not said both.
    fn listed(limits: &HostLimits) -> Result<(String, Vec<String>), String> {
        let policy = &limits.policy;
        if !policy.vms {
            return Err(crate::host_policy::PolicyRefusal::VmsOff.to_string());
        }
        policy
            .vm_staging_dir
            .clone()
            .zip(policy.vm_domains.clone())
            .ok_or_else(|| {
                format!(
                    "the virtual machine helper needs both vm_staging_dir and vm_domains in this \
                     host's policy ({POLICY_FILE})"
                )
            })
    }
}

/// Refuses numbers no server setting reasonably has.
fn check_bounds(settings: &StageSettings) -> Result<(), String> {
    let within = |what: &str, value: u32, most: u32| {
        if (1..=most).contains(&value) {
            Ok(())
        } else {
            Err(format!("{what} must be between 1 and {most}, not {value}"))
        }
    };
    within(
        "the full-image interval",
        settings.full_interval,
        MAX_FULL_INTERVAL,
    )?;
    within(
        "the snapshot timeout in seconds",
        settings.timeout_seconds,
        MAX_TIMEOUT_SECONDS,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_helper_answers_an_ordinary_user_only() {
        assert!(matches!(
            HelperHost::for_agent("root"),
            Err(HelperError::UserIsRoot(_))
        ));
        assert!(matches!(
            HelperHost::for_agent("no-such-user-here"),
            Err(HelperError::NoSuchUser(_))
        ));
        assert!(matches!(
            HelperHost::for_agent("nul\0byte"),
            Err(HelperError::Lookup { .. } | HelperError::NoSuchUser(_))
        ));
        let host = HelperHost::for_agent("nobody").unwrap();
        assert_ne!(host.agent_uid, 0);
        assert_eq!(host.owner, TrustedOwner::ROOT);
        assert_eq!(host.anchor, Path::new("/"));
        assert_eq!(host.policy_file, Path::new(POLICY_FILE));
    }

    #[test]
    fn numbers_out_of_bounds_are_refused() {
        let settings = |full_interval, timeout_seconds| {
            StageSettings::from(&VmSnapshotConfig {
                full_interval,
                timeout_seconds,
                ..VmSnapshotConfig::default()
            })
        };
        assert!(check_bounds(&settings(7, 1800)).is_ok());
        for (interval, timeout, named) in [
            (0, 1800, "interval"),
            (MAX_FULL_INTERVAL + 1, 1800, "interval"),
            (7, 0, "timeout"),
            (7, MAX_TIMEOUT_SECONDS + 1, "timeout"),
        ] {
            let error = check_bounds(&settings(interval, timeout)).unwrap_err();
            assert!(error.contains(named), "{error}");
        }
    }
}
