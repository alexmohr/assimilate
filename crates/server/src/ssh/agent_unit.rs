// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The systemd unit a deploy installs for the agent, and where it puts the
//! binary. A host that already has a unit keeps it: its own settings stay,
//! the server sets only the variables it owns, and the binary goes where the
//! unit starts it from. A host without one gets the default unit and path.
//! The unit is never taken from the request, so nobody who may only deploy
//! agents can make the host run a command of their choosing as root.

use super::{
    SshError, UNIT_PATH, UnitEnvironment, default_unit_content, inject_env_vars, redact_agent_token,
};

/// Where the agent binary is installed on a host without a unit of its own.
pub(super) const DEFAULT_INSTALL_PATH: &str = "/usr/local/bin/assimilate-agent";

/// The unit a deploy installs and the path it installs the binary to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct AgentUnit {
    /// The unit file's contents.
    pub(super) content: String,
    /// Where the binary goes: the path the unit starts.
    pub(super) binary_path: String,
}

impl AgentUnit {
    /// The unit for a host whose current unit is `existing` (`None` for a
    /// host without one), with the server's variables set to `env`.
    ///
    /// # Errors
    ///
    /// Returns [`SshError::Exec`] for an existing unit that starts nothing the
    /// deploy can install the agent to.
    pub(super) fn plan(
        existing: Option<&str>,
        env: &UnitEnvironment<'_>,
    ) -> Result<Self, SshError> {
        let Some(existing) = existing.filter(|unit| !unit.trim().is_empty()) else {
            return Ok(Self {
                content: default_unit_content(DEFAULT_INSTALL_PATH, env),
                binary_path: DEFAULT_INSTALL_PATH.to_owned(),
            });
        };
        let binary_path = exec_path(existing).ok_or_else(|| {
            SshError::Exec(
                "the host's assimilate-agent.service has no ExecStart= naming an absolute path to \
                 install the agent to; fix the unit or remove it to get the default one"
                    .to_owned(),
            )
        })?;
        tracing::debug!(unit = %redact_agent_token(existing), "keeping the host's agent unit");
        Ok(Self {
            content: inject_env_vars(existing, env),
            binary_path: binary_path.to_owned(),
        })
    }
}

/// Whether the host has a unit, from the exit status of `test -e` on
/// [`UNIT_PATH`]: `test` exits 1 for a path that is not there, and anything
/// but that or success means the host could not tell.
///
/// # Errors
///
/// Returns [`SshError::Exec`] with the host's reason when the check failed.
pub(super) fn unit_exists(exit_code: u32, stderr: &str) -> Result<bool, SshError> {
    match exit_code {
        0 => Ok(true),
        1 => Ok(false),
        code => Err(SshError::Exec(format!(
            "could not check whether {UNIT_PATH} exists (exit {code}): {}",
            stderr.trim()
        ))),
    }
}

/// The unit `cat` printed from [`UNIT_PATH`], which exists. A unit that
/// cannot be read, or is empty, must not be replaced by the default one: the
/// host's own settings would be lost without anybody being told.
///
/// # Errors
///
/// Returns [`SshError::Exec`] when `cat` failed, with the host's reason, or
/// printed nothing.
pub(super) fn unit_content(
    exit_code: u32,
    stdout: String,
    stderr: &str,
) -> Result<String, SshError> {
    if exit_code != 0 {
        return Err(SshError::Exec(format!(
            "could not read the host's {UNIT_PATH} (exit {exit_code}): {}; fix its permissions or \
             remove it to get the default unit",
            stderr.trim()
        )));
    }
    if stdout.trim().is_empty() {
        return Err(SshError::Exec(format!(
            "the host's {UNIT_PATH} is empty; fix the unit or remove it to get the default one"
        )));
    }
    Ok(stdout)
}

/// The program the unit's last `ExecStart=` starts, if it is an absolute path
/// made of characters a path can safely hold. systemd's prefixes (`-`, `@`,
/// `:`, `+`, `!`) are not part of it. An empty `ExecStart=` clears every
/// earlier one, as in systemd, so a unit whose last `ExecStart=` is empty
/// starts nothing.
fn exec_path(unit: &str) -> Option<&str> {
    let command = unit
        .lines()
        .filter_map(|line| line.trim().strip_prefix("ExecStart="))
        .map(str::trim)
        .next_back()
        .filter(|value| !value.is_empty())?
        .trim_start_matches(['-', '@', ':', '+', '!']);
    let path = command.split_whitespace().next()?;
    let safe = path.starts_with('/')
        && path
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '_' | '-' | '+'));
    safe.then_some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ENV: UnitEnvironment<'static> = UnitEnvironment {
        server_url: "wss://backup.example",
        server_key: "S3rverKey=",
        agent_hostname: "web-01",
    };

    #[test]
    fn a_host_without_a_unit_gets_the_default_one() {
        for existing in [None, Some(""), Some("  \n")] {
            let unit = AgentUnit::plan(existing, &ENV).expect("planned");

            assert_eq!(unit.binary_path, DEFAULT_INSTALL_PATH);
            assert_eq!(
                unit.content,
                default_unit_content(DEFAULT_INSTALL_PATH, &ENV)
            );
        }
    }

    #[test]
    fn a_hosts_own_unit_is_kept_and_its_binary_path_used() {
        let existing = "[Service]\nUser=borg\nSupplementaryGroups=1006\nExecStart=/opt/agent/bin \
                        --verbose\nEnvironment=BORG_AGENT_TOKEN=old\n";

        let unit = AgentUnit::plan(Some(existing), &ENV).expect("planned");

        assert_eq!(unit.binary_path, "/opt/agent/bin");
        assert!(unit.content.contains("User=borg"), "{}", unit.content);
        assert!(
            unit.content.contains("SupplementaryGroups=1006"),
            "{}",
            unit.content
        );
        assert!(unit.content.contains("ExecStart=/opt/agent/bin --verbose"));
        assert!(
            unit.content
                .contains("BORG_SERVER_URL=wss://backup.example")
        );
        assert!(
            unit.content
                .contains("EnvironmentFile=/etc/assimilate-agent.env")
        );
        assert!(
            !unit.content.contains("BORG_AGENT_TOKEN=old"),
            "{}",
            unit.content
        );
    }

    #[test]
    fn the_last_exec_start_counts_and_its_prefixes_are_dropped() {
        assert_eq!(
            exec_path("ExecStart=/old\nExecStart=\nExecStart=-/usr/bin/agent run\n"),
            Some("/usr/bin/agent")
        );
        assert_eq!(
            exec_path("ExecStart=+@/srv/agent agent"),
            Some("/srv/agent")
        );
    }

    #[test]
    fn an_empty_exec_start_clears_the_earlier_ones() {
        assert_eq!(exec_path("ExecStart=/a\nExecStart=\n"), None);
        assert_eq!(exec_path("ExecStart=/a\nExecStart=  \n"), None);
    }

    #[test]
    fn a_unit_whose_exec_starts_were_cleared_is_refused() {
        let refused = AgentUnit::plan(Some("[Service]\nExecStart=/a\nExecStart=\n"), &ENV);

        assert!(
            matches!(&refused, Err(SshError::Exec(message)) if message.contains("ExecStart=")),
            "{refused:?}"
        );
    }

    #[test]
    fn blanks_before_an_exec_start_prefix_are_allowed() {
        assert_eq!(
            exec_path("ExecStart= -/usr/bin/agent run\n"),
            Some("/usr/bin/agent")
        );
        assert_eq!(
            exec_path("ExecStart=\t+@/srv/agent agent"),
            Some("/srv/agent")
        );
    }

    #[test]
    fn a_unit_is_there_only_when_test_says_so() {
        assert!(unit_exists(0, "").expect("checked"));
        assert!(!unit_exists(1, "").expect("checked"));

        let failed = unit_exists(2, "test: missing argument\n");

        assert!(
            matches!(&failed, Err(SshError::Exec(message))
                if message.contains("exit 2") && message.contains("test: missing argument")),
            "{failed:?}"
        );
    }

    #[test]
    fn a_unit_that_was_read_is_returned_whole() {
        let unit = "[Service]\nExecStart=/opt/agent\n";

        assert_eq!(unit_content(0, unit.to_owned(), "").expect("read"), unit);
    }

    #[test]
    fn a_unit_that_cannot_be_read_stops_the_deploy_with_the_hosts_reason() {
        let refused = unit_content(1, String::new(), "cat: unit: Permission denied\n");

        assert!(
            matches!(&refused, Err(SshError::Exec(message))
                if message.contains("exit 1") && message.contains("Permission denied")),
            "{refused:?}"
        );
    }

    #[test]
    fn an_empty_unit_stops_the_deploy() {
        for empty in ["", " \n"] {
            let refused = unit_content(0, empty.to_owned(), "");

            assert!(
                matches!(&refused, Err(SshError::Exec(message)) if message.contains("is empty")),
                "{refused:?}"
            );
        }
    }

    #[test]
    fn a_unit_that_starts_no_installable_path_is_refused() {
        for existing in [
            "[Service]\nType=simple\n",
            "[Service]\nExecStart=agent\n",
            "[Service]\nExecStart=/opt/my;rm agent\n",
            "[Service]\nExecStart=/opt/$(id)\n",
        ] {
            let refused = AgentUnit::plan(Some(existing), &ENV);

            assert!(
                matches!(&refused, Err(SshError::Exec(message)) if message.contains("ExecStart=")),
                "{existing}: {refused:?}"
            );
        }
    }
}
