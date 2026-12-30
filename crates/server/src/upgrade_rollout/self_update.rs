// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Asking one agent to update itself and waiting until it runs the new
//! version. The agent fetches the signed build, checks it and hands it to its
//! host's updater, which checks it again, installs it and restarts the agent;
//! a Windows agent installs it itself. The server only relays the build.

use std::{future::Future, time::Duration};

use shared::{protocol::ServerToAgent, responses::UpgradeHostState};
use tokio::{sync::oneshot, time::Instant};

use super::{Progress, SelfUpdateReply};
use crate::{
    AgentRegistry, PendingAgentUpdates,
    api::deploy::run::{Presence, is_restarted_agent, presence},
};

/// How long an agent has to hand the build to its updater.
pub(super) const STAGE_TIMEOUT: Duration = Duration::from_mins(5);
/// How long the updated agent has to come back.
pub(super) const RECONNECT_TIMEOUT: Duration = Duration::from_mins(3);
/// How often the server looks for it.
pub(super) const RECONNECT_POLL: Duration = Duration::from_millis(500);

/// Why an agent's update of itself failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(super) enum SelfUpdateError {
    #[error("the agent is not connected")]
    NotConnected,
    #[error("{0}")]
    Refused(String),
    #[error("this agent is too old to update itself; upgrade it over SSH once")]
    TooOld,
    #[error(
        "the agent did not hand the update to its host's updater within {} minutes",
        minutes(*.0)
    )]
    NotStaged(Duration),
    #[error(
        "the agent did not come back within {} minutes of staging the update; check the \
         updater's log on the host (journalctl -u assimilate-agent-update, or on Windows \
         C:\\ProgramData\\Assimilate\\agent\\agent.log)",
        minutes(*.0)
    )]
    NotReconnected(Duration),
    #[error(
        "the agent came back running {running}, not {target}: the host's updater did not install \
         the build"
    )]
    WrongVersion { running: String, target: String },
}

/// Whether two versions name the same release: the build's `+sha` suffix,
/// which the agent drops when it checks the signed version, is ignored.
fn same_version(a: &str, b: &str) -> bool {
    let release = |version: &str| version.split('+').next().unwrap_or(version).to_owned();
    release(a) == release(b)
}

fn minutes(duration: Duration) -> u64 {
    duration.as_secs().checked_div(60).unwrap_or_default()
}

/// Reads the version an agent last reported.
pub(super) trait AgentVersions: Send + Sync {
    /// The version `agent_id` reported when it last connected.
    fn version(&self, agent_id: i64) -> impl Future<Output = Option<String>> + Send;
}

impl AgentVersions for sqlx::PgPool {
    async fn version(&self, agent_id: i64) -> Option<String> {
        crate::db::get_agent_by_id(self, agent_id)
            .await
            .ok()
            .and_then(|agent| agent.agent_version)
    }
}

/// How long each step may take.
#[derive(Debug, Clone, Copy)]
pub(super) struct Timeouts {
    pub(super) stage: Duration,
    pub(super) reconnect: Duration,
    pub(super) poll: Duration,
}

impl Default for Timeouts {
    fn default() -> Self {
        Self {
            stage: STAGE_TIMEOUT,
            reconnect: RECONNECT_TIMEOUT,
            poll: RECONNECT_POLL,
        }
    }
}

/// What a self-update talks to.
pub(super) struct Agent<'a, V> {
    pub(super) registry: &'a AgentRegistry,
    pub(super) pending: &'a PendingAgentUpdates,
    pub(super) versions: &'a V,
    pub(super) id: i64,
}

/// Asks the agent to update itself to `target` and waits until it runs it,
/// reporting each step on `progress`.
pub(super) async fn update<V: AgentVersions>(
    agent: &Agent<'_, V>,
    target: &str,
    timeouts: Timeouts,
    progress: &Progress,
) -> Result<(), SelfUpdateError> {
    let before = presence(agent.registry, agent.id).await;
    if before == Presence::Absent {
        return Err(SelfUpdateError::NotConnected);
    }
    let request_id = uuid::Uuid::new_v4().to_string();
    let (tx, rx) = oneshot::channel();
    agent.pending.insert(request_id.clone(), agent.id, tx).await;
    let request = ServerToAgent::UpdateAgent {
        request_id: request_id.clone(),
        version: target.to_owned(),
    };
    if agent.registry.send_to(agent.id, request).await.is_err() {
        agent.pending.remove(&request_id).await;
        return Err(SelfUpdateError::NotConnected);
    }
    progress.set(UpgradeHostState::Fetching);
    let reply = tokio::time::timeout(timeouts.stage, rx).await;
    agent.pending.remove(&request_id).await;
    match reply {
        Ok(Ok(SelfUpdateReply::Staged { .. })) => {}
        Ok(Ok(SelfUpdateReply::Failed(error))) => return Err(SelfUpdateError::Refused(error)),
        Ok(Ok(SelfUpdateReply::Unsupported)) => return Err(SelfUpdateError::TooOld),
        Ok(Err(_)) | Err(_) => return Err(SelfUpdateError::NotStaged(timeouts.stage)),
    }
    progress.set(UpgradeHostState::Installing);
    wait_for_new_version(agent, &before, target, timeouts, progress).await
}

/// Waits for the agent to come back as a new process running `target`. The
/// server records the version an agent reports before it registers the
/// connection, so a new process that reports another version ends the wait at
/// once: its version will not change until it restarts again.
async fn wait_for_new_version<V: AgentVersions>(
    agent: &Agent<'_, V>,
    before: &Presence,
    target: &str,
    timeouts: Timeouts,
    progress: &Progress,
) -> Result<(), SelfUpdateError> {
    let started = Instant::now();
    loop {
        let now = presence(agent.registry, agent.id).await;
        if now == Presence::Absent {
            progress.set(UpgradeHostState::Reconnecting);
        }
        if is_restarted_agent(before, &now, started.elapsed())
            && let Some(running) = agent.versions.version(agent.id).await
        {
            return if same_version(&running, target) {
                Ok(())
            } else {
                Err(SelfUpdateError::WrongVersion {
                    running,
                    target: target.to_owned(),
                })
            };
        }
        if started.elapsed() >= timeouts.reconnect {
            return Err(SelfUpdateError::NotReconnected(timeouts.reconnect));
        }
        tokio::time::sleep(timeouts.poll).await;
    }
}
