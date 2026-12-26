// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The server's job queue as the API reports it.

use serde::{Deserialize, Serialize};
use ts_rs::TS;
use utoipa::ToSchema;

use crate::{protocol::RepoOpKind, time::Timestamp};

/// Where a job in the queue stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum JobState {
    /// It waits for its turn; [`QueuedJobResponse::waiting_for`] says for what.
    Waiting,
    /// It has its turn: its hosts are being woken and checked.
    Starting,
    /// It has the repository and runs, or is about to be sent to its agent.
    Running,
}

/// What a waiting job waits for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS, ToSchema)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum JobWaitReason {
    /// As many jobs run as the server allows at once.
    OverallLimit,
    /// As many jobs write to the repository's host as it allows at once.
    RepositoryHostLimit,
    /// As many jobs run on the agent as it allows at once.
    AgentLimit,
    /// Something else is using the repository.
    Repository,
}

/// What asked for a job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum JobOrigin {
    /// It came due.
    Schedule,
    /// Someone asked for it.
    Manual,
    /// It makes up for a run that was missed.
    CatchUp,
}

/// How many jobs may run at the same time. `0` stands for no limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS, ToSchema)]
#[ts(export)]
pub struct JobLimitsResponse {
    /// On the whole server.
    pub overall: u32,
    /// Per host that holds repositories.
    pub per_repo_host: u32,
    /// Per agent.
    pub per_agent: u32,
}

/// A job that waits or runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS, ToSchema)]
#[ts(export)]
pub struct QueuedJobResponse {
    /// Identifies the job for as long as it is in the queue.
    pub id: String,
    /// What it does.
    pub kind: RepoOpKind,
    /// What asked for it.
    pub origin: JobOrigin,
    /// Where it stands.
    pub state: JobState,
    /// What it waits for. Empty unless it waits.
    pub waiting_for: Vec<JobWaitReason>,
    /// The repository it uses.
    #[ts(type = "number")]
    pub repo_id: i64,
    /// Name of that repository.
    pub repo_name: String,
    /// The host the repository is on.
    pub repo_host: Option<String>,
    /// The agent it runs on, or `None` for a job the server runs itself.
    #[ts(type = "number | null")]
    pub agent_id: Option<i64>,
    /// Name of that agent.
    pub hostname: Option<String>,
    /// The schedule it belongs to, if any.
    #[ts(type = "number | null")]
    pub schedule_id: Option<i64>,
    /// Name of that schedule.
    pub schedule_name: Option<String>,
    /// When it was meant to run, which is what the queue is ordered by.
    pub due_at: Timestamp,
    /// When it joined the queue.
    pub queued_at: Timestamp,
    /// When it got the repository, once it has.
    pub started_at: Option<Timestamp>,
    /// Whether the caller can cancel it now.
    pub can_cancel: bool,
}

/// The jobs that wait or run, and the limits they are held to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS, ToSchema)]
#[ts(export)]
pub struct JobQueueResponse {
    /// The jobs the caller may see: those with a turn first, then the waiting
    /// ones in the order they are next considered.
    pub jobs: Vec<QueuedJobResponse>,
    /// The limits in force.
    pub limits: JobLimitsResponse,
}
