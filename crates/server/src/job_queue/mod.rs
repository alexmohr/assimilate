// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Limits how many jobs run at the same time, and holds the rest in a queue.
//!
//! A job is a backup, check or verify on an agent, whatever started it, or
//! the maintenance of an append-only repository. Each one goes through
//! [`JobQueue::admit`] before it wakes a host or waits for its repository,
//! and keeps the [`JobTicket`] it gets until it is over. Everything else -
//! restores, mounts, browsing, imports, syncs, deletions - is not counted and
//! never waits here.
//!
//! **Order of the two waits.** A job first gets its turn here, then takes its
//! repository's lock. A job whose repository is in use gives its turn
//! back and later waits for one again, but nothing that holds a repository's
//! lock ever waits for a turn, so the two cannot block each other.
//!
//! **What a turn covers.** It lasts from before the hosts are woken until the
//! job is over, so hosts are only woken for a job that is about to run. The
//! wake and the checks are bounded in time, so a host that does not answer
//! gives its turn back.
//!
//! The queue lives in memory. What a restart leaves behind is settled by
//! [`reports::settle_interrupted`], and what agents still run then is listed by
//! [`unqueued::list`].

pub mod policy;
pub mod reports;
pub mod unqueued;

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use shared::{
    job_queue::{JobOrigin, JobState, JobWaitReason},
    protocol::RepoOpKind,
    time::Timestamp,
};
use sqlx::PgPool;
use tokio::sync::{Notify, OwnedMutexGuard};
use uuid::Uuid;

use self::policy::{JobGroup, JobLimits, JobSite, LastTurns, WaitingJob};
use crate::{
    RepoLock,
    db::{self, job_queue::RunTarget},
    error::ApiError,
    settings::{MaxJobs, MaxJobsPerAgent, MaxJobsPerRepoHost},
};

impl JobLimits {
    /// Reads the configured limits.
    ///
    /// # Errors
    ///
    /// Returns [`ApiError::Database`] if a query fails.
    pub async fn load(pool: &PgPool) -> Result<Self, ApiError> {
        let limit = |value: u64| usize::try_from(value).ok().filter(|limit| *limit > 0);
        Ok(Self {
            overall: limit(MaxJobs::load(pool).await?.get()),
            per_repo_host: limit(MaxJobsPerRepoHost::load(pool).await?.get()),
            per_agent: limit(MaxJobsPerAgent::load(pool).await?.get()),
        })
    }
}

/// The repository a job uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobRepo {
    /// Its id.
    pub id: i64,
    /// Its name.
    pub name: String,
    /// The host it is on, as its id and address, if that is known.
    pub host: Option<(i64, String)>,
}

impl From<&db::RepoRow> for JobRepo {
    fn from(repo: &db::RepoRow) -> Self {
        Self {
            id: repo.id,
            name: repo.name.clone(),
            host: Some((repo.repo_host_id, repo.ssh_host.clone())),
        }
    }
}

impl JobRepo {
    /// Looks the repository up. One that cannot be read is still queued, but
    /// counts towards no host's limit: whatever is wrong with it is for the
    /// job itself to run into and report.
    pub async fn load(pool: &PgPool, repo_id: i64) -> Self {
        match db::get_repo_by_id(pool, repo_id).await {
            Ok(repo) => Self::from(&repo),
            Err(e) => {
                tracing::warn!(repo_id, error = %e, "failed to look up a queued job's repository");
                Self {
                    id: repo_id,
                    name: repo_id.to_string(),
                    host: None,
                }
            }
        }
    }
}

/// The agent a job runs on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobAgent {
    /// Its id.
    pub id: i64,
    /// Its host name.
    pub hostname: String,
}

/// A job as it joins the queue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobSpec {
    /// What it does.
    pub kind: RepoOpKind,
    /// What asked for it.
    pub origin: JobOrigin,
    /// The repository it uses.
    pub repo: JobRepo,
    /// The agent it runs on; `None` when the server runs it itself.
    pub agent: Option<JobAgent>,
    /// The schedule it belongs to, if any.
    pub schedule_id: Option<i64>,
    /// The run whose report it settles, if it has one.
    pub run_id: Option<String>,
    /// When it was meant to run.
    pub due_at: Timestamp,
}

impl JobSpec {
    fn site(&self) -> JobSite {
        JobSite {
            repo_id: self.repo.id,
            repo_host_id: self.repo.host.as_ref().map(|(id, _)| *id),
            agent_id: self.agent_id(),
        }
    }

    fn group(&self) -> JobGroup {
        self.schedule_id
            .map_or(JobGroup::Repository(self.repo.id), JobGroup::Schedule)
    }

    /// The report this job settles, if it has one.
    fn report(&self) -> Option<RunTarget> {
        Some(RunTarget {
            run_id: self.run_id.clone()?,
            agent_id: self.agent_id()?,
            repo_id: self.repo.id,
        })
    }

    /// The agent it runs on, if any.
    #[must_use]
    pub fn agent_id(&self) -> Option<i64> {
        self.agent.as_ref().map(|agent| agent.id)
    }

    /// Whether `other` is the same work: the same schedule, agent and
    /// repository.
    fn repeats(&self, other: &Self) -> bool {
        self.schedule_id.is_some()
            && self.schedule_id == other.schedule_id
            && self.agent_id() == other.agent_id()
            && self.repo.id == other.repo.id
    }
}

/// Which jobs of an agent and repository a cancel is meant for. The others keep
/// waiting: they are runs of their own, which nobody asked to stop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CancelScope {
    /// The backup that runs.
    Running,
    /// The jobs of one schedule.
    Schedule(i64),
    /// The backup that runs, or the ones that wait if none does.
    Backup,
}

/// How far a job in the queue has come.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Waits for its turn.
    Waiting,
    /// Has its turn and gets its hosts ready.
    Preparing,
    /// Gave its turn back, because something else is using the repository.
    WaitingForRepository,
    /// Has the repository.
    Running { since: Timestamp },
}

struct Entry {
    id: Uuid,
    sequence: u64,
    spec: JobSpec,
    phase: Phase,
    queued_at: Timestamp,
    /// Told whenever the job gets its turn or leaves the queue.
    changed: Arc<Notify>,
}

impl Entry {
    fn waits(&self) -> bool {
        self.phase == Phase::Waiting
    }

    fn has_turn(&self) -> bool {
        match self.phase {
            Phase::Preparing | Phase::Running { .. } => true,
            Phase::Waiting | Phase::WaitingForRepository => false,
        }
    }

    fn runs(&self) -> bool {
        match self.phase {
            Phase::Running { .. } => true,
            Phase::Waiting | Phase::Preparing | Phase::WaitingForRepository => false,
        }
    }

    fn is_for(&self, agent_id: i64, repo_id: i64) -> bool {
        self.spec.agent_id() == Some(agent_id) && self.spec.repo.id == repo_id
    }

    fn is_running_backup(&self) -> bool {
        self.runs() && self.spec.kind == RepoOpKind::AgentBackup
    }

    fn as_waiting(&self) -> WaitingJob {
        WaitingJob {
            site: self.spec.site(),
            group: self.spec.group(),
            due_at: self.spec.due_at,
            sequence: self.sequence,
        }
    }
}

#[derive(Default)]
struct QueueState {
    limits: JobLimits,
    /// In the order the jobs joined.
    entries: Vec<Entry>,
    /// The targets a dispatch in progress still gets to, under its plan's id.
    planned: Vec<(Uuid, RunTarget)>,
    last_turns: LastTurns,
    next_sequence: u64,
}

impl QueueState {
    fn admitted(&self) -> Vec<JobSite> {
        self.entries
            .iter()
            .filter(|entry| entry.has_turn())
            .map(|entry| entry.spec.site())
            .collect()
    }

    fn waiting(&self) -> Vec<WaitingJob> {
        self.entries
            .iter()
            .filter(|entry| entry.waits())
            .map(Entry::as_waiting)
            .collect()
    }

    /// Gives every job a turn that can have one now.
    fn start_what_fits(&mut self) {
        while let Some(next) = policy::next_to_start(
            self.limits,
            &self.admitted(),
            &self.waiting(),
            &self.last_turns,
        ) && let Some(entry) = self.entries.iter_mut().find(|e| e.sequence == next)
        {
            entry.phase = Phase::Preparing;
            entry.changed.notify_one();
            self.last_turns.insert(entry.spec.group(), Timestamp::now());
        }
        if !self.entries.iter().any(Entry::waits) {
            // Nobody is behind anybody, so there is nothing to be fair about.
            self.last_turns.clear();
        }
    }

    /// Whether an occurrence of the same work as `spec` has not started yet.
    /// Without a limit only a repository can hold one up, and occurrences
    /// line up for that as they always have.
    fn has_unstarted(&self, spec: &JobSpec) -> bool {
        self.entries.iter().any(|entry| {
            let held_up = match entry.phase {
                Phase::Waiting => true,
                Phase::WaitingForRepository => !self.limits.is_unlimited(),
                Phase::Preparing | Phase::Running { .. } => false,
            };
            held_up && entry.spec.repeats(spec)
        })
    }

    /// The jobs for `agent_id` and `repo_id`, each with whether `scope` covers
    /// it.
    fn jobs_for(
        &self,
        agent_id: i64,
        repo_id: i64,
        scope: CancelScope,
    ) -> impl Iterator<Item = (&Entry, bool)> {
        let of_target = move |entry: &&Entry| entry.is_for(agent_id, repo_id);
        let backup_runs = self
            .entries
            .iter()
            .filter(of_target)
            .any(Entry::is_running_backup);
        self.entries.iter().filter(of_target).map(move |entry| {
            let covered = match scope {
                CancelScope::Schedule(id) => entry.spec.schedule_id == Some(id),
                CancelScope::Backup if !backup_runs => entry.spec.kind == RepoOpKind::AgentBackup,
                CancelScope::Running | CancelScope::Backup => entry.is_running_backup(),
            };
            (entry, covered)
        })
    }

    /// Takes the jobs `leaves` picks out of the queue and tells them.
    fn withdraw(&mut self, leaves: impl Fn(&Entry) -> bool) -> usize {
        let before = self.entries.len();
        self.entries.retain(|entry| {
            let stays = !leaves(entry);
            if !stays {
                entry.changed.notify_one();
            }
            stays
        });
        self.start_what_fits();
        before.saturating_sub(self.entries.len())
    }
}

/// Why a job got no turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum NotAdmitted {
    /// It was taken out of the queue before it started.
    #[error("cancelled while it was waiting in the job queue")]
    Withdrawn,
    /// The same work was still waiting from an earlier occurrence.
    #[error("not run: the schedule's previous run was still waiting in the job queue")]
    AlreadyWaiting,
    /// The very same run is in the queue already, and has not been sent yet.
    /// Its report is that one's to settle.
    #[error("the run is already in the job queue")]
    AlreadyQueued,
}

/// What [`JobQueue::withdraw`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Withdrawal {
    /// The job had not started and never will.
    Withdrawn,
    /// The job already has its repository, so it takes a cancel of its own.
    Running,
    /// No such job: it is over, or never was.
    Unknown,
}

/// A job in the queue, as [`JobQueue::list`] describes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedJob {
    /// Identifies it while it is in the queue.
    pub id: Uuid,
    /// What it is.
    pub spec: JobSpec,
    /// Where it stands.
    pub state: JobState,
    /// What it waits for; empty unless it waits.
    pub waiting_for: Vec<JobWaitReason>,
    /// When it joined the queue.
    pub queued_at: Timestamp,
    /// When it got its repository, once it has.
    pub started_at: Option<Timestamp>,
}

/// The jobs that wait or run, and the limits they are held to. Clones share
/// one queue.
#[derive(Clone, Default)]
pub struct JobQueue {
    state: Arc<Mutex<QueueState>>,
    /// Held while the limits are read and applied, so that an older reading
    /// never replaces a newer one.
    refreshing: Arc<tokio::sync::Mutex<()>>,
}

impl JobQueue {
    fn state(&self) -> MutexGuard<'_, QueueState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Queues a job and waits for its turn, however long that takes.
    ///
    /// # Errors
    ///
    /// Returns why the job will not run: it was taken out of the queue, it is
    /// in there already, or it came due while the same work was still waiting.
    pub async fn admit(&self, pool: &PgPool, spec: JobSpec) -> Result<JobTicket, NotAdmitted> {
        self.refresh_limits(pool).await;
        let report = spec.report();
        let ticket = match spec.origin {
            JobOrigin::Manual => self.join_once(spec),
            JobOrigin::Schedule | JobOrigin::CatchUp => self.join(spec),
        };
        // Settled here, so that every caller leaves the same report behind.
        let admitted = match ticket {
            Ok(ticket) => {
                reports::record_queued(pool, report.as_ref()).await;
                ticket.turn().await.map(|()| ticket)
            }
            Err(refused) => Err(refused),
        };
        if let Err(why) = &admitted {
            reports::settle_unadmitted(pool, report.as_ref(), *why).await;
        }
        admitted
    }

    /// Applies the configured limits. Raising one lets waiting jobs start;
    /// lowering one stops nothing that already has its turn. If they cannot
    /// be read, the ones in force stay.
    pub async fn refresh_limits(&self, pool: &PgPool) {
        let _refreshing = self.refreshing.lock().await;
        match JobLimits::load(pool).await {
            Ok(limits) => self.set_limits(limits),
            Err(e) => {
                tracing::error!(error = %e, "failed to read the job limits, keeping the last ones");
            }
        }
    }

    fn set_limits(&self, limits: JobLimits) {
        let mut state = self.state();
        state.limits = limits;
        state.start_what_fits();
    }

    /// The limits in force.
    #[must_use]
    pub fn limits(&self) -> JobLimits {
        self.state().limits
    }

    /// Adds a job as [`Self::join`] does, but refuses a run that is in the
    /// queue already and has not been sent, such as one that two reconnects of
    /// its agent both found pending.
    fn join_once(&self, spec: JobSpec) -> Result<JobTicket, NotAdmitted> {
        let state = self.state();
        if let Some(report) = spec.report()
            && state
                .entries
                .iter()
                .any(|entry| !entry.runs() && entry.spec.report().as_ref() == Some(&report))
        {
            return Err(NotAdmitted::AlreadyQueued);
        }
        self.join_locked(state, spec)
    }

    /// Adds a job to the queue, and gives it its turn at once if it can have
    /// one. A job that came due while the same work still waits is refused:
    /// two runs back to back would only do the same thing twice.
    pub(crate) fn join(&self, spec: JobSpec) -> Result<JobTicket, NotAdmitted> {
        self.join_locked(self.state(), spec)
    }

    fn join_locked(
        &self,
        mut state: MutexGuard<'_, QueueState>,
        spec: JobSpec,
    ) -> Result<JobTicket, NotAdmitted> {
        if spec.origin == JobOrigin::Schedule && state.has_unstarted(&spec) {
            return Err(NotAdmitted::AlreadyWaiting);
        }
        let ticket = JobTicket {
            queue: self.clone(),
            id: Uuid::new_v4(),
            repo_id: spec.repo.id,
            report: spec.report(),
            changed: Arc::new(Notify::new()),
        };
        let sequence = state.next_sequence;
        state.next_sequence = sequence.saturating_add(1);
        state.entries.push(Entry {
            id: ticket.id,
            sequence,
            spec,
            phase: Phase::Waiting,
            queued_at: Timestamp::now(),
            changed: Arc::clone(&ticket.changed),
        });
        state.start_what_fits();
        Ok(ticket)
    }

    /// Takes the job `id` out of the queue, unless it already runs.
    #[must_use]
    pub fn withdraw(&self, id: Uuid) -> Withdrawal {
        let mut state = self.state();
        match state.entries.iter().find(|entry| entry.id == id) {
            None => Withdrawal::Unknown,
            Some(entry) if entry.runs() => Withdrawal::Running,
            Some(_) => {
                state.withdraw(|entry| entry.id == id);
                Withdrawal::Withdrawn
            }
        }
    }

    /// Takes the jobs that wait for a turn on `agent_id` with `repo_id`, and
    /// that `scope` covers, out of the queue. Returns how many there were. A
    /// backup that has had its turn finds out by itself, from its report, right
    /// before it would be sent to the agent. A check or verify has no report to
    /// find out from, so it is taken out as long as it does not run.
    #[must_use]
    pub fn withdraw_for_target(&self, agent_id: i64, repo_id: i64, scope: CancelScope) -> usize {
        let mut state = self.state();
        let ids: Vec<Uuid> = state
            .jobs_for(agent_id, repo_id, scope)
            .filter(|(entry, covered)| {
                let finds_out = entry.spec.kind == RepoOpKind::AgentBackup;
                *covered && (entry.waits() || (!finds_out && !entry.runs()))
            })
            .map(|(entry, _)| entry.id)
            .collect();
        state.withdraw(|entry| ids.contains(&entry.id))
    }

    /// The ids of the runs on `agent_id` with `repo_id` that a cancel of
    /// `scope` leaves alone.
    #[must_use]
    pub fn runs_spared(&self, agent_id: i64, repo_id: i64, scope: CancelScope) -> Vec<String> {
        self.state()
            .jobs_for(agent_id, repo_id, scope)
            .filter(|(_, covered)| !covered)
            .filter_map(|(entry, _)| entry.spec.run_id.clone())
            .collect()
    }

    /// Whether `agent_id` is running a job of `kind` with `repo_id`: the run
    /// `run_id`, or any if that is not known.
    #[must_use]
    pub fn is_running(
        &self,
        agent_id: i64,
        repo_id: i64,
        kind: &RepoOpKind,
        run_id: Option<&str>,
    ) -> bool {
        self.state().entries.iter().any(|entry| {
            entry.runs()
                && entry.is_for(agent_id, repo_id)
                && entry.spec.kind == *kind
                && run_id.is_none_or(|run_id| entry.spec.run_id.as_deref() == Some(run_id))
        })
    }

    /// Whether the backup `agent_id` runs with `repo_id` is one that a cancel
    /// of `scope` must not stop, because it belongs to another schedule.
    #[must_use]
    pub fn runs_outside(&self, agent_id: i64, repo_id: i64, scope: CancelScope) -> bool {
        self.state()
            .jobs_for(agent_id, repo_id, scope)
            .any(|(entry, covered)| !covered && entry.is_running_backup())
    }

    /// Takes the jobs of `schedule_id` that have not started yet out of the
    /// queue. Returns how many there were.
    #[must_use]
    pub fn withdraw_for_schedule(&self, schedule_id: i64) -> usize {
        self.state()
            .withdraw(|entry| !entry.runs() && entry.spec.schedule_id == Some(schedule_id))
    }

    /// Forgets every job, for a reset of the whole system: the ones that wait
    /// are told, and the turns of the ones that run are free again.
    pub fn reset(&self) {
        self.state().withdraw(|_| true);
    }

    /// Announces the targets a dispatch gets to one after the other, each of
    /// which only joins the queue when it is reached. Until then they count as
    /// not sent, so that an agent that reconnects is not handed its run early.
    #[must_use]
    pub fn plan(&self, targets: impl IntoIterator<Item = RunTarget>) -> RunPlan {
        let id = Uuid::new_v4();
        self.state()
            .planned
            .extend(targets.into_iter().map(|target| (id, target)));
        RunPlan {
            queue: self.clone(),
            id,
        }
    }

    /// Every run on `agent_id` that is planned, waits or runs, as its run id
    /// and repository.
    #[must_use]
    pub fn runs_of(&self, agent_id: i64) -> Vec<(String, i64)> {
        self.runs_where(agent_id, |_| true)
    }

    /// The runs on `agent_id` that have not been sent to it yet, as their run
    /// id and repository.
    #[must_use]
    pub fn unsent_runs(&self, agent_id: i64) -> Vec<(String, i64)> {
        self.runs_where(agent_id, |entry| !entry.runs())
    }

    fn runs_where(&self, agent_id: i64, wanted: impl Fn(&Entry) -> bool) -> Vec<(String, i64)> {
        let state = self.state();
        let planned = state
            .planned
            .iter()
            .filter(|(_, target)| target.agent_id == agent_id)
            .map(|(_, target)| (target.run_id.clone(), target.repo_id));
        state
            .entries
            .iter()
            .filter(|entry| entry.spec.agent_id() == Some(agent_id) && wanted(entry))
            .filter_map(|entry| Some((entry.spec.run_id.clone()?, entry.spec.repo.id)))
            .chain(planned)
            .collect()
    }

    /// Every job: those with a turn in the order they joined, then the
    /// waiting ones in the order they are considered.
    #[must_use]
    pub fn list(&self) -> Vec<ListedJob> {
        let state = self.state();
        let admitted = state.admitted();
        let mut entries: Vec<&Entry> = state.entries.iter().collect();
        entries.sort_by_key(|entry| {
            (!entry.has_turn()).then(|| policy::turn(&entry.as_waiting(), &state.last_turns))
        });
        entries
            .into_iter()
            .map(|entry| {
                let (job_state, waiting_for, started_at) = match entry.phase {
                    Phase::Waiting => (
                        JobState::Waiting,
                        policy::blocked_by(state.limits, &admitted, entry.spec.site()),
                        None,
                    ),
                    Phase::Preparing => (JobState::Starting, Vec::new(), None),
                    Phase::WaitingForRepository => {
                        (JobState::Waiting, vec![JobWaitReason::Repository], None)
                    }
                    Phase::Running { since } => (JobState::Running, Vec::new(), Some(since)),
                };
                ListedJob {
                    id: entry.id,
                    spec: entry.spec.clone(),
                    state: job_state,
                    waiting_for,
                    queued_at: entry.queued_at,
                    started_at,
                }
            })
            .collect()
    }

    /// How many jobs wait for each reason, and since when the one that has
    /// waited longest does.
    #[must_use]
    pub fn waits(&self) -> (HashMap<JobWaitReason, usize>, Option<Timestamp>) {
        let waiting: Vec<_> = self
            .list()
            .into_iter()
            .filter(|job| job.state == JobState::Waiting)
            .collect();
        let oldest = waiting.iter().map(|job| job.queued_at).min();
        let by_reason = waiting.into_iter().flat_map(|job| job.waiting_for).fold(
            HashMap::<JobWaitReason, usize>::new(),
            |mut counts, reason| {
                let count = counts.entry(reason).or_default();
                *count = count.saturating_add(1);
                counts
            },
        );
        (by_reason, oldest)
    }
}

/// The targets a dispatch has yet to get to. Dropping it forgets the rest.
pub struct RunPlan {
    queue: JobQueue,
    id: Uuid,
}

impl RunPlan {
    /// Takes `target` off the plan. To be called before anything is done for
    /// it: if its agent turns out to be away, the next reconnect has to find
    /// that nobody else will send the run.
    pub fn reached(&self, target: &RunTarget) {
        self.queue
            .state()
            .planned
            .retain(|(id, planned)| *id != self.id || planned != target);
    }
}

impl Drop for RunPlan {
    fn drop(&mut self) {
        self.queue.state().planned.retain(|(id, _)| *id != self.id);
    }
}

/// A job's place in the queue, and its turn once it has one. Dropping it ends
/// the job as far as the queue is concerned, and lets the next one start.
pub struct JobTicket {
    queue: JobQueue,
    id: Uuid,
    repo_id: i64,
    report: Option<RunTarget>,
    changed: Arc<Notify>,
}

impl JobTicket {
    /// Moves the job on to `phase`, unless it was taken out of the queue.
    fn advance(&self, phase: Phase) -> Result<(), NotAdmitted> {
        let mut state = self.queue.state();
        state
            .entries
            .iter_mut()
            .find(|entry| entry.id == self.id)
            .map(|entry| entry.phase = phase)
            .ok_or(NotAdmitted::Withdrawn)?;
        // It may just have given its turn back.
        state.start_what_fits();
        Ok(())
    }

    /// Lets the job, which has its repository now, run if the limits have
    /// room for it. Otherwise it waits for a turn again.
    fn resume(&self) -> Result<bool, NotAdmitted> {
        let mut state = self.queue.state();
        let (limits, admitted) = (state.limits, state.admitted());
        let entry = state
            .entries
            .iter_mut()
            .find(|entry| entry.id == self.id)
            .ok_or(NotAdmitted::Withdrawn)?;
        let fits = policy::blocked_by(limits, &admitted, entry.spec.site()).is_empty();
        entry.phase = if fits {
            Phase::Running {
                since: Timestamp::now(),
            }
        } else {
            Phase::Waiting
        };
        Ok(fits)
    }

    fn phase(&self) -> Option<Phase> {
        self.queue
            .state()
            .entries
            .iter()
            .find(|entry| entry.id == self.id)
            .map(|entry| entry.phase)
    }

    pub(crate) async fn turn(&self) -> Result<(), NotAdmitted> {
        loop {
            match self.phase() {
                None => return Err(NotAdmitted::Withdrawn),
                Some(Phase::Waiting) => self.changed.notified().await,
                Some(Phase::Preparing | Phase::WaitingForRepository | Phase::Running { .. }) => {
                    return Ok(());
                }
            }
        }
    }

    async fn withdrawn(&self) {
        while self.phase().is_some() {
            self.changed.notified().await;
        }
    }

    /// Waits for the job's repository, after which the job runs. The guard is
    /// to be dropped before the ticket is, so that the next job finds the
    /// repository free.
    ///
    /// # Errors
    ///
    /// Returns [`NotAdmitted::Withdrawn`] if the job is cancelled first.
    pub async fn lock_repository(
        &self,
        pool: &PgPool,
        repo_lock: &RepoLock,
    ) -> Result<OwnedMutexGuard<()>, NotAdmitted> {
        let locked = self.take_repository(repo_lock).await;
        match &locked {
            Ok(_) => reports::record_dequeued(pool, self.report.as_ref()).await,
            Err(why) => reports::settle_unadmitted(pool, self.report.as_ref(), *why).await,
        }
        locked
    }

    async fn take_repository(
        &self,
        repo_lock: &RepoLock,
    ) -> Result<OwnedMutexGuard<()>, NotAdmitted> {
        loop {
            if let Some(guard) = repo_lock.try_acquire(self.repo_id).await {
                self.advance(Phase::Running {
                    since: Timestamp::now(),
                })?;
                return Ok(guard);
            }
            // Something the queue does not count may hold the repository for
            // hours, such as a mounted archive. The turn goes to a job that
            // can use it meanwhile.
            self.advance(Phase::WaitingForRepository)?;
            let guard = tokio::select! {
                biased;
                () = self.withdrawn() => return Err(NotAdmitted::Withdrawn),
                guard = repo_lock.acquire(self.repo_id) => guard,
            };
            if self.resume()? {
                return Ok(guard);
            }
            // Not kept while waiting for a turn, or a restore would wait too.
            drop(guard);
            self.turn().await?;
        }
    }
}

impl Drop for JobTicket {
    fn drop(&mut self) {
        self.queue.state().withdraw(|entry| entry.id == self.id);
    }
}

#[cfg(test)]
mod tests;
