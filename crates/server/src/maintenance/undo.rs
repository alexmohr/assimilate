// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Undoing deletes on an append-only repository.
//!
//! Over an append-only connection borg only pretends to delete: the
//! repository's files still hold everything. Undoing goes back to the
//! transaction before the deletes by moving the files written since aside. It
//! needs no borg and no shell on the host, only SFTP with the maintenance
//! key. The files stay on the host for a while, so an undo can be undone too.

pub mod plan;

use std::time::Duration;

use plan::Plan;
use shared::{
    append_only::UndoState,
    borg::rollback::{BorgDirs, RepoRollback},
    protocol::RepoOpKind,
    time::{SignedDuration, Timestamp},
};
use tokio::sync::OwnedMutexGuard;

use super::{
    LOCK_WAIT_SECS, Repo, broadcast_op,
    deleted_data::stored,
    gone_from, next_run, reconcile_listing,
    store::{Store, unreachable_files},
};
use crate::{
    AppState,
    api::{helpers, repos},
    borg::isolated_env,
    db::{
        self,
        undo_deletes::{NewUndoRun, UndoRunRow},
    },
    error::ApiError,
};

/// How long the files an undo moved aside are kept.
const KEEP_FILES: SignedDuration = SignedDuration::from_hours(30 * 24);

/// When removing old files is tried again after it failed.
const RETRY_REMOVAL: SignedDuration = SignedDuration::from_hours(24);

/// How long to wait for a borg that is using the repository.
const LOCK_WAIT: Duration = Duration::from_mins(1);

/// What an undo cut short by a restart says.
const INTERRUPTED: &str = "The server restarted while the repository was being changed. It may be \
                           locked and between two states; put it back to get out of that.";

/// The folder in the repository's directory an undo moves files to.
fn folder(undo_id: i64) -> String {
    format!("assimilate-undo-{undo_id}")
}

/// Ends undos a restart cut short, so an admin can put the repository back.
pub async fn fail_interrupted(state: &AppState) {
    match db::undo_deletes::fail_interrupted_undo_runs(&state.pool, INTERRUPTED).await {
        Ok(0) => {}
        Ok(runs) => tracing::warn!(runs, "undoing deletes was interrupted by a restart"),
        Err(e) => tracing::error!(error = %e, "failed to look for interrupted undos"),
    }
}

/// The repository's latest undo, if its files are still on the host.
///
/// # Errors
///
/// Returns [`ApiError::Conflict`] if there is none, or it is still running.
pub async fn with_files(state: &AppState, repo_id: i64) -> Result<UndoRunRow, ApiError> {
    db::undo_deletes::latest_undo_run(&state.pool, repo_id)
        .await?
        .filter(|run| run.files_kept_until.is_some() && run.state != UndoState::Running)
        .ok_or_else(|| {
            ApiError::Conflict("no files of an undo are set aside for this repository".to_owned())
        })
}

/// Refuses to plan another undo while one that failed has files set aside:
/// the repository has to be put back first.
///
/// # Errors
///
/// Returns [`ApiError::Conflict`] in that case.
pub async fn ensure_none_unfinished(state: &AppState, repo_id: i64) -> Result<(), ApiError> {
    let unfinished = db::undo_deletes::latest_undo_run(&state.pool, repo_id)
        .await?
        .is_some_and(|run| match run.state {
            UndoState::Running => true,
            UndoState::Failed => run.files_kept_until.is_some(),
            UndoState::Done | UndoState::PutBack => false,
        });
    if unfinished {
        return Err(ApiError::Conflict(
            "an earlier undo did not finish; put the repository back first".to_owned(),
        ));
    }
    Ok(())
}

/// Starts carrying out `plan` in the background. `lock` is the repository's,
/// and is held until the end.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the undo cannot be recorded; nothing
/// starts then.
pub async fn start(
    state: &AppState,
    lock: OwnedMutexGuard<()>,
    repo_id: i64,
    plan: Plan,
    requested_by: &str,
) -> Result<(), ApiError> {
    let run = NewUndoRun {
        repo_id,
        requested_by,
        target_transaction: stored(plan.target.transaction)?,
        last_transaction: stored(plan.last_transaction)?,
        restored_archives: &plan.restored,
        lost_archives: &plan.lost,
        borg_repository_id: &plan.repository_id,
        manifest_timestamp: &plan.target.manifest_timestamp,
    };
    let keep_until = Timestamp::now().saturating_add(KEEP_FILES);
    let undo_id = db::undo_deletes::start_undo_run(&state.pool, &run, keep_until).await?;
    let shared_state = state.clone();
    let work = Box::pin(async move {
        let ended = roll_back(&shared_state, repo_id, undo_id, &plan).await;
        finish(&shared_state, repo_id, undo_id, &ended).await;
    });
    in_background(state, lock, repo_id, requested_by, work).await;
    Ok(())
}

/// Starts putting the repository back as it was before `run`, in the
/// background. `lock` is the repository's, and is held until the end.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if that cannot be recorded; nothing starts
/// then.
pub async fn start_putting_back(
    state: &AppState,
    lock: OwnedMutexGuard<()>,
    repo_id: i64,
    run: UndoRunRow,
    requested_by: &str,
) -> Result<(), ApiError> {
    db::undo_deletes::restart_undo_run(&state.pool, run.id).await?;
    let shared_state = state.clone();
    let work = Box::pin(async move {
        let ended = put_back(&shared_state, repo_id, &run).await;
        finish(&shared_state, repo_id, run.id, &ended).await;
    });
    in_background(state, lock, repo_id, requested_by, work).await;
    Ok(())
}

/// Runs `work` as the repository's operation.
async fn in_background(
    state: &AppState,
    lock: OwnedMutexGuard<()>,
    repo_id: i64,
    actor: &str,
    work: impl Future<Output = ()> + Send + 'static,
) {
    let actor = actor.to_owned();
    state
        .repo_op_tracker
        .set(repo_id, RepoOpKind::UndoDeletes, actor.clone(), None)
        .await;
    broadcast_op(state, repo_id).await;
    let state = state.clone();
    state
        .background_task_tracker
        .clone()
        .spawn_tracked(async move {
            let _lock = lock;
            work.await;
            let now = Timestamp::now();
            if let Err(e) =
                db::update_repo_last_op(&state.pool, repo_id, RepoOpKind::UndoDeletes, now, &actor)
                    .await
            {
                tracing::warn!(repo_id, error = %e, "failed to persist last_op for an undo");
            }
            state.repo_op_tracker.clear(repo_id).await;
            broadcast_op(&state, repo_id).await;
            state
                .ui_broadcast
                .send(shared::protocol::ServerToUi::DataChanged);
        });
}

/// How an undo, or putting it back, ended.
struct Ended {
    state: UndoState,
    detail: Option<String>,
    /// Whether files are set aside on the host now.
    files_kept: bool,
}

impl Ended {
    fn failed(detail: String, files_kept: bool) -> Self {
        Self {
            state: UndoState::Failed,
            detail: Some(detail),
            files_kept,
        }
    }
}

async fn finish(state: &AppState, repo_id: i64, undo_id: i64, ended: &Ended) {
    tracing::info!(
        repo_id,
        undo_id,
        state = %ended.state,
        detail = ?ended.detail,
        "undoing deletes ended"
    );
    if let Err(e) = db::undo_deletes::finish_undo_run(
        &state.pool,
        undo_id,
        ended.state,
        ended.detail.as_deref(),
        ended.files_kept,
    )
    .await
    {
        tracing::error!(repo_id, undo_id, error = %e, "failed to record how an undo ended");
    }
    // The agents only learn of an undo that worked, from its record. Told
    // before the lock is released, so no backup starts without.
    helpers::push_config_to_all_agents(state).await;
}

/// Goes back to the plan's transaction and checks the result. If anything is
/// wrong, the repository is put back as it was.
async fn roll_back(state: &AppState, repo_id: i64, undo_id: i64, plan: &Plan) -> Ended {
    let store = match open_unchanged(state, repo_id, plan).await {
        Ok(store) => store,
        Err(e) => return Ended::failed(format!("Nothing was changed: {e}"), false),
    };
    let result = async {
        let transaction = plan.target.transaction;
        let layout = store.layout().await?;
        store
            .set_aside(&layout, transaction, &folder(undo_id))
            .await?;
        store.unlock().await
    }
    .await
    .map_err(|e| unreachable_files(&e));
    // Not kept open: borg reads the whole repository next, to index it.
    drop(store);
    let rolled_back = result.is_ok();
    let result = match result {
        Ok(()) => settle(state, repo_id, undo_id, plan).await,
        Err(e) => Err(e),
    };
    let Err(e) = result else {
        return Ended {
            state: UndoState::Done,
            detail: None,
            files_kept: true,
        };
    };
    tracing::error!(repo_id, undo_id, error = %e, "undoing deletes failed");
    let transaction = plan.target.transaction;
    match move_back(state, repo_id, undo_id, transaction, rolled_back).await {
        Ok(()) => Ended::failed(format!("The repository was put back as it was: {e}"), false),
        Err(put_back) => Ended::failed(
            format!("{e}. The repository could not be put back as it was either: {put_back}"),
            true,
        ),
    }
}

/// Connects to the repository and locks it, unless something was written
/// since the plan was made.
async fn open_unchanged(state: &AppState, repo_id: i64, plan: &Plan) -> Result<Store, ApiError> {
    let store = Store::connect(state, repo_id).await?;
    store
        .lock(LOCK_WAIT)
        .await
        .map_err(|e| unreachable_files(&e))?;
    let changed = store
        .layout()
        .await
        .map(|layout| layout.last_transaction() != Some(plan.last_transaction));
    match changed {
        Ok(false) => Ok(store),
        Ok(true) => {
            release(&store, repo_id).await;
            Err(ApiError::Conflict(
                "the repository was written to in the meantime".to_owned(),
            ))
        }
        Err(e) => {
            release(&store, repo_id).await;
            Err(unreachable_files(&e))
        }
    }
}

async fn release(store: &Store, repo_id: i64) {
    if let Err(e) = store.unlock().await {
        tracing::error!(repo_id, error = %e, "could not release borg's lock on the repository");
    }
}

/// Checks that the repository, which was just rolled back, is what the plan
/// said and can be read, and brings Assimilate's records in line with it.
async fn settle(state: &AppState, repo_id: i64, undo_id: i64, plan: &Plan) -> Result<(), ApiError> {
    let repo = Repo::open(state, repo_id).await?;
    let env = isolated_env(&repo.env);
    let dirs = BorgDirs::from_env(|name| {
        env.iter()
            .find_map(|(key, value)| (key.as_str() == name).then(|| value.into()))
    });
    let rollback = RepoRollback {
        id: undo_id,
        repository_id: plan.repository_id.clone(),
        manifest_timestamp: plan.target.manifest_timestamp.clone(),
    };
    dirs.accept(&rollback).await.map_err(|e| {
        ApiError::Internal(format!(
            "the server's borg would refuse the repository: {e}"
        ))
    })?;

    let listed = repo.list().await?;
    if !listed.missing_from(&plan.target.listing).is_empty()
        || !plan.target.listing.missing_from(&listed).is_empty()
    {
        return Err(ApiError::Internal(
            "the repository does not list the archives it should".to_owned(),
        ));
    }
    read_one(&repo, repo_id, plan).await?;

    let pool = &state.pool;
    let gone: Vec<String> = plan
        .lost
        .iter()
        .filter(|name| !listed.contains(name))
        .cloned()
        .collect();
    db::delete_archive_records_by_names(pool, repo_id, &gone).await?;
    db::repo_copies::forget_undone(pool, repo_id, &plan.lost).await?;
    let known = db::list_archive_names_for_repo(pool, repo_id).await?;
    let disappeared = gone_from(pool, repo_id, &known, &listed).await?;
    reconcile_listing(pool, repo_id, &listed, &disappeared).await?;
    db::undo_deletes::clear_deleted_data(pool, repo_id).await?;
    let target = stored(plan.target.transaction)?;
    let scanned = db::undo_deletes::get_scanned(pool, repo_id)
        .await?
        .filter(|scanned| scanned.transaction <= target);
    db::undo_deletes::set_scanned(pool, repo_id, scanned.as_ref()).await?;
    if db::append_only::list_vanished(pool, repo_id)
        .await?
        .is_empty()
    {
        let next = next_run(state, repo_id, Timestamp::now()).await;
        db::append_only::resume_maintenance(pool, repo_id, next).await?;
    }
    refresh_archives(state, repo_id).await;
    Ok(())
}

/// Reads one archive through, the smallest one that came back.
async fn read_one(repo: &Repo<'_>, repo_id: i64, plan: &Plan) -> Result<(), ApiError> {
    let mut candidates = plan.restored.clone();
    if candidates.is_empty() {
        candidates = plan.target.listing.names().into_iter().collect();
        candidates.sort();
    }
    let smallest =
        db::undo_deletes::smallest_archive(&repo.state.pool, repo_id, &candidates).await?;
    let Some(archive) = smallest.or_else(|| candidates.into_iter().next()) else {
        return Ok(());
    };
    let args = [
        "extract".to_owned(),
        "--dry-run".to_owned(),
        "--lock-wait".to_owned(),
        LOCK_WAIT_SECS.to_owned(),
        format!("{}::{archive}", repo.url),
    ];
    repo.run_ok(&format!("archive {archive} cannot be read"), &args)
        .await
        .map(drop)
}

/// Refreshes the list of archives. What matters is recorded already, so a
/// failure is only logged.
async fn refresh_archives(state: &AppState, repo_id: i64) {
    if let Err(e) = repos::sync_existing_archives(
        &state.pool,
        &state.encryption_key,
        repo_id,
        &state.ui_broadcast,
        &state.background_task_tracker,
        &state.task_registry,
    )
    .await
    {
        tracing::warn!(repo_id, error = %e, "archive list refresh after an undo failed");
    }
    repos::clear_import_progress_state(&state.pool, &state.ui_broadcast, repo_id).await;
}

/// Moves the files undo `undo_id` set aside back to where they were, unless
/// a backup was written since, which would be lost. That is only looked at
/// once borg's lock is held: until then, another backup may start.
///
/// If the repository was `rolled_back` completely, anything after
/// `transaction` is such a backup. If not, it may also be what the undo left
/// in place, and only files that would be overwritten tell.
async fn move_back(
    state: &AppState,
    repo_id: i64,
    undo_id: i64,
    transaction: u64,
    rolled_back: bool,
) -> Result<(), ApiError> {
    let store = Store::connect(state, repo_id).await?;
    let folder = folder(undo_id);
    let written_since = async {
        store.lock(LOCK_WAIT).await?;
        // The lock stays if this fails: nothing may write to a repository
        // between two states.
        let layout = store.layout().await?;
        let mut written_since = rolled_back && layout.has_segments_after(transaction);
        if !written_since && store.has_folder(&folder).await? {
            written_since = store.would_overwrite(&layout, &folder).await?;
            if !written_since {
                store.put_back(transaction, &folder).await?;
            }
        }
        store.unlock().await?;
        Ok(written_since)
    }
    .await
    .map_err(|e| unreachable_files(&e))?;
    if written_since {
        return Err(ApiError::Conflict(
            "it was written to since the deletes were undone".to_owned(),
        ));
    }
    Ok(())
}

async fn put_back(state: &AppState, repo_id: i64, run: &UndoRunRow) -> Ended {
    match try_put_back(state, repo_id, run).await {
        Ok(()) => Ended {
            state: UndoState::PutBack,
            detail: None,
            files_kept: false,
        },
        // An undo that worked is still in place.
        Err(ApiError::Conflict(e)) if run.state == UndoState::Done => Ended {
            state: UndoState::Done,
            detail: Some(format!("The repository cannot be put back: {e}")),
            files_kept: true,
        },
        Err(e) => Ended::failed(format!("The repository could not be put back: {e}"), true),
    }
}

async fn try_put_back(state: &AppState, repo_id: i64, run: &UndoRunRow) -> Result<(), ApiError> {
    let transaction =
        u64::try_from(run.target_transaction).map_err(|e| ApiError::Internal(e.to_string()))?;
    let rolled_back = run.state == UndoState::Done;
    move_back(state, repo_id, run.id, transaction, rolled_back).await?;
    // What is gone again is recorded as such, but the admin knows: it is what
    // they asked for.
    refresh_archives(state, repo_id).await;
    db::undo_deletes::take_unreported(&state.pool, repo_id)
        .await
        .map(drop)
}

/// Removes the files the undo `run` set aside. If it did not finish, the
/// repository is left as it is and unlocked.
///
/// # Errors
///
/// Returns an error if the host cannot be reached or a file not removed.
pub async fn remove_files(state: &AppState, repo_id: i64, undo_id: i64) -> Result<(), ApiError> {
    let store = Store::connect(state, repo_id).await?;
    let folder = folder(undo_id);
    async {
        store.lock(LOCK_WAIT).await?;
        let removed = if store.has_folder(&folder).await? {
            store.remove_folder(&folder).await
        } else {
            Ok(())
        };
        store.unlock().await?;
        removed
    }
    .await
    .map_err(|e| unreachable_files(&e))?;
    db::undo_deletes::set_files_kept_until(&state.pool, undo_id, None).await?;
    tracing::info!(repo_id, undo_id, "removed the files an undo had set aside");
    Ok(())
}

/// Removes the files of undos that are old enough, on repositories nothing
/// else is using.
pub async fn remove_old_files(state: &AppState) {
    let due = match db::undo_deletes::list_files_to_remove(&state.pool, Timestamp::now()).await {
        Ok(due) => due,
        Err(e) => {
            tracing::error!(error = %e, "failed to look for old files of undos");
            return;
        }
    };
    for (undo_id, repo_id) in due {
        let Some(lock) = state.repo_lock.try_acquire(repo_id).await else {
            continue;
        };
        let work = state.clone();
        state.background_task_tracker.spawn_tracked(async move {
            let _lock = lock;
            if let Err(e) = remove_files(&work, repo_id, undo_id).await {
                tracing::warn!(repo_id, undo_id, error = %e, "old files of an undo stay for now");
                let later = Timestamp::now().saturating_add(RETRY_REMOVAL);
                if let Err(e) =
                    db::undo_deletes::set_files_kept_until(&work.pool, undo_id, Some(later)).await
                {
                    tracing::error!(repo_id, undo_id, error = %e, "failed to postpone that");
                }
            }
            work.ui_broadcast
                .send(shared::protocol::ServerToUi::DataChanged);
        });
    }
}

#[cfg(test)]
mod tests;
