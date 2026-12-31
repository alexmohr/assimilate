// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Jobs that run although the queue does not hold them.
//!
//! An agent carries on with its job when the server restarts, which empties
//! the queue, and when it loses its connection for so long that the server
//! stops waiting for it. Nobody holds a ticket for such a job any more, but it
//! still runs, so whoever asks what runs has to be told about it. It has no
//! turn, and so counts towards no limit.

use shared::{
    job_queue::{JobOrigin, JobState},
    types::ScheduleType,
};
use sqlx::PgPool;
use uuid::Uuid;

use super::{JobAgent, JobRepo, JobSpec, ListedJob};
use crate::{
    db::job_queue::{self, AgentJobRow},
    error::ApiError,
    scheduler::repo_op_kind_for,
};

/// The jobs agents run that are not among `queued`, the ones the queue holds.
///
/// `queued` is to be read first: a job that ends in between is then in
/// neither, rather than taken for one that lost its place.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn list(pool: &PgPool, queued: &[ListedJob]) -> Result<Vec<ListedJob>, ApiError> {
    Ok(job_queue::agent_jobs(pool)
        .await?
        .into_iter()
        .map(ListedJob::from)
        .filter(|job| !queued.iter().any(|held| is_same(held, job)))
        .collect())
}

/// Whether `held`, a job of the queue, is the `running` one. A running job
/// whose run is not known is taken for whichever one the queue has running
/// there.
fn is_same(held: &ListedJob, running: &ListedJob) -> bool {
    let same_run = match (&held.spec.run_id, &running.spec.run_id) {
        (Some(held), Some(running)) => held == running,
        (None, _) | (_, None) => held.state == JobState::Running,
    };
    same_run
        && held.spec.kind == running.spec.kind
        && held.spec.agent_id() == running.spec.agent_id()
        && held.spec.repo.id == running.spec.repo.id
}

/// An id that stays the same each time the job is listed. Backups and checks
/// are numbered separately. The queue's own ids are random (version 4), which
/// these never are.
fn stable_id(kind: ScheduleType, id: i64) -> Uuid {
    let table = match kind {
        ScheduleType::Backup => 1,
        ScheduleType::Check | ScheduleType::Verify => 2,
    };
    Uuid::from_u64_pair(table, id.unsigned_abs())
}

impl From<AgentJobRow> for ListedJob {
    fn from(row: AgentJobRow) -> Self {
        Self {
            id: stable_id(row.kind, row.id),
            spec: JobSpec {
                kind: repo_op_kind_for(row.kind),
                // A catch-up is on record as started by the server, no more.
                origin: if row.automatic {
                    JobOrigin::Schedule
                } else {
                    JobOrigin::Manual
                },
                repo: JobRepo {
                    id: row.repo_id,
                    name: row.repo_name,
                    host: Some((row.repo_host_id, row.repo_host)),
                },
                agent: Some(JobAgent {
                    id: row.agent_id,
                    hostname: row.hostname,
                }),
                schedule_id: row.schedule_id,
                run_id: row.run_id,
                due_at: row.queued_at,
            },
            state: JobState::Running,
            waiting_for: Vec::new(),
            queued_at: row.queued_at,
            started_at: Some(row.started_at),
        }
    }
}
