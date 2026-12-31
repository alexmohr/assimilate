// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! How the agent gets at the host's virtual machines. Snapshots need root:
//! an agent that is root takes them itself, any other asks the host's
//! virtual machine helper to.

use shared::host_policy::VmHelperStatus;
#[cfg(target_os = "linux")]
use shared::{
    host_policy::{POLICY_FILE, VM_HELPER_SOCKET},
    vm::VmBuildRequest,
};

#[cfg(target_os = "linux")]
use crate::vm_helper::client::VmHelperClient;

/// How the agent gets at the host's virtual machines.
#[derive(Debug, Clone, Default)]
pub enum VmAccess {
    /// It runs `virsh` and `qemu-img` itself.
    #[default]
    InProcess,
    /// It asks the host's helper, which runs as root.
    #[cfg(target_os = "linux")]
    Helper(VmHelperClient),
    /// It cannot: it is not root, and the host has no helper.
    #[cfg(target_os = "linux")]
    Unavailable,
}

/// Why nothing can be done about a host's virtual machines, and what to
/// install to change that.
#[cfg(target_os = "linux")]
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error(
    "this agent does not run as root, and this host has no virtual machine helper \
     ({VM_HELPER_SOCKET} is missing): set vm_staging_dir and vm_domains in {POLICY_FILE}, run \
     `sudo assimilate-agent install-vm-helper --user {}` on the host, and restart the agent",
    AgentUser(nix::unistd::geteuid())
)]
pub struct NoVmHelper;

/// The user the agent runs as, by name if it has one.
#[cfg(target_os = "linux")]
struct AgentUser(nix::unistd::Uid);

#[cfg(target_os = "linux")]
impl std::fmt::Display for AgentUser {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match nix::unistd::User::from_uid(self.0) {
            Ok(Some(user)) => f.write_str(&user.name),
            Ok(None) | Err(_) => write!(f, "{}", self.0),
        }
    }
}

impl VmAccess {
    /// How this process gets at this host's virtual machines.
    #[cfg(target_os = "linux")]
    pub async fn of_this_host() -> Self {
        let socket = std::path::Path::new(VM_HELPER_SOCKET);
        let has_socket = tokio::fs::try_exists(socket).await.unwrap_or(false);
        Self::choose(
            nix::unistd::geteuid().is_root(),
            has_socket.then(|| VmHelperClient::new(socket.to_owned())),
        )
    }

    /// How this process gets at this host's virtual machines. Only Linux
    /// has a helper.
    #[cfg(not(target_os = "linux"))]
    pub fn of_this_host() -> std::future::Ready<Self> {
        std::future::ready(Self::InProcess)
    }

    #[cfg(target_os = "linux")]
    fn choose(root: bool, helper: Option<VmHelperClient>) -> Self {
        if root {
            Self::InProcess
        } else {
            helper.map_or(Self::Unavailable, Self::Helper)
        }
    }

    /// What the agent tells the server about it.
    #[must_use]
    pub fn status(&self) -> VmHelperStatus {
        match self {
            Self::InProcess => VmHelperStatus::NotNeeded,
            #[cfg(target_os = "linux")]
            Self::Helper(_) => VmHelperStatus::Ready,
            #[cfg(target_os = "linux")]
            Self::Unavailable => VmHelperStatus::Missing,
        }
    }
}

/// Why the agent leaves building a restored domain to an admin on the host. A
/// definition can hand the machine any file or device of the host, so where
/// the server may not have those, an admin has to see it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum BuildsByHand {
    /// The virtual machine helper does not build one either.
    #[cfg(target_os = "linux")]
    #[error("this agent does not run as root")]
    NotRoot,
    #[error(
        "this host's policy ({}) only restores files into its staging directory, and a virtual \
         machine is built outside it",
        shared::host_policy::POLICY_FILE
    )]
    StagedRestores,
}

/// The answer to `request` where an admin builds the machine: `why`, with the
/// command that does it.
pub fn build_refusal(why: BuildsByHand, request: &VmBuildRequest) -> String {
    use shared::vm::VmBuildAction;

    let action = match request.action {
        VmBuildAction::FilesOnly => " --files-only",
        VmBuildAction::Define => "",
        VmBuildAction::DefineAndStart => " --start",
    };
    format!(
        "{why}, so an admin builds the virtual machine on the host: sudo assimilate-agent \
         build-vm --source {} --name {} --image-dir {}{action}",
        quote(&request.source_dir),
        quote(&request.name),
        quote(&request.image_dir),
    )
}

/// `text` as one word of a shell command.
fn quote(text: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '_' | '-');
    if !text.is_empty() && text.chars().all(plain) {
        text.to_owned()
    } else {
        format!("'{}'", text.replace('\'', "'\\''"))
    }
}

#[cfg(target_os = "linux")]
#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use shared::vm::VmBuildAction;

    use super::*;

    #[test]
    fn only_an_agent_without_root_needs_the_helper() {
        let helper = || Some(VmHelperClient::new(PathBuf::from("/run/vm.sock")));

        let status = |root, helper| VmAccess::choose(root, helper).status();

        assert_eq!(status(true, helper()), VmHelperStatus::NotNeeded);
        assert_eq!(status(true, None), VmHelperStatus::NotNeeded);
        assert_eq!(status(false, helper()), VmHelperStatus::Ready);
        assert_eq!(status(false, None), VmHelperStatus::Missing);
        assert_eq!(VmAccess::default().status(), VmHelperStatus::NotNeeded);
    }

    #[tokio::test]
    async fn this_host_is_asked_who_runs_the_agent() {
        let status = VmAccess::of_this_host().await.status();

        assert_eq!(
            status == VmHelperStatus::NotNeeded,
            nix::unistd::geteuid().is_root()
        );
    }

    #[test]
    fn a_missing_helper_is_answered_with_what_to_install() {
        let message = NoVmHelper.to_string();

        for part in [
            "/run/assimilate/vm.sock",
            "vm_staging_dir",
            "/etc/assimilate/policy.toml",
            "install-vm-helper --user ",
        ] {
            assert!(message.contains(part), "{message}");
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_user_without_a_name_is_shown_by_number() {
        let user = |uid| AgentUser(nix::unistd::Uid::from_raw(uid)).to_string();
        assert_eq!(user(0), "root");
        assert_eq!(user(3_999_999_999), "3999999999");
    }

    #[test]
    fn a_refused_build_names_the_command_an_admin_runs() {
        let command = |action| {
            let request = VmBuildRequest {
                source_dir: "/var/lib/assimilate/restore/web 01".to_owned(),
                name: "it's".to_owned(),
                image_dir: "/var/lib/libvirt/images".to_owned(),
                action,
            };
            build_refusal(BuildsByHand::NotRoot, &request)
        };

        let define = command(VmBuildAction::Define);
        assert!(define.starts_with("this agent does not run as root, so an admin builds"));
        assert!(
            define.ends_with(
                "sudo assimilate-agent build-vm --source '/var/lib/assimilate/restore/web 01' \
                 --name 'it'\\''s' --image-dir /var/lib/libvirt/images"
            ),
            "{define}"
        );
        assert!(command(VmBuildAction::FilesOnly).ends_with(" --files-only"));
        assert!(command(VmBuildAction::DefineAndStart).ends_with(" --start"));
    }
}
