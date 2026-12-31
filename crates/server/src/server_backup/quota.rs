// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Storage quotas and the server's backup of itself.
//!
//! No agent reports these backups, so the server measures the repository
//! itself, and that measurement alone decides. A quota whose action stops
//! backups keeps the server's out of the repository for as long as it is
//! breached: they have no schedule of their own that could be disabled.

use std::collections::HashMap;

use shared::{server_backup::ServerBackupQuotaBlock, types::QuotaAction};

use super::HOSTNAME;
use crate::{
    AppState,
    api::repos::measure_repo_size,
    db::{
        self,
        quota::{QuotaStatus, RepoQuota},
        server_backup::DestinationRow,
        server_quota::ServerQuota,
    },
    error::ApiError,
    quota_enforcement::{QuotaEvidence, QuotaScope, enforce_quota_action_in_scope},
    ws::handler::quota::{
        dispatch_quota_breach_notification, repo_quota_message, server_quota_message,
    },
};

/// The enabled quotas a backup into one repository counts against.
struct Quotas {
    repo: Option<RepoQuota>,
    host: Option<ServerQuota>,
}

impl Quotas {
    async fn of(state: &AppState, repo_id: i64) -> Result<Self, ApiError> {
        let ssh_host = db::get_repo_ssh_host(&state.pool, repo_id).await?;
        let repo = db::quota::get_quota(&state.pool, repo_id).await?;
        let host = db::server_quota::get_server_quota(&state.pool, &ssh_host).await?;
        Ok(Self {
            repo: repo.filter(|quota| quota.enabled),
            host: host.filter(|quota| quota.enabled),
        })
    }
}

/// A quota the last measurement is over.
struct Breach {
    /// Whose quota it is.
    quota: ServerBackupQuotaBlock,
    /// The host the quota is for, if it is a host's.
    ssh_host: Option<String>,
    status: QuotaStatus,
    action: QuotaAction,
    /// The size that is over the quota.
    size: i64,
}

impl Breach {
    fn stops_backups(&self) -> bool {
        match self.action {
            QuotaAction::BlockBackups | QuotaAction::DisableSchedule => true,
            QuotaAction::NotifyOnly => false,
        }
    }

    fn message(&self, repo_name: &str) -> String {
        self.ssh_host.as_ref().map_or_else(
            || repo_quota_message(self.status, repo_name, self.size),
            |ssh_host| server_quota_message(self.status, ssh_host, self.size),
        )
    }
}

/// The quotas the repository's last measured size is over.
async fn breaches(state: &AppState, repo_id: i64) -> Result<Vec<Breach>, ApiError> {
    let quotas = Quotas::of(state, repo_id).await?;
    let mut breaches = Vec::new();
    if let Some(quota) = quotas.repo {
        let size = db::quota::measured_deduplicated_size(&state.pool, repo_id).await?;
        let status = quota.status(size);
        breaches.extend(quota.action_for(status).map(|action| Breach {
            quota: ServerBackupQuotaBlock::Repository,
            ssh_host: None,
            status,
            action,
            size,
        }));
    }
    if let Some(quota) = quotas.host {
        let host = &quota.ssh_host;
        let size = db::server_quota::total_deduplicated_size_for_ssh_host(&state.pool, host, None);
        let size = size.await?;
        let status = quota.status(size);
        breaches.extend(quota.action_for(status).map(|action| Breach {
            quota: ServerBackupQuotaBlock::Host,
            ssh_host: Some(quota.ssh_host),
            status,
            action,
            size,
        }));
    }
    Ok(breaches)
}

/// The same, but none, with a warning in the log, if they cannot be read: a
/// backup too many is better than none.
async fn readable_breaches(state: &AppState, repo_id: i64) -> Vec<Breach> {
    breaches(state, repo_id)
        .await
        .inspect_err(|error| {
            tracing::warn!(repo_id, %error, "could not check a server backup's storage quotas");
        })
        .unwrap_or_default()
}

/// Which quota keeps the server's backups out of the repository now, if any.
pub(super) async fn block(state: &AppState, repo_id: i64) -> Option<ServerBackupQuotaBlock> {
    readable_breaches(state, repo_id)
        .await
        .iter()
        .find(|breach| breach.stops_backups())
        .map(|breach| breach.quota)
}

/// Measures the repository after a backup, if a quota counts it.
pub(super) async fn measure(
    state: &AppState,
    repo_id: i64,
    url: &str,
    env: &HashMap<String, String>,
) {
    match Quotas::of(state, repo_id).await {
        Ok(Quotas {
            repo: None,
            host: None,
        }) => {}
        Ok(_) => measure_repo_size(state, url, env, repo_id).await,
        Err(error) => {
            tracing::warn!(repo_id, %error, "could not read a server backup's storage quotas");
        }
    }
}

/// Notifies about each quota the backup just made is over, and stops the
/// agents' schedules a `block_backups` covers. `disable_schedule` is about the
/// backup that crossed the threshold, which is the server's own: [`block`]
/// stops that one.
pub(super) async fn act_on_breaches(state: &AppState, destination: &DestinationRow) {
    let (repo_id, repo) = (destination.repo_id, &destination.name);
    for breach in readable_breaches(state, repo_id).await {
        let message = breach.message(repo);
        tracing::warn!(%repo, %message, "a server backup is over a storage quota");
        let status = breach.status;
        dispatch_quota_breach_notification(state, HOSTNAME, None, repo, repo_id, status, message);
        let scope = breach
            .ssh_host
            .as_deref()
            .map_or(QuotaScope::Repo(repo_id), QuotaScope::SshHost);
        match breach.action {
            QuotaAction::BlockBackups => {
                let measured = QuotaEvidence::Measured;
                enforce_quota_action_in_scope(state, scope, None, breach.action, measured).await;
            }
            QuotaAction::DisableSchedule | QuotaAction::NotifyOnly => {}
        }
    }
}
