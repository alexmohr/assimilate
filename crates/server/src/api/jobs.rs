// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The job queue: what runs, what waits and for what, and cancelling a job.

use std::collections::{HashMap, HashSet};

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use shared::{
    job_queue::{JobLimitsResponse, JobQueueResponse, JobState, QueuedJobResponse},
    protocol::{RepoOpKind, ServerToUi},
};
use uuid::Uuid;

use super::{
    auth::AuthUser,
    permissions::check_repo_permission,
    read_scope::{ReadScope, readable_repos, visible_agents},
};
use crate::{
    AppState, db,
    error::ApiError,
    job_queue::{CancelScope, JobSpec, ListedJob, Withdrawal, policy::JobLimits, unqueued},
    ws::stopped_backup,
};

/// What of the queue one user may see.
struct Visible {
    repos: ReadScope,
    agents: ReadScope,
}

impl Visible {
    async fn to(state: &AppState, auth: &AuthUser) -> Result<Self, ApiError> {
        Ok(Self {
            repos: readable_repos(&state.pool, auth.principal()).await?,
            agents: visible_agents(&state.pool, auth.principal()).await?,
        })
    }

    fn allows(&self, spec: &JobSpec) -> bool {
        self.repos.allows(spec.repo.id) && spec.agent_id().is_none_or(|id| self.agents.allows(id))
    }
}

/// The agent whose job this is, if the job can be cancelled where it stands.
/// The server's own maintenance cannot, and an agent only stops a backup, not
/// a check or a verify, once it runs.
fn cancellable_on(job: &ListedJob) -> Option<i64> {
    let stops = match job.state {
        JobState::Waiting | JobState::Starting => true,
        JobState::Running => job.spec.kind == RepoOpKind::AgentBackup,
    };
    job.spec.agent_id().filter(|_| stops)
}

async fn may_cancel(state: &AppState, auth: &AuthUser, repo_id: i64) -> Result<bool, ApiError> {
    check_repo_permission(&state.pool, auth, repo_id, |p| p.can_modify_schedules)
        .await
        .map(|()| true)
        .or_else(|e| match e {
            ApiError::Forbidden(_) => Ok(false),
            other => Err(other),
        })
}

fn limits_response(limits: JobLimits) -> JobLimitsResponse {
    let shown = |limit: Option<usize>| limit.and_then(|l| u32::try_from(l).ok()).unwrap_or(0);
    JobLimitsResponse {
        overall: shown(limits.overall),
        per_repo_host: shown(limits.per_repo_host),
        per_agent: shown(limits.per_agent),
    }
}

fn job_response(job: ListedJob, schedule_name: Option<String>, allowed: bool) -> QueuedJobResponse {
    let can_cancel = allowed && cancellable_on(&job).is_some();
    let agent_id = job.spec.agent_id();
    QueuedJobResponse {
        id: job.id.to_string(),
        kind: job.spec.kind,
        origin: job.spec.origin,
        state: job.state,
        waiting_for: job.waiting_for,
        repo_id: job.spec.repo.id,
        repo_name: job.spec.repo.name,
        repo_host: job.spec.repo.host.map(|(_, address)| address),
        agent_id,
        hostname: job.spec.agent.map(|agent| agent.hostname),
        schedule_id: job.spec.schedule_id,
        schedule_name,
        due_at: job.spec.due_at,
        queued_at: job.queued_at,
        started_at: job.started_at,
        can_cancel,
    }
}

#[utoipa::path(
    get,
    path = "/api/jobs",
    tag = "Jobs",
    operation_id = "listJobs",
    description = "Backups, checks, verifies and repository maintenance that run or wait for \
                   their turn, limited to the repositories and agents the caller can see.",
    responses(
        (status = 200, description = "The job queue", body = JobQueueResponse),
        (status = 401, description = "Unauthorized"),
    )
)]
/// # Errors
///
/// Returns an error if the caller's permissions, the jobs the agents run or the
/// schedules' names cannot be read.
pub async fn list_jobs(
    State(state): State<AppState>,
    auth: AuthUser,
) -> Result<Json<JobQueueResponse>, ApiError> {
    let visible = Visible::to(&state, &auth).await?;
    let queue = state.repo_lock.jobs();
    let queued = queue.list();
    // The running ones come first, as in the queue's own list.
    let listed: Vec<_> = unqueued::list(&state.pool, &queued)
        .await?
        .into_iter()
        .chain(queued)
        .filter(|job| visible.allows(&job.spec))
        .collect();

    let schedule_ids: Vec<i64> = listed.iter().filter_map(|j| j.spec.schedule_id).collect();
    let names: HashMap<i64, String> = db::job_queue::schedule_names(&state.pool, &schedule_ids)
        .await?
        .into_iter()
        .filter(|row| !row.name.is_empty())
        .filter(|row| row.repo_id.is_some_and(|id| visible.repos.allows(id)))
        .map(|row| (row.id, row.name))
        .collect();

    let mut may_cancel_on = HashMap::new();
    let repo_ids: HashSet<i64> = listed.iter().map(|job| job.spec.repo.id).collect();
    for repo_id in repo_ids {
        may_cancel_on.insert(repo_id, may_cancel(&state, &auth, repo_id).await?);
    }
    let mut jobs = Vec::with_capacity(listed.len());
    for job in listed {
        let allowed = may_cancel_on.get(&job.spec.repo.id) == Some(&true);
        let name = job.spec.schedule_id.and_then(|id| names.get(&id).cloned());
        jobs.push(job_response(job, name, allowed));
    }
    Ok(Json(JobQueueResponse {
        jobs,
        limits: limits_response(queue.limits()),
    }))
}

#[utoipa::path(
    post,
    path = "/api/jobs/{id}/cancel",
    tag = "Jobs",
    operation_id = "cancelJob",
    description = "Takes a job that has not started yet out of the queue, or asks the agent to \
                   stop a backup that runs.",
    params(("id" = String, Path, description = "Job ID")),
    responses(
        (status = 202, description = "Accepted"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden -- modify schedules permission required"),
        (status = 404, description = "No such job, or it is over"),
        (status = 409, description = "The job cannot be cancelled"),
    )
)]
/// # Errors
///
/// Returns an error if there is no such job, it is not the caller's to
/// cancel, or it cannot be stopped any more.
pub async fn cancel_job(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let id = Uuid::parse_str(&id).map_err(|_| unknown())?;
    // One the caller cannot see is as unknown as in `list_jobs`.
    let visible = Visible::to(&state, &auth).await?;
    let queue = state.repo_lock.jobs();
    let queued = queue.list();
    let unqueued = unqueued::list(&state.pool, &queued).await?;
    let outside_queue = unqueued.iter().any(|job| job.id == id);
    let job = queued
        .into_iter()
        .chain(unqueued)
        .find(|job| job.id == id && visible.allows(&job.spec))
        .ok_or_else(unknown)?;
    let repo_id = job.spec.repo.id;
    check_repo_permission(&state.pool, &auth, repo_id, |p| p.can_modify_schedules).await?;
    let agent_id = cancellable_on(&job).ok_or_else(fixed)?;

    // It may have started, or ended, since it was looked up.
    if outside_queue || stop(queue.withdraw(id), &job.spec.kind)? {
        stop_running(&state, agent_id, repo_id).await?;
    } else {
        state.ui_broadcast.send(ServerToUi::DataChanged);
    }
    tracing::info!(job = %id, repo_id, agent_id, user = %auth.username, "job cancelled");
    Ok(StatusCode::ACCEPTED)
}

fn unknown() -> ApiError {
    ApiError::NotFound("job not found".to_owned())
}

fn fixed() -> ApiError {
    ApiError::Conflict("this job cannot be cancelled".to_owned())
}

/// Whether a job of `kind` still has to be stopped on its agent after taking
/// it out of the queue came to `found`.
fn stop(found: Withdrawal, kind: &RepoOpKind) -> Result<bool, ApiError> {
    match found {
        Withdrawal::Withdrawn => Ok(false),
        Withdrawal::Unknown => Err(unknown()),
        Withdrawal::Running if *kind == RepoOpKind::AgentBackup => Ok(true),
        Withdrawal::Running => Err(fixed()),
    }
}

/// Asks the agent to stop its backup, or settles it here if the agent is not
/// connected to be asked.
async fn stop_running(state: &AppState, agent_id: i64, repo_id: i64) -> Result<(), ApiError> {
    if let Err(e) =
        stopped_backup::request_cancel_of(state, agent_id, repo_id, CancelScope::Running).await
    {
        tracing::warn!(agent_id, repo_id, error = %e, "agent not connected to cancel its job");
        stopped_backup::cancel(state, agent_id, repo_id, stopped_backup::Announce::Always).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
