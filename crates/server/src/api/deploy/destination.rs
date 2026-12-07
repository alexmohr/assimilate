// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Where a holder of **Upgrade Agent** may deploy an agent: only to the SSH
//! destination already recorded for it. A deploy uploads the agent's new
//! token to the host it connects to, so a free choice of host would hand that
//! token, and with it the agent's passphrases, to any machine the user picks.

use crate::{db, error::ApiError};

/// The SSH destinations recorded for an agent, each set by an admin or by an
/// admin's earlier deploy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct RecordedDestination {
    /// The hostname the agent is registered under, reached on port 22.
    hostname: String,
    /// The SSH host and port in the agent's power settings, if any.
    power: Option<(String, i32)>,
    /// The SSH user the agent was last deployed as.
    user: Option<String>,
}

impl From<&db::AgentRow> for RecordedDestination {
    fn from(agent: &db::AgentRow) -> Self {
        Self {
            hostname: agent.hostname.clone(),
            power: agent
                .ssh_host
                .clone()
                .filter(|host| !host.is_empty())
                .map(|host| (host, agent.ssh_port)),
            user: agent.last_ssh_user.clone(),
        }
    }
}

impl RecordedDestination {
    /// Whether `host`, `port` and `user` are a destination recorded for the
    /// agent. Hostnames are compared without regard to case.
    fn allows(&self, host: &str, port: u16, user: &str) -> bool {
        let registered = host.eq_ignore_ascii_case(&self.hostname) && port == 22;
        let configured = self.power.as_ref().is_some_and(|(power_host, power_port)| {
            host.eq_ignore_ascii_case(power_host) && i32::from(port) == *power_port
        });
        (registered || configured) && self.user.as_deref() == Some(user)
    }

    /// Refuses a destination that is not recorded for the agent.
    ///
    /// # Errors
    ///
    /// Returns [`ApiError::Forbidden`] naming what may be used instead.
    pub(super) fn require(&self, host: &str, port: u16, user: &str) -> Result<(), ApiError> {
        if self.allows(host, port, user) {
            return Ok(());
        }
        let Some(recorded_user) = &self.user else {
            return Err(ApiError::Forbidden(
                "this agent has not been deployed over SSH yet; only an admin can choose its \
                 first SSH host and user"
                    .to_owned(),
            ));
        };
        let hosts = self.power.as_ref().map_or_else(
            || format!("{} (port 22)", self.hostname),
            |(power_host, power_port)| {
                format!(
                    "{} (port 22) or {power_host} (port {power_port})",
                    self.hostname
                )
            },
        );
        Err(ApiError::Forbidden(format!(
            "only an admin can deploy to another SSH destination; deploy to {hosts} as \
             {recorded_user}"
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recorded(power: Option<(&str, i32)>, user: Option<&str>) -> RecordedDestination {
        RecordedDestination {
            hostname: "Web-01".to_owned(),
            power: power.map(|(host, port)| (host.to_owned(), port)),
            user: user.map(str::to_owned),
        }
    }

    #[test]
    fn the_registered_hostname_on_port_22_as_the_last_user_is_allowed() {
        let destination = recorded(None, Some("root"));

        assert!(destination.require("web-01", 22, "root").is_ok());
        assert!(destination.require("web-01", 2222, "root").is_err());
        assert!(destination.require("web-01", 22, "admin").is_err());
        assert!(destination.require("attacker.example", 22, "root").is_err());
    }

    #[test]
    fn the_power_settings_host_is_allowed_on_its_own_port() {
        let destination = recorded(Some(("10.0.0.5", 2222)), Some("borg"));

        assert!(destination.require("10.0.0.5", 2222, "borg").is_ok());
        assert!(destination.require("10.0.0.5", 22, "borg").is_err());
        assert!(destination.require("web-01", 22, "borg").is_ok());
    }

    #[test]
    fn a_refusal_names_the_destinations_that_may_be_used() {
        let destination = recorded(Some(("10.0.0.5", 2222)), Some("borg"));

        let refused = destination.require("evil", 22, "borg");

        assert!(
            matches!(refused, Err(ApiError::Forbidden(_))),
            "{refused:?}"
        );
        let message = format!("{refused:?}");
        assert!(message.contains("Web-01 (port 22)"), "{message}");
        assert!(message.contains("10.0.0.5 (port 2222)"), "{message}");
        assert!(message.contains("as borg"), "{message}");
    }

    #[test]
    fn an_agent_never_deployed_over_ssh_needs_an_admin_first() {
        let destination = recorded(None, None);

        let refused = destination.require("web-01", 22, "root");

        assert!(
            matches!(refused, Err(ApiError::Forbidden(_))),
            "{refused:?}"
        );
        assert!(
            format!("{refused:?}").contains("only an admin"),
            "{refused:?}"
        );
    }
}
