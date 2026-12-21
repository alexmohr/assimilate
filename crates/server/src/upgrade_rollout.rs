// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Upgrading many agents to the version the server carries, a few at a time.
//!
//! One rollout runs at a time, in memory: a server restart forgets it, and
//! the hosts it had not reached yet are simply not upgraded. Each host is
//! upgraded on its own, so one that fails never stops the others. A host
//! whose agent is offline, or busy with a backup, waits without holding one
//! of the rollout's slots.
//!
//! What upgrading a host means is up to an [`UpgradeDriver`]: the live one
//! ([`LiveDriver`]) asks the agent to update itself or deploys it over SSH,
//! and the tests use a fake one.

use std::{fmt, future::Future, time::Duration};

use shared::responses::{UpgradeHostState, UpgradeMethod};

mod live;
mod scheduler;
mod self_update;
#[cfg(test)]
mod self_update_tests;
mod store;
#[cfg(test)]
mod tests;

pub use live::LiveDriver;
pub use store::{Progress, RolloutError, UpgradeRollouts};

/// How long a rollout waits for an offline agent to connect, counted for each
/// host from the rollout's start or the host's last retry.
pub const LIFETIME: Duration = Duration::from_hours(24);
/// The most hosts a rollout upgrades at once.
pub const MAX_CONCURRENCY: u8 = 16;

/// What an agent answered to the server's request that it update itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SelfUpdateReply {
    /// The build passed the agent's checks and its host's updater has it.
    Staged {
        /// The version the signed build says it is.
        version: String,
    },
    /// The agent could not stage the build, saying why.
    Failed(String),
    /// The agent is too old to know the request.
    Unsupported,
}

/// Where and how to reach a host that is upgraded over SSH. The password is
/// held for the rollout only, and never logged.
#[derive(Clone, PartialEq, Eq)]
pub struct SshTarget {
    /// The SSH host.
    pub host: String,
    /// The SSH user.
    pub user: String,
    /// The SSH port.
    pub port: u16,
    /// The SSH password, also used for sudo; `None` uses the admin key.
    pub password: Option<String>,
}

impl fmt::Debug for SshTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SshTarget")
            .field("host", &self.host)
            .field("user", &self.user)
            .field("port", &self.port)
            .field("password", &self.password.as_ref().map(|_| "[REDACTED]"))
            .finish()
    }
}

/// One host of a rollout, checked and ready to go in.
#[derive(Debug, Clone)]
pub struct PlannedHost {
    /// The agent's id.
    pub agent_id: i64,
    /// The agent's hostname.
    pub hostname: String,
    /// The agent's domain.
    pub domain: Option<String>,
    /// The version it runs now.
    pub from_version: Option<String>,
    /// How it is upgraded.
    pub method: UpgradeMethod,
    /// Where to reach it, for [`UpgradeMethod::Ssh`].
    pub ssh: Option<SshTarget>,
    /// Whether it already runs the target version, so there is nothing to do.
    pub already_current: bool,
}

/// One host to upgrade now, handed to the [`UpgradeDriver`].
#[derive(Debug, Clone)]
pub struct UpgradeJob {
    /// The agent's id.
    pub agent_id: i64,
    /// The agent's hostname.
    pub hostname: String,
    /// The agent's domain.
    pub domain: Option<String>,
    /// The version it ran when the rollout started.
    pub from_version: Option<String>,
    /// How to upgrade it.
    pub method: UpgradeMethod,
    /// Where to reach it, for [`UpgradeMethod::Ssh`].
    pub ssh: Option<SshTarget>,
    /// The version to upgrade it to.
    pub target_version: String,
}

/// What a rollout needs from the rest of the server.
pub trait UpgradeDriver: Send + Sync + 'static {
    /// Whether the agent is connected.
    fn is_connected(&self, agent_id: i64) -> impl Future<Output = bool> + Send;
    /// Whether the agent is running a backup or another operation that its
    /// restart would cut short.
    fn is_busy(&self, agent_id: i64) -> impl Future<Output = bool> + Send;
    /// Upgrades one host, reporting its progress on `progress`. Returns why
    /// it failed.
    fn upgrade(
        &self,
        job: UpgradeJob,
        progress: Progress,
    ) -> impl Future<Output = Result<(), String>> + Send;
    /// The rollout changed in a way the UI shows.
    fn changed(&self);
}

/// Whether a host is being upgraded right now, and so holds a slot.
fn is_active(state: UpgradeHostState) -> bool {
    match state {
        UpgradeHostState::Fetching
        | UpgradeHostState::Installing
        | UpgradeHostState::Reconnecting => true,
        UpgradeHostState::Queued
        | UpgradeHostState::WaitingForBackup
        | UpgradeHostState::WaitingForConnection
        | UpgradeHostState::Done
        | UpgradeHostState::Failed
        | UpgradeHostState::Stopped => false,
    }
}
