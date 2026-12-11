// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Hosts a run's power management logs in to over SSH without anybody at
//! hand to confirm their SSH host key: starting an agent before a backup,
//! stopping it or shutting the machine down after one. A host with no pinned
//! key is refused there just as everywhere else (see [`crate::ssh::host_keys`]),
//! so both the refusal and, at startup, every host that will be refused are
//! written to the Activity Log, where an admin learns to pin the key.

use std::fmt;

use shared::types::SystemEventType;
use sqlx::PgPool;
use tracing::warn;

use crate::{
    db::{
        self,
        ssh_host_keys::{PowerHostOwner, UnpinnedPowerHost},
    },
    error::ApiError,
    ssh::{SshError, host_keys::refusal_message},
};

/// Where host keys are pinned, for the entries below to point at.
const WHERE_TO_PIN: &str = "SSH host keys are pinned on System > SSH public key > Host keys";

/// An SSH step of a run's power management.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PowerStep {
    /// Starting the agent's service before a backup.
    StartAgent,
    /// Stopping the agent's service after a backup that started it.
    StopAgent,
    /// Shutting the machine down after a backup that woke it.
    ShutDown,
}

impl fmt::Display for PowerStep {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::StartAgent => write!(f, "start the agent on"),
            Self::StopAgent => write!(f, "stop the agent on"),
            Self::ShutDown => write!(f, "shut down"),
        }
    }
}

/// Records in the Activity Log that `step` on `host` was refused for its SSH
/// host key, under `owner`. Any other failure is left to the caller's own
/// log line: only a key can be fixed by an admin pinning something.
pub(crate) async fn report_refusal(
    pool: &PgPool,
    owner: PowerHostOwner,
    step: PowerStep,
    host: &str,
    error: &SshError,
) {
    let SshError::HostKey(scan) = error else {
        return;
    };
    let message = format!(
        "Could not {step} {host}: {}. {WHERE_TO_PIN}",
        refusal_message(scan)
    );
    if let Err(e) = record(pool, SystemEventType::SshHostKeyRefused, &owner, &message).await {
        warn!(error = %e, "failed to record a refused SSH host key");
    }
}

/// Records `message` under `owner`, unless the same entry is still waiting to
/// be acknowledged.
async fn record(
    pool: &PgPool,
    event_type: SystemEventType,
    owner: &PowerHostOwner,
    message: &str,
) -> Result<bool, ApiError> {
    let (hostname, repo_id) = match owner {
        PowerHostOwner::Agent(hostname) => (Some(hostname.as_str()), None),
        PowerHostOwner::Repository(repo_id) => (None, Some(*repo_id)),
    };
    db::insert_system_event_unless_outstanding(pool, event_type, hostname, repo_id, message).await
}

impl fmt::Display for UnpinnedPowerHost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            ssh_host, ssh_port, ..
        } = self;
        match &self.owner {
            PowerHostOwner::Agent(hostname) => {
                write!(f, "agent {hostname} ({ssh_host}:{ssh_port})")
            }
            PowerHostOwner::Repository(_) => write!(f, "repository host {ssh_host}:{ssh_port}"),
        }
    }
}

/// The Activity Log entry for `host`.
fn unpinned_message(host: &UnpinnedPowerHost) -> String {
    let steps = [
        host.starts_agent
            .then_some("start its agent before a backup"),
        host.shuts_down.then_some("shut it down after a backup"),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" and ");
    format!(
        "The {host} is set to have the server {steps} over SSH, but no SSH host key is pinned for \
         that address, so the server will refuse to log in to it. {WHERE_TO_PIN}"
    )
}

/// Warns at startup of every machine whose power settings log in to it over
/// SSH while its address has no pinned key, such as an agent host from before
/// keys were pinned: in the server log, and once in the Activity Log until it
/// is acknowledged. Never fails startup.
pub async fn warn_of_unpinned_hosts(pool: &PgPool) {
    if let Err(e) = report_unpinned_hosts(pool).await {
        warn!(error = %e, "failed to check which power-managed hosts have no pinned SSH host key");
    }
}

async fn report_unpinned_hosts(pool: &PgPool) -> Result<(), ApiError> {
    let hosts = db::ssh_host_keys::list_unpinned_power_hosts(pool).await?;
    if hosts.is_empty() {
        return Ok(());
    }
    let listed = hosts
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    warn!(
        hosts = %listed,
        "these hosts are started or shut down over SSH, but have no pinned SSH host key, so \
         those steps will be refused until a key is pinned on System > SSH public key > Host keys"
    );
    for host in &hosts {
        record(
            pool,
            SystemEventType::SshHostKeyUnpinned,
            &host.owner,
            &unpinned_message(host),
        )
        .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
