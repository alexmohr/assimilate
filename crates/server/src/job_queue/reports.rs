// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Keeps the reports of queued runs in step with the queue. A job without a
//! report, such as repository maintenance, has nothing to record. A failure
//! is logged and never keeps a job from running.

use shared::{time::Timestamp, types::ReportStatus};
use sqlx::PgPool;

use super::NotAdmitted;
use crate::{
    db::{self, job_queue::RunTarget},
    error::ApiError,
};

fn log_failure(target: &RunTarget, outcome: Result<(), ApiError>) {
    if let Err(e) = outcome {
        tracing::error!(
            run_id = %target.run_id,
            agent_id = target.agent_id,
            repo_id = target.repo_id,
            error = %e,
            "failed to update the report of a queued run"
        );
    }
}

/// Records that the job joined the queue.
pub(super) async fn record_queued(pool: &PgPool, target: Option<&RunTarget>) {
    if let Some(target) = target {
        let recorded = db::job_queue::record_queued(pool, target, Timestamp::now()).await;
        log_failure(target, recorded);
    }
}

/// Records that the job left the queue to run.
pub(super) async fn record_dequeued(pool: &PgPool, target: Option<&RunTarget>) {
    if let Some(target) = target {
        let recorded = db::job_queue::record_dequeued(pool, target, Timestamp::now()).await;
        log_failure(target, recorded);
    }
}

/// Settles the report of a job that will not run, unless the same run is still
/// in the queue to settle it.
pub(super) async fn settle_unadmitted(pool: &PgPool, target: Option<&RunTarget>, why: NotAdmitted) {
    let Some(target) = target else {
        return;
    };
    let reason = why.to_string();
    let settled = match why {
        NotAdmitted::AlreadyQueued => return,
        NotAdmitted::Withdrawn => db::job_queue::cancel_unsent(pool, target, &reason).await,
        NotAdmitted::AlreadyWaiting => {
            db::settle_pending_report_for_target(
                pool,
                &target.run_id,
                target.agent_id,
                target.repo_id,
                ReportStatus::Skipped,
                &reason,
            )
            .await
        }
    };
    log_failure(target, settled);
    log_failure(target, db::open_checks::forget(pool, target).await);
}

/// Settles the runs a previous server process still had queued: the queue is
/// gone with it, so nothing would ever start them. Called once at startup,
/// before anything joins the new queue.
pub async fn settle_interrupted(pool: &PgPool) {
    crate::open_checks::drop_interrupted(pool).await;
    match db::job_queue::settle_interrupted(pool, Timestamp::now()).await {
        Ok(0) => {}
        Ok(settled) => tracing::info!(settled, "settled runs that were queued before the restart"),
        Err(e) => {
            tracing::error!(error = %e, "failed to settle runs queued before the restart");
        }
    }
}

/// Keeps the runs of `agent_id` that still wait in the queue `pending` after
/// its earlier ones were given up on.
pub async fn keep_waiting(pool: &PgPool, agent_id: i64, unsent: &[(String, i64)]) {
    if unsent.is_empty() {
        return;
    }
    if let Err(e) = db::job_queue::restore_waiting(pool, agent_id, unsent).await {
        tracing::error!(agent_id, error = %e, "failed to keep the agent's queued runs waiting");
    }
}
