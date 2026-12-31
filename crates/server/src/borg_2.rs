// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! What borg 2 repositories need of agents and hosts, and what is refused for
//! them.

use std::time::Duration;

use shared::{
    borg::{
        Borg1Feature, CommandLine,
        repo_version::{NoBorg2, NotWithBorg2, runs_borg_2},
    },
    protocol::ServerToAgent,
    provider::{HostProvider, RemoteBorg},
};
use sqlx::PgPool;

use crate::{AppState, config_assembler, db, error::ApiError, ws::registry::AgentRegistry};

/// How long an agent that has just connected has to say that it has borg 2,
/// which it does right after its `Hello`.
const REPORT_WAIT: Duration = Duration::from_secs(5);
const REPORT_POLL: Duration = Duration::from_millis(100);

impl From<NotWithBorg2> for ApiError {
    fn from(refusal: NotWithBorg2) -> Self {
        Self::Conflict(refusal.to_string())
    }
}

/// Refuses `feature` for a borg 2 repository.
///
/// # Errors
///
/// Returns [`ApiError::Conflict`] naming the feature if `repo_id` is a borg 2
/// repository, [`ApiError::NotFound`] if there is none, or
/// [`ApiError::Database`] if the query fails.
pub async fn check_feature(
    pool: &PgPool,
    repo_id: i64,
    feature: Borg1Feature,
) -> Result<(), ApiError> {
    Ok(feature.check(db::get_repo_borg_version(pool, repo_id).await?)?)
}

/// Checks that the server can run borg of `version`, and that a host can keep
/// a repository of it that `ssh_user` logs in for. `provider` is that of a
/// host not known yet.
///
/// # Errors
///
/// Returns [`ApiError::Conflict`] if it cannot, or [`ApiError::Database`] if a
/// query fails.
pub async fn check_host(
    pool: &PgPool,
    version: CommandLine,
    ssh_host: &str,
    ssh_user: &str,
    provider: HostProvider,
) -> Result<(), ApiError> {
    if version == CommandLine::V1 {
        return Ok(());
    }
    crate::borg::check_borg_2()
        .await
        .map_err(|e| ApiError::Conflict(format!("on the server: {e}")))?;
    let host = db::repo_hosts::find_repo_host_by_name(pool, ssh_host).await?;
    let provider = host.as_ref().map_or(provider, |host| host.provider);
    if !provider.keeps(version) {
        return Err(ApiError::Conflict(format!(
            "{provider} hosts cannot keep borg 2 repositories"
        )));
    }
    let append_only = match host {
        Some(host) => db::append_only::get_login(pool, host.id, ssh_user).await?,
        None => None,
    };
    append_only.map_or(Ok(()), |_| Ok(Borg1Feature::AppendOnly.check(version)?))
}

/// Why an agent cannot be given a job for a borg 2 repository.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("agent '{hostname}' cannot use the repository: {reason}")]
pub struct AgentWithoutBorg2 {
    hostname: String,
    reason: NoBorg2,
}

impl From<AgentWithoutBorg2> for ApiError {
    fn from(error: AgentWithoutBorg2) -> Self {
        Self::Conflict(error.to_string())
    }
}

/// Whether the agent can open a repository of `version`: anyone's can open a
/// borg 1.x one, and says itself what is wrong with its borg. An agent that
/// is too old to know borg 2 never reports one.
///
/// # Errors
///
/// Returns [`AgentWithoutBorg2`] if the repository is a borg 2 one and the
/// connected agent has no borg 2.
pub async fn agent_can_open(
    registry: &AgentRegistry,
    agent_id: i64,
    hostname: &str,
    version: CommandLine,
) -> Result<(), AgentWithoutBorg2> {
    if version == CommandLine::V1 || !registry.is_connected(agent_id).await {
        return Ok(());
    }
    let reported = async {
        loop {
            if let Some(status) = registry.borg_2(agent_id).await {
                return status;
            }
            tokio::time::sleep(REPORT_POLL).await;
        }
    };
    let status = tokio::time::timeout(REPORT_WAIT, reported).await.ok();
    runs_borg_2(status.as_ref()).map_err(|reason| AgentWithoutBorg2 {
        hostname: hostname.to_owned(),
        reason,
    })
}

/// [`agent_can_open`] for repository `repo_id`.
///
/// # Errors
///
/// Returns [`ApiError::Conflict`] if the agent cannot open it, or
/// [`ApiError::Database`] if a query fails.
pub async fn check_agent(
    state: &AppState,
    agent_id: i64,
    hostname: &str,
    repo_id: i64,
) -> Result<(), ApiError> {
    let version = db::get_repo_borg_version(&state.pool, repo_id).await?;
    Ok(agent_can_open(&state.registry, agent_id, hostname, version).await?)
}

/// [`config_assembler::config_message`] with the repositories the agent has
/// the borg for. An agent too old to know borg 2 could not read the others.
///
/// # Errors
///
/// As [`config_assembler::config_message`].
pub async fn config_message(
    pool: &PgPool,
    registry: &AgentRegistry,
    encryption_key: &[u8; 32],
    agent_id: i64,
) -> Result<ServerToAgent, ApiError> {
    let mut message = config_assembler::config_message(pool, encryption_key, agent_id).await?;
    if let ServerToAgent::ConfigUpdate(update) = &mut message
        && runs_borg_2(registry.borg_2(agent_id).await.as_ref()).is_err()
    {
        update
            .config
            .repos
            .retain(|repo| RemoteBorg::repo_version(repo.remote_borg) == CommandLine::V1);
    }
    Ok(message)
}

#[cfg(test)]
mod tests;
