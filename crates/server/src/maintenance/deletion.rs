// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Carrying out the archive deletions users ask for on an append-only
//! repository, once their waiting time is over.
//!
//! The queue in the database decides what is left to do. A deletion waits on
//! it for as long as the repository says, so that one nobody wanted can be
//! taken back. After that it is due, and [`run_due`] hands it to a run. A run
//! takes the repository's lock before it reads what is due. So the first run
//! deletes everything that is due by then with a single compact, and the runs
//! behind it find nothing left.
//!
//! Such a run looks before it writes and has the storage take a snapshot if
//! maintenance is set to, exactly like the full one, but leaves the check, the
//! retention and the schedule to it.

use shared::{
    append_only::{MaintenanceOutcome, MaintenanceRunKind},
    notifications::EventType,
    protocol::{RepoOpKind, ServerToUi},
    time::Timestamp,
};
use sqlx::PgPool;

use super::{alert_unless_ok, broadcast_op, execute_and_record};
use crate::{AppState, api::archives::enqueue_deletion, db, error::ApiError};

/// Who is named as running the deletions that come due by themselves.
const SCHEDULER: &str = "scheduler";

/// Why a due deletion waits while maintenance is stopped. It still holds once
/// maintenance is resumed, which does not start a run.
const STOPPED: &str = "Maintenance is stopped until an admin has looked into it, so nothing was \
                       written. Once it is resumed, the next run deletes the archive.";

/// Carries out every deletion that has come due since the last time.
pub async fn run_due(state: &AppState) {
    let due = match db::append_only::list_repos_with_due_deletions(&state.pool).await {
        Ok(due) => due,
        Err(e) => {
            tracing::error!(error = %e, "failed to list the archive deletions that are due");
            return;
        }
    };
    for repo_id in due {
        carry_out(state, repo_id, SCHEDULER).await;
    }
}

/// Starts a run in the background for the repository's due deletions that no
/// run has taken on yet. While maintenance is stopped nothing may be written
/// to the repository, so they are left waiting instead.
pub async fn carry_out(state: &AppState, repo_id: i64, actor: &str) {
    match claim(&state.pool, repo_id).await {
        Ok(true) => {}
        Ok(false) => return,
        Err(e) => {
            // Nothing took them on, so the next `run_due` finds them again.
            tracing::error!(repo_id, error = %e, "failed to start the archive deletions");
            return;
        }
    }
    enqueue_deletion(state, repo_id).await;
    let runner = state.clone();
    let actor = actor.to_owned();
    state
        .background_task_tracker
        .spawn_tracked(async move { run(&runner, repo_id, &actor).await });
}

/// Takes on the repository's due deletions. Returns whether there are any that
/// may be carried out now.
async fn claim(pool: &PgPool, repo_id: i64) -> Result<bool, ApiError> {
    if left_while_stopped(pool, repo_id).await? {
        return Ok(false);
    }
    Ok(db::append_only::claim_due_deletions(pool, repo_id).await? > 0)
}

/// Gives back every deletion that was being carried out when the server went
/// down, so that [`run_due`] starts it again. Called at startup, before any
/// run can start.
pub async fn release_interrupted(pool: &PgPool) {
    match db::append_only::unclaim_deletions(pool).await {
        Ok(0) => {}
        Ok(left) => tracing::info!(left, "archive deletions interrupted by a restart go on"),
        Err(e) => tracing::warn!(error = %e, "failed to release interrupted archive deletions"),
    }
}

/// Tells the notification channels that `actor` asked for the deletion of an
/// archive, so that one nobody wanted is noticed while it can still be kept:
/// until `keepable_until`, or not at all if it is `None`.
pub async fn report_requested(
    state: &AppState,
    repo_id: i64,
    archive: &str,
    actor: &str,
    keepable_until: Option<Timestamp>,
) {
    let message = keepable_until.map_or_else(
        || format!("{actor} asked to delete {archive} without waiting"),
        |until| format!("{actor} asked to delete {archive}; it can be kept until {until}"),
    );
    super::send_repo_alert(
        state,
        repo_id,
        EventType::ArchiveDeletionRequested,
        &message,
    )
    .await;
}

/// Whether the repository's maintenance is stopped. If it is, its due
/// deletions are marked as waiting for that reason.
async fn left_while_stopped(pool: &PgPool, repo_id: i64) -> Result<bool, ApiError> {
    let stopped = db::append_only::get_maintenance(pool, repo_id)
        .await?
        .is_some_and(|maintenance| maintenance.stopped_at.is_some());
    if stopped {
        db::append_only::leave_deletions_waiting(pool, repo_id, None, STOPPED).await?;
    }
    Ok(stopped)
}

/// Whether there is anything a run may do, now that it holds the lock: another
/// run may have carried out everything due meanwhile, or stopped maintenance.
async fn has_work(pool: &PgPool, repo_id: i64) -> Result<bool, ApiError> {
    if db::append_only::list_due_deletions(pool, repo_id)
        .await?
        .is_empty()
    {
        return Ok(false);
    }
    Ok(!left_while_stopped(pool, repo_id).await?)
}

async fn run(state: &AppState, repo_id: i64, actor: &str) {
    let _repo_guard = state.repo_lock.acquire(repo_id).await;
    let has_work = match has_work(&state.pool, repo_id).await {
        Ok(has_work) => has_work,
        Err(e) => {
            tracing::error!(repo_id, error = %e, "failed to read the due archive deletions");
            let reason = e.to_string();
            db::append_only::leave_deletions_waiting(&state.pool, repo_id, None, &reason)
                .await
                .ok();
            false
        }
    };
    if has_work {
        state
            .repo_op_tracker
            .begin(repo_id, RepoOpKind::DeleteArchive, actor.to_owned(), None)
            .await;
        broadcast_op(state, repo_id).await;
        let finished =
            execute_and_record(state, repo_id, MaintenanceRunKind::Deletion, actor).await;
        if finished.outcome == MaintenanceOutcome::Stopped {
            alert_unless_ok(state, repo_id, &finished).await;
        }
        state.repo_op_tracker.clear(repo_id).await;
    } else {
        state.repo_op_tracker.dequeue(repo_id).await;
    }
    broadcast_op(state, repo_id).await;
    state.ui_broadcast.send(ServerToUi::DataChanged);
}
