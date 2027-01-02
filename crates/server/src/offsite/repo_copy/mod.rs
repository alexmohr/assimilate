// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Copies of a repository's archives in another repository.
//!
//! borg 1.x cannot send archives from one repository to another, and copying
//! the repository's directory would leave two repositories with one id and one
//! key, which borg forbids to write to. So each archive is read out of the
//! source and written to the target, both by the server; see [`transfer`].
//!
//! A run copies one archive at a time and lets both repositories go in
//! between, so a long first copy does not keep backups waiting. What was
//! copied is remembered by the id an archive has in the source: the target
//! keeps to its own retention, and what that deletes does not come back.
//!
//! The server's backups of itself are left out: the target may be open to
//! people who may not read them, and has no record that it holds any.

mod transfer;

#[cfg(test)]
mod tests;

use shared::{
    protocol::{RepoOpKind, ServerToUi},
    server_backup::holds_server_backup,
    time::Timestamp,
};

use self::transfer::{Archive, End, StepError};
use super::broadcast_op;
use crate::{
    AppState, archive_index,
    db::{
        self,
        repo_copies::{self, RepoCopyRow},
    },
    error::ApiError,
    maintenance,
    notifications::EventType,
    repo_lock::CopyClaim,
    repo_op_tracker::RepoOpGuard,
    ws::post_backup_sync,
};

/// Why a run did not leave every archive in the target.
#[derive(Debug, thiserror::Error)]
enum RunError {
    #[error("the copy was turned off, or goes to another repository now")]
    Reconfigured,
    #[error(transparent)]
    Step(#[from] StepError),
    #[error("archives left out: {count}. The newest of them is {name}: {error}")]
    LeftOut {
        count: usize,
        name: String,
        error: StepError,
    },
}

impl From<ApiError> for RunError {
    fn from(error: ApiError) -> Self {
        Self::Step(error.into())
    }
}

/// Starts copying in the background. Returns `false` if the repository is
/// being copied already: that run also takes archives added meanwhile.
#[must_use]
pub fn start(state: &AppState, repo_id: i64, actor: String) -> bool {
    let Some(claim) = state.repo_lock.claim_copy(repo_id) else {
        return false;
    };
    let runner = state.clone();
    state
        .background_task_tracker
        .spawn_tracked(async move { run(&runner, repo_id, &actor, claim).await });
    true
}

fn trigger(state: &AppState, repo_id: i64, actor: &str) {
    if !start(state, repo_id, actor.to_owned()) {
        tracing::debug!(repo_id, actor, "the archives are being copied already");
    }
}

/// Copies the repository's new archives after a backup, if its settings say
/// so. Expects the backup to have let go of the repository.
pub async fn after_backup(state: &AppState, repo_id: i64) {
    match repo_copies::get(&state.pool, repo_id).await {
        Ok(Some(RepoCopyRow {
            enabled: true,
            after_backup: true,
            ..
        })) => {
            trigger(state, repo_id, "backup");
        }
        Ok(_) => {}
        Err(e) => {
            tracing::warn!(repo_id, error = %e, "could not look for a repository copy to run");
        }
    }
}

pub(super) async fn start_due(state: &AppState) -> Result<(), ApiError> {
    for due in repo_copies::list_due(&state.pool, Timestamp::now()).await? {
        let next = maintenance::next_cron_run(state, &due.cron_expression).await;
        repo_copies::set_next_run(&state.pool, due.repo_id, next).await?;
        trigger(state, due.repo_id, "scheduler");
    }
    Ok(())
}

pub(super) async fn report_behind(state: &AppState) -> Result<(), ApiError> {
    let behind = repo_copies::claim_behind(&state.pool, Timestamp::now()).await?;
    super::notify_behind(state, behind, "the copy in another repository").await;
    Ok(())
}

/// What a run did so far.
#[derive(Default)]
struct Progress {
    copied: Vec<String>,
    /// By the archive's id in the source, in the order they were tried.
    failed: Vec<(String, String, StepError)>,
}

/// Whether anything is left to copy after a step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    More,
    Done,
}

async fn run(state: &AppState, repo_id: i64, actor: &str, claim: CopyClaim) {
    state.ui_broadcast.send(ServerToUi::DataChanged);
    match repo_copies::get(&state.pool, repo_id).await {
        Ok(Some(settings)) => {
            copy_all(state, (repo_id, settings.target_repo_id), actor, claim).await;
        }
        Ok(None) => {}
        Err(e) => tracing::error!(repo_id, error = %e, "could not start a repository copy"),
    }
    state.ui_broadcast.send(ServerToUi::DataChanged);
}

/// Copies archive after archive until none is left, then records how it went.
async fn copy_all(state: &AppState, pair: (i64, i64), actor: &str, claim: CopyClaim) {
    let (repo_id, target_repo_id) = pair;
    let mut progress = Progress::default();
    loop {
        let locks = state.repo_lock.acquire_both(repo_id, target_repo_id).await;
        let ops = [
            mark(state, repo_id, actor).await,
            mark(state, target_repo_id, actor).await,
        ];
        let step = step(state, pair, &mut progress).await;
        let more = matches!(step, Ok(Step::More));
        if !more {
            finish(state, pair, actor, step.map(|_| Timestamp::now()), progress).await;
            // While both repositories are still locked: a backup that adds an
            // archive from here on finds no run it could rely on.
            drop(claim);
            unmark(state, pair, ops).await;
            drop(locks);
            return;
        }
        unmark(state, pair, ops).await;
        drop(locks);
    }
}

async fn mark(state: &AppState, repo_id: i64, actor: &str) -> RepoOpGuard {
    let op = state
        .repo_op_tracker
        .set_guarded(
            repo_id,
            RepoOpKind::RepoCopy,
            actor.to_owned(),
            state.task_registry.clone(),
        )
        .await;
    op.begin().await;
    broadcast_op(state, repo_id).await;
    op
}

async fn unmark(state: &AppState, (repo_id, target_repo_id): (i64, i64), ops: [RepoOpGuard; 2]) {
    for op in ops {
        op.clear_now().await;
    }
    broadcast_op(state, repo_id).await;
    broadcast_op(state, target_repo_id).await;
}

/// Copies the newest archive the target does not have yet. An archive that
/// cannot be copied is noted and does not keep the others from it.
async fn step(
    state: &AppState,
    pair: (i64, i64),
    progress: &mut Progress,
) -> Result<Step, RunError> {
    let (repo_id, target_repo_id) = pair;
    let pool = &state.pool;
    repo_copies::get(pool, repo_id)
        .await?
        .filter(|settings| settings.target_repo_id == target_repo_id)
        .ok_or(RunError::Reconfigured)?;

    let source = End::open(state, repo_id).await?;
    let target = End::open(state, target_repo_id).await?;
    let listed = source.list().await?;
    let in_target = target.list().await?;
    let there = target.drop_leftovers(in_target.clone()).await?;

    let ids: Vec<String> = listed.iter().map(|a| a.id.as_str().to_owned()).collect();
    repo_copies::forget_gone(pool, repo_id, &ids).await?;
    let copied = repo_copies::copied(pool, repo_id).await?;
    let missing: Vec<&Archive> = listed
        .iter()
        .filter(|a| {
            !a.is_leftover()
                && !holds_server_backup(&a.name)
                && !copied.iter().any(|id| id == a.id.as_str())
        })
        .collect();

    let (present, missing): (Vec<&Archive>, Vec<&Archive>) = missing
        .into_iter()
        .partition(|a| there.iter().any(|b| a.same_as(b)));
    for archive in present {
        repo_copies::record_copied(pool, pair, &archive.id, &archive.name).await?;
    }

    let next = missing
        .into_iter()
        .rfind(|a| !progress.failed.iter().any(|(id, ..)| id == a.id.as_str()));
    let Some(archive) = next else {
        return Ok(Step::Done);
    };
    let result = if there.iter().any(|b| b.name == archive.name) {
        Err(StepError::NameTaken)
    } else {
        transfer::copy(&source, &target, archive, &in_target).await
    };
    match result {
        Ok(()) => {
            repo_copies::record_copied(pool, pair, &archive.id, &archive.name).await?;
            tracing::info!(repo_id, target_repo_id, archive = %archive.name, "archive copied");
            progress.copied.push(archive.name.clone());
        }
        Err(e) => {
            tracing::error!(
                repo_id, target_repo_id, archive = %archive.name, error = %e, "archive not copied"
            );
            progress
                .failed
                .push((archive.id.as_str().to_owned(), archive.name.clone(), e));
        }
    }
    Ok(Step::More)
}

/// Lists the target anew if it got archives, then records and reports how the
/// run ended.
async fn finish(
    state: &AppState,
    (repo_id, target_repo_id): (i64, i64),
    actor: &str,
    ended: Result<Timestamp, RunError>,
    progress: Progress,
) {
    if !progress.copied.is_empty() {
        post_backup_sync::sync(state, target_repo_id, None).await;
        index(state, target_repo_id, progress.copied).await;
    }
    let count = progress.failed.len();
    let ended = match (ended, progress.failed.into_iter().next()) {
        (Ok(_), Some((_, name, error))) => Err(RunError::LeftOut { count, name, error }),
        (ended, _) => ended,
    };
    let recorded = match ended {
        Ok(synced_at) => repo_copies::record_success(&state.pool, repo_id, synced_at).await,
        // An admin's doing, and no outcome of the settings that are there now.
        Err(e @ RunError::Reconfigured) => {
            tracing::info!(repo_id, target_repo_id, reason = %e, "repository copy stopped");
            Ok(())
        }
        Err(e) => {
            tracing::error!(repo_id, target_repo_id, error = %e, "repository copy failed");
            let error = e.to_string();
            maintenance::send_repo_alert(state, repo_id, EventType::OffsiteCopyFailed, &error)
                .await;
            repo_copies::record_failure(&state.pool, repo_id, &error).await
        }
    };
    let last_op = db::update_repo_last_op(
        &state.pool,
        repo_id,
        RepoOpKind::RepoCopy,
        Timestamp::now(),
        actor,
    );
    if let Err(e) = recorded.and(last_op.await) {
        tracing::warn!(repo_id, error = %e, "could not record a repository copy");
    }
}

/// Queues the copies for the file search, as a sync does for archives it
/// finds.
async fn index(state: &AppState, repo_id: i64, names: Vec<String>) {
    for name in names {
        let queued = archive_index::ensure_indexed(
            state.pool.clone(),
            state.encryption_key,
            repo_id,
            name,
            state.repo_lock.clone(),
            &state.background_task_tracker,
            state.task_registry.clone(),
        );
        if let Err(e) = queued.await {
            tracing::warn!(repo_id, error = %e, "could not queue a copied archive for indexing");
        }
    }
}
