// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! What besides a run may still need a machine a run woke.
//!
//! Maintenance, undoing deletes, mounts, offsite copies and restores take no
//! hold on a machine: none of them wakes one. They can still be busy on it
//! when the run that woke it ends, so the last hold is only released once
//! they are done - see [`PowerSessionTracker::keep_while_in_use`].

use shared::{protocol::RepoOpKind, time::Timestamp};
use sqlx::PgPool;
use tracing::warn;

use super::{HoldOwner, PowerHostKey, PowerSessionTracker};
use crate::{
    RepoLock,
    db::{self, power_holds::PowerHoldRow},
    error::ApiError,
    repo_jobs,
    repo_op_tracker::RepoOpTracker,
};

/// Where the server keeps track of what uses its repositories.
#[derive(Clone, Default)]
pub(super) struct RepoUse {
    pub(super) ops: RepoOpTracker,
    pub(super) locks: RepoLock,
}

impl RepoUse {
    /// Whether something is running on `repo_id`, or waiting to. `own` is the
    /// repository of the run asking, whose lock that run may still hold.
    async fn is_busy(&self, repo_id: i64, own: Option<i64>) -> bool {
        if self.locks.queued(repo_id).await > 0 {
            return true;
        }
        let op = self.ops.get(repo_id).await;
        if own == Some(repo_id) {
            return op.is_some_and(|op| !belongs_to_a_run(&op.kind));
        }
        op.is_some() || self.locks.is_held(repo_id).await
    }
}

/// Whether an operation is a run itself, which holds its machines anyway.
fn belongs_to_a_run(kind: &RepoOpKind) -> bool {
    match kind {
        RepoOpKind::AgentBackup | RepoOpKind::AgentCheck | RepoOpKind::AgentVerify => true,
        RepoOpKind::ServerSync
        | RepoOpKind::BreakLock
        | RepoOpKind::DeleteArchive
        | RepoOpKind::CompactRepo
        | RepoOpKind::Maintenance
        | RepoOpKind::Mount
        | RepoOpKind::RestoreTest
        | RepoOpKind::ServerBackup
        | RepoOpKind::OffsiteCopy
        | RepoOpKind::UndoDeletes
        | RepoOpKind::RepoCopy => false,
    }
}

impl PowerSessionTracker {
    /// Whether anything but a run needs the machine `key` names. `own` is the
    /// repository of the run asking, if it still holds that one's lock. A
    /// machine that cannot be checked counts as in use: leaving it on for
    /// longer does less harm than shutting it down under a restore.
    pub(super) async fn is_in_use(
        &self,
        pool: &PgPool,
        key: PowerHostKey,
        own: Option<i64>,
    ) -> bool {
        self.find_use(pool, key, own).await.unwrap_or_else(|e| {
            warn!(?key, error = %e, "failed to check what still uses a machine");
            true
        })
    }

    async fn find_use(
        &self,
        pool: &PgPool,
        key: PowerHostKey,
        own: Option<i64>,
    ) -> Result<bool, ApiError> {
        if repo_jobs::need_host(pool, key).await? {
            return Ok(true);
        }
        let PowerHostKey::RepoHost(host_id) = key else {
            return Ok(false);
        };
        for repo in db::repo_hosts::list_repos_on_host(pool, host_id).await? {
            if self.repo_use.is_busy(repo.id, own).await {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Takes the hold `owner` just gave up on `key` again if something else
    /// still uses that machine, and returns whether it did. The hold is then
    /// released by [`release_orphaned_holds`](super::release_orphaned_holds)
    /// once the machine is free, with the credit in `flags`
    /// (`(woke, started_agent)`).
    pub(super) async fn keep_while_in_use(
        &self,
        pool: &PgPool,
        key: PowerHostKey,
        owner: HoldOwner<'_>,
        own_repo: Option<i64>,
        flags: (bool, bool),
    ) -> bool {
        if !self.is_in_use(pool, key, own_repo).await {
            return false;
        }
        let (woke, started_agent) = flags;
        self.reserve(key, owner).await;
        self.record_outcome(key, woke, started_agent).await;
        tracing::info!(
            ?key,
            run_id = owner.run_id,
            "something else still uses the machine; leaving it on until that is done"
        );
        self.keep_orphans(vec![PowerHoldRow {
            run_id: owner.run_id.to_owned(),
            agent_id: owner.agent_id,
            repo_id: owner.repo_id,
            key,
            woke,
            started_agent,
            created_at: Timestamp::now(),
        }])
        .await;
        true
    }
}
