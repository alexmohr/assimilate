// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The host side of agent self-updates, which every deploy installs next to
//! the agent: a path unit that watches for a build the agent staged, and the
//! oneshot service it starts, which runs the agent binary's `apply-update` as
//! root to check the build again and install it.
//!
//! The deploy never writes anything under `/etc/assimilate`: the host's
//! policy, its hook scripts and the release key it pins belong to the host's
//! admin, and a server that could write them could lift every limit they set.

use super::SshError;

/// Where the updater service is installed.
pub(super) const SERVICE_PATH: &str = "/etc/systemd/system/assimilate-agent-update.service";
/// Where the path unit that starts it is installed.
pub(super) const PATH_UNIT_PATH: &str = "/etc/systemd/system/assimilate-agent-update.path";
/// The path unit, as `systemctl` names it.
pub(super) const PATH_UNIT_NAME: &str = "assimilate-agent-update.path";
/// Where the agent stages a build for the updater.
pub(super) const UPDATE_DIR: &str = "/var/lib/assimilate/update";

/// The updater service for an agent installed at `binary_path`, which the
/// deploy has already checked is a plain absolute path.
pub(super) fn service_unit(binary_path: &str) -> String {
    format!(
        "\
[Unit]
Description=Assimilate agent updater

[Service]
Type=oneshot
User=root
ExecStart={binary_path} apply-update
ExecStartPost=/bin/systemctl restart assimilate-agent.service
"
    )
}

/// The path unit that starts the updater once the agent asks for it.
pub(super) fn path_unit() -> String {
    format!(
        "\
[Unit]
Description=Watch for a staged Assimilate agent update

[Path]
PathExists={UPDATE_DIR}/request
Unit=assimilate-agent-update.service

[Install]
WantedBy=multi-user.target
"
    )
}

/// The virtual machine helper's service, on a host whose admin installed it.
const VM_HELPER_SERVICE_PATH: &str = "/etc/systemd/system/assimilate-agent-vm.service";

/// The command that has the agent at `binary_path` rewrite the units of the
/// host's virtual machine helper, if it has one. A deploy never installs the
/// helper: giving an agent without root one is for the host's admin.
pub(super) fn refresh_vm_helper_cmd(binary_path: &str) -> String {
    format!(
        "test ! -e {VM_HELPER_SERVICE_PATH} || {} install-vm-helper --refresh",
        super::shell_escape(binary_path)
    )
}

/// The account the agent runs as, which must own [`UPDATE_DIR`] to stage
/// builds in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Owner {
    user: String,
    group: Option<String>,
}

impl Owner {
    /// The account the agent `unit` runs as: its last `User=` and `Group=`
    /// in the `[Service]` section, root without a `User=`.
    ///
    /// # Errors
    ///
    /// Returns [`SshError::Exec`] for a user or group name that is not a
    /// plain account name, which never goes into a command.
    pub(super) fn of_unit(unit: &str) -> Result<Self, SshError> {
        let user = service_setting(unit, "User=");
        let group = service_setting(unit, "Group=");
        if let Some(name) = [user, group]
            .into_iter()
            .flatten()
            .find(|name| !is_account_name(name))
        {
            return Err(SshError::Exec(format!(
                "the host's assimilate-agent.service runs as {name:?}, which is not a plain user \
                 or group name; fix the unit's User= and Group="
            )));
        }
        Ok(Self {
            user: user.unwrap_or("root").to_owned(),
            group: group.map(str::to_owned),
        })
    }

    /// The command that creates [`UPDATE_DIR`], usable by this account only.
    pub(super) fn create_dir_cmd(&self) -> String {
        let group = self
            .group
            .as_deref()
            .map_or_else(String::new, |group| format!(" -g {group}"));
        format!("install -d -m 0700 -o {}{group} {UPDATE_DIR}", self.user)
    }
}

/// The value of the last `key` line in the unit's `[Service]` section.
fn service_setting<'a>(unit: &'a str, key: &str) -> Option<&'a str> {
    unit.lines()
        .map(str::trim)
        .scan(false, |in_service, line| {
            if line.starts_with('[') {
                *in_service = line.eq_ignore_ascii_case("[service]");
                return Some(None);
            }
            Some(in_service.then_some(line))
        })
        .flatten()
        .filter_map(|line| line.strip_prefix(key))
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .last()
}

/// Whether `name` is a user or group name safe to put in a command: what
/// `useradd` accepts, or a numeric id.
fn is_account_name(name: &str) -> bool {
    let mut chars = name.chars();
    let starts_well = chars
        .next()
        .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
    starts_well
        && name.len() <= 32
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_service_runs_the_agents_own_binary_and_restarts_the_agent() {
        let unit = service_unit("/opt/agent/assimilate-agent");

        assert!(unit.contains("Description=Assimilate agent updater\n"));
        assert!(unit.contains("Type=oneshot\n"));
        assert!(unit.contains("User=root\n"));
        assert!(unit.contains("ExecStart=/opt/agent/assimilate-agent apply-update\n"));
        assert!(unit.contains("ExecStartPost=/bin/systemctl restart assimilate-agent.service\n"));
    }

    #[test]
    fn the_path_unit_watches_for_a_staged_request() {
        let unit = path_unit();

        assert!(unit.contains("Description=Watch for a staged Assimilate agent update\n"));
        assert!(unit.contains("PathExists=/var/lib/assimilate/update/request\n"));
        assert!(unit.contains("Unit=assimilate-agent-update.service\n"));
        assert!(unit.contains("WantedBy=multi-user.target\n"));
    }

    #[test]
    fn an_agent_without_a_user_runs_as_root() {
        let owner = Owner::of_unit("[Service]\nExecStart=/usr/local/bin/assimilate-agent\n")
            .expect("owner");

        assert_eq!(
            owner.create_dir_cmd(),
            "install -d -m 0700 -o root /var/lib/assimilate/update"
        );
    }

    #[test]
    fn the_update_dir_belongs_to_the_agents_user_and_group() {
        let unit = "[Unit]\nUser=ignored\n[Service]\nUser=nobody\nUser=borg\nGroup=backup\n";

        let owner = Owner::of_unit(unit).expect("owner");

        assert_eq!(
            owner.create_dir_cmd(),
            "install -d -m 0700 -o borg -g backup /var/lib/assimilate/update"
        );
    }

    #[test]
    fn a_user_name_that_is_not_plain_never_reaches_a_command() {
        for unit in [
            "[Service]\nUser=borg; rm -rf /\n",
            "[Service]\nUser=$(id)\n",
            "[Service]\nUser=-o\n",
            "[Service]\nUser=borg\nGroup=a b\n",
            "[Service]\nUser=%i\n",
        ] {
            let refused = Owner::of_unit(unit);

            assert!(
                matches!(&refused, Err(SshError::Exec(message)) if message.contains("User=")),
                "{unit}: {refused:?}"
            );
        }
        assert!(Owner::of_unit(&format!("[Service]\nUser={}\n", "a".repeat(33))).is_err());
        assert!(Owner::of_unit("[Service]\nUser=1001\n").is_ok());
    }
}
