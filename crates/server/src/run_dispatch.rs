// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Dispatching a schedule's targets outside the scheduler's own tick: a human
//! pressing Run now, and a host reconnecting with a run it missed while it was
//! unreachable. Both push a fresh config, send the run-now command, hold the
//! repository lock for the duration, and take part in power-session bookkeeping
//! identically - what differs is only how the run reads in the log, which is
//! what [`RunOrigin`] carries.

use std::fmt;

use shared::{
    job_queue::JobOrigin,
    protocol::{ServerToAgent, ServerToUi},
    time::Timestamp,
    types::{RepoId, ReportStatus, ScheduleType},
};

use crate::{
    AppState, borg_2,
    borg_2::AgentWithoutBorg2,
    db,
    db::job_queue::RunTarget,
    job_queue::{JobAgent, JobRepo, JobSpec, JobTicket, NotAdmitted},
    power, repo_jobs,
    repo_op_tracker::RepoOpTracker,
    ws::{
        completion_bus,
        registry::AgentRegistry,
        ui_broadcast::{ActiveBackupSnapshot, UiBroadcast},
    },
};

/// What asked for this run. Dispatch is identical either way; reading the log
/// afterwards, the difference is the whole story.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunOrigin {
    /// A human pressed Run now.
    Manual,
    /// A host reconnected carrying a run it missed while it was unreachable.
    CatchUp,
}

impl fmt::Display for RunOrigin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Manual => write!(f, "manual run"),
            Self::CatchUp => write!(f, "catch-up run"),
        }
    }
}

impl From<RunOrigin> for JobOrigin {
    fn from(origin: RunOrigin) -> Self {
        match origin {
            RunOrigin::Manual => Self::Manual,
            RunOrigin::CatchUp => Self::CatchUp,
        }
    }
}

/// Everything about a run that is the same for every target of it.
pub struct RunRequest {
    /// Repositories the run writes to, in write order. A schedule with several
    /// targets writes each of them, the same as its scheduler tick does.
    pub repo_ids: Vec<RepoId>,
    /// What the targets are being asked to do.
    pub schedule_type: ScheduleType,
    /// Schedule the run belongs to.
    pub schedule_id: i64,
    /// The schedule's cron expression, needed to advance `next_run_at` past
    /// this run the same way a scheduled tick does.
    pub cron_expression: String,
    /// When this run was asked for, recorded as the schedule's `last_run_at`
    /// once dispatch reaches a target - the moment the request was made, not
    /// whenever that target's backup happens to finish.
    pub now: Timestamp,
    /// Correlates this run's `backup_reports` rows and run events.
    pub run_id: String,
    /// What asked for the run.
    pub origin: RunOrigin,
}

/// Runs each (host, repository) pair in turn, returning how many of them the
/// command actually reached. Nothing runs concurrently: pairs sharing a
/// repository would be serialised by the repo lock anyway, and the order here -
/// host-major, then write order - is the one `list_due_schedules` hands the
/// scheduler, so a manual run writes the same copies in the same sequence a
/// scheduled one does.
///
/// A run that reaches a host clears the schedule's missed-backup streak the way
/// a scheduled one does - see [`reset_missed_streak_if_every_target_is_back`].
pub async fn run_targets_sequential(
    state: AppState,
    targets: Vec<db::ScheduleRunTarget>,
    request: RunRequest,
) -> usize {
    let mut dispatched: usize = 0;
    let mut marked_triggered = false;
    let run_target_of = |target: &db::ScheduleRunTarget, repo_id: RepoId| RunTarget {
        run_id: request.run_id.clone(),
        agent_id: target.agent_id,
        repo_id: repo_id.0,
    };
    let plan = state
        .repo_lock
        .jobs()
        .plan(targets.iter().flat_map(|target| {
            request
                .repo_ids
                .iter()
                .map(move |repo_id| run_target_of(target, *repo_id))
        }));
    for target in &targets {
        for repo_id in &request.repo_ids {
            plan.reached(&run_target_of(target, *repo_id));
            if run_target(&state, target, &request, *repo_id, &mut marked_triggered).await {
                dispatched = dispatched.saturating_add(1);
            }
        }
    }
    crate::open_checks::close_run(&state.pool, &request.run_id).await;
    dispatched
}

/// Clears the schedule's missed-backup streak as soon as a manual or caught-up
/// run reaches a host, rather than once the whole run has finished, so the
/// "N missed" warning goes away when the backup starts. (A scheduled tick does
/// the same in `scheduler::record_target_dispatched`, gated on its own per-target
/// outcomes instead, since unlike these runs a tick can record failures.)
///
/// Only when no *other* target of the schedule is unreachable right now: a Run
/// now limited to one host, or a catch-up for the one host that came back, must
/// not prop up a multi-target schedule whose second host is still down - that
/// one keeps counting toward the auto-disable threshold.
async fn reset_missed_streak_if_every_target_is_back(
    pool: &sqlx::PgPool,
    registry: &AgentRegistry,
    schedule_id: i64,
) {
    let targets_by_schedule =
        match db::get_schedule_target_agent_ids_by_schedule(pool, &[schedule_id]).await {
            Ok(targets) => targets,
            Err(e) => {
                tracing::error!(
                    schedule_id,
                    error = %e,
                    "failed to look up targets to reset the missed-backup streak"
                );
                return;
            }
        };
    let targets = targets_by_schedule
        .get(&schedule_id)
        .map_or(&[][..], |ids| ids.as_slice());
    for agent_id in targets {
        if !registry.is_connected(*agent_id).await {
            return;
        }
    }
    if let Err(e) = db::reset_schedule_consecutive_failures(pool, schedule_id).await {
        tracing::error!(
            schedule_id,
            error = %e,
            "failed to reset the missed-backup streak"
        );
    }
}

/// Returns whether the run-now command actually reached this target's agent.
async fn run_target(
    state: &AppState,
    target: &db::ScheduleRunTarget,
    request: &RunRequest,
    repo_id: RepoId,
    marked_triggered: &mut bool,
) -> bool {
    let schedule_id = request.schedule_id;
    let origin = request.origin;

    // Keyed by the repository's host, resolved once here and carried to the
    // release below, so both sides touch the same session even if the
    // repository is moved to another host while the run is in flight. A run
    // whose host cannot be resolved is not dispatched at all: running it
    // without a reservation on that host would let another run sharing the
    // host shut it down underneath this one.
    let (repo_host_id, repo) = match db::get_repo_by_id(&state.pool, repo_id.0).await {
        Ok(repo) => (repo.repo_host_id, JobRepo::from(&repo)),
        Err(e) => {
            tracing::error!(
                repo_id = repo_id.0,
                schedule_id,
                %origin,
                error = %e,
                "failed to load repo to reserve its host's power session; not dispatching"
            );
            return false;
        }
    };
    // Kept until this target is done with, whichever way that is.
    let Some(ticket) = wait_for_turn(state, target, request, repo).await else {
        return false;
    };

    // Reserved for the whole duration of this run, before dispatch, for the same
    // reason the scheduler reserves before its own wake attempt: a scheduled run
    // sharing this agent's host must not have it shut down out from under it just
    // because this run raced to finish and release first. Dispatch here never
    // wakes anything itself (unlike the scheduler's ensure_target_power) -- it
    // only participates in the tracker so it can't be the reason a host it's
    // still using gets torn down, and hands off actual teardown below once it's
    // done.
    let owner = power::HoldOwner::target(&request.run_id, target.agent_id, repo_id.0);
    state
        .power_sessions
        .reserve(power::PowerHostKey::Agent(target.agent_id), owner)
        .await;
    state
        .power_sessions
        .reserve(power::PowerHostKey::RepoHost(repo_host_id), owner)
        .await;

    let released = ReleasedTarget {
        agent_id: target.agent_id,
        repo_id: repo_id.0,
        reserved_repo_host: repo_host_id,
    };
    let Some(dependencies) = check_dependencies(state, target, request, released).await else {
        return false;
    };

    let Ok(_repo_guard) = ticket.lock_repository(&state.pool, &state.repo_lock).await else {
        log_cancelled_before_dispatch(target, request);
        release_target(state, target, request, &dependencies, released).await;
        return false;
    };

    // Subscribed only once the repo lock is held, right before the command
    // goes out: a receiver opened before queueing on the lock would buffer
    // the completion of the run that held it first, and the wait below would
    // take it as this run's own while this run is still going (#748).
    let rx = state.completion_bus.subscribe();
    let command_sent = match trigger_target(state, target, request, repo_id).await {
        TargetDispatch::Sent => true,
        TargetDispatch::CancelledBeforeDispatch => {
            log_cancelled_before_dispatch(target, request);
            release_target(state, target, request, &dependencies, released).await;
            return false;
        }
        TargetDispatch::AlreadyStarted => {
            tracing::info!(
                hostname = %target.hostname,
                schedule_id,
                %origin,
                "started already; not sending it again"
            );
            release_target(state, target, request, &dependencies, released).await;
            return false;
        }
        TargetDispatch::NotSent(unsent @ Unsent::NoBorg2(_)) => {
            close_unsent(state, target, request, unsent, &dependencies, released).await;
            return false;
        }
        TargetDispatch::NotSent(unsent) => match origin {
            // A manual backup stays `pending`, queued for the agent's reconnect.
            RunOrigin::Manual => false,
            RunOrigin::CatchUp => {
                close_unsent(state, target, request, unsent, &dependencies, released).await;
                return false;
            }
        },
    };

    // Reaching the first target of the run is what a scheduled tick's own
    // success path counts as "triggered", so this mirrors it here rather than
    // waiting for the whole run to finish - the schedule's `last_run_at`/
    // `next_run_at` must not still read as it did before this run started
    // just because the backup itself is still in flight.
    if command_sent && !*marked_triggered && record_schedule_triggered(state, request).await {
        *marked_triggered = true;
        reset_missed_streak_if_every_target_is_back(&state.pool, &state.registry, schedule_id)
            .await;
    }

    // Only a run that reached its agent is shown as running. A manual backup
    // that did not is in the DB as `pending`, which is what the UI reads as
    // queued and offers to cancel; the agent announces it itself once it has
    // reconnected and started it. Nothing here would ever end an operation
    // marked as running for it.
    if command_sent {
        let outcome = show_until_done(state, target, request, repo_id, rx).await;

        if outcome == completion_bus::CompletionOutcome::AgentDisconnected {
            tracing::warn!(
                hostname = %target.hostname,
                schedule_id,
                %origin,
                "agent disconnected before reporting completion"
            );
        }
    } else {
        state.ui_broadcast.send(ServerToUi::DataChanged);
    }

    release_target(state, target, request, &dependencies, released).await;
    command_sent
}

/// Shows `target` as running until its agent, which was just sent the run,
/// reports back or is lost, and says which.
async fn show_until_done(
    state: &AppState,
    target: &db::ScheduleRunTarget,
    request: &RunRequest,
    repo_id: RepoId,
    rx: tokio::sync::broadcast::Receiver<completion_bus::OperationOutcome>,
) -> completion_bus::CompletionOutcome {
    state
        .repo_op_tracker
        .set(
            repo_id.0,
            crate::scheduler::repo_op_kind_for(request.schedule_type),
            target.hostname.clone(),
            Some(target.agent_id),
        )
        .await;
    state.ui_broadcast.send(ServerToUi::RepoOpChanged {
        repo_id: repo_id.0,
        op: state.repo_op_tracker.get(repo_id.0).await,
    });
    if matches!(request.schedule_type, ScheduleType::Backup) {
        broadcast_backup_started(state, target, repo_id, request.schedule_id).await;
    }

    let awaited = completion_bus::AwaitedOperation {
        agent_id: target.agent_id,
        repo_id: repo_id.0,
        kind: request.schedule_type,
        run_id: Some(&request.run_id),
    };
    let outcome = completion_bus::wait_for_completion(&state.registry, rx, awaited).await;

    show_run_ended(
        &state.repo_op_tracker,
        &state.ui_broadcast,
        repo_id.0,
        target.agent_id,
    )
    .await;

    outcome
}

/// Waits in the job queue until `target` may run, however long that takes.
/// `None` when it was cancelled there, which settles its report, or when the
/// same run is in the queue already.
async fn wait_for_turn(
    state: &AppState,
    target: &db::ScheduleRunTarget,
    request: &RunRequest,
    repo: JobRepo,
) -> Option<JobTicket> {
    let spec = JobSpec {
        kind: crate::scheduler::repo_op_kind_for(request.schedule_type),
        origin: request.origin.into(),
        repo,
        agent: Some(JobAgent {
            id: target.agent_id,
            hostname: target.hostname.clone(),
        }),
        schedule_id: Some(request.schedule_id),
        run_id: Some(request.run_id.clone()),
        due_at: request.now,
    };
    state
        .repo_lock
        .jobs()
        .admit(&state.pool, spec)
        .await
        .inspect_err(|why| match why {
            NotAdmitted::AlreadyQueued => tracing::info!(
                hostname = %target.hostname,
                schedule_id = request.schedule_id,
                "in the job queue already; not queueing it again"
            ),
            NotAdmitted::Withdrawn | NotAdmitted::AlreadyWaiting => {
                log_cancelled_before_dispatch(target, request);
            }
        })
        .ok()
}

/// Stops showing the run that `agent_id` was doing on `repo_id`, and shows
/// what is still running there, if anything.
pub(crate) async fn show_run_ended(
    repo_op_tracker: &RepoOpTracker,
    ui_broadcast: &UiBroadcast,
    repo_id: i64,
    agent_id: i64,
) {
    let op = repo_op_tracker.finish_agent_run(repo_id, agent_id).await;
    ui_broadcast.send(ServerToUi::RepoOpChanged { repo_id, op });
}

/// A run cancelled before its command went out: nothing reached the agent,
/// so nothing will ever report back. There is no backup to show as started, no
/// completion to wait for, and no reason for a catch-up to try the run again.
fn log_cancelled_before_dispatch(target: &db::ScheduleRunTarget, request: &RunRequest) {
    tracing::info!(
        hostname = %target.hostname,
        schedule_id = request.schedule_id,
        origin = %request.origin,
        "cancelled before dispatch; not starting it"
    );
}

/// Closes a catch-up run whose command never reached its agent.
///
/// A dependency marker it was handed goes back to the poller, so the catch-up
/// is tried again rather than the wait silently ending. Its report is settled
/// as failed: unlike a manual run's, a catch-up's report is not handed to the
/// agent when it reconnects, so left `pending` it would read as a run still on
/// its way forever. A retry is a run of its own, with a report of its own.
/// Then everything the target held is released.
async fn close_unsent(
    state: &AppState,
    target: &db::ScheduleRunTarget,
    request: &RunRequest,
    unsent: Unsent,
    dependencies: &crate::dependencies::DependencyCheck,
    released: ReleasedTarget,
) {
    tracing::warn!(
        hostname = %target.hostname,
        schedule_id = request.schedule_id,
        origin = %request.origin,
        reason = ?unsent,
        "not sent; closing its report"
    );
    crate::dependencies::wait_again(&state.pool, dispatched_run(target, request), None).await;
    if let Err(e) = db::settle_pending_report_for_target(
        &state.pool,
        &request.run_id,
        target.agent_id,
        released.repo_id,
        ReportStatus::Failed,
        &unsent.reason(&target.hostname),
    )
    .await
    {
        tracing::error!(
            hostname = %target.hostname,
            schedule_id = request.schedule_id,
            repo_id = released.repo_id,
            error = %e,
            "failed to settle the report of a catch-up run that was not sent"
        );
    }
    release_target(state, target, request, dependencies, released).await;
}

/// Releases what a target held for its run once the run is over there:
/// first the dependencies its check holds on to, then its own hosts.
async fn release_target(
    state: &AppState,
    target: &db::ScheduleRunTarget,
    request: &RunRequest,
    dependencies: &crate::dependencies::DependencyCheck,
    released: ReleasedTarget,
) {
    crate::dependencies::release(
        power_ctx(state),
        dependencies,
        run_event_site(target, request, released.repo_id),
    )
    .await;
    release_target_power(state, released, request, &target.hostname).await;
}

fn run_event_site<'a>(
    target: &'a db::ScheduleRunTarget,
    request: &'a RunRequest,
    repo_id: i64,
) -> power::RunEventSite<'a> {
    power::RunEventSite {
        run_id: &request.run_id,
        agent_id: target.agent_id,
        repo_id,
        hostname: &target.hostname,
    }
}

fn dispatched_run<'a>(
    target: &db::ScheduleRunTarget,
    request: &'a RunRequest,
) -> crate::dependencies::DispatchedRun<'a> {
    crate::dependencies::DispatchedRun {
        schedule_id: request.schedule_id,
        agent_id: target.agent_id,
        run_id: &request.run_id,
        now: request.now,
    }
}

fn power_ctx(state: &AppState) -> power::PowerCtx<'_> {
    power::PowerCtx {
        pool: &state.pool,
        registry: &state.registry,
        ui_broadcast: &state.ui_broadcast,
        power_sessions: &state.power_sessions,
    }
}

/// Checks the dependencies a backup's target needs before anything is sent,
/// without waking them - see the `dependencies` module. Returns what the check
/// holds on to until the run is done, or `None` when a dependency did not
/// answer: the run is then reported and every reservation of this target
/// released, and it must not be dispatched.
async fn check_dependencies(
    state: &AppState,
    target: &db::ScheduleRunTarget,
    request: &RunRequest,
    released: ReleasedTarget,
) -> Option<crate::dependencies::DependencyCheck> {
    if !matches!(request.schedule_type, ScheduleType::Backup) {
        return Some(crate::dependencies::DependencyCheck::default());
    }
    let power_ctx = power_ctx(state);
    let site = run_event_site(target, request, released.repo_id);
    let dependencies = crate::dependencies::check(
        power_ctx,
        request.schedule_id,
        site,
        crate::dependencies::WakePolicy::CheckOnly,
    )
    .await;
    let Some(down) = &dependencies.down else {
        return Some(dependencies);
    };
    tracing::warn!(
        hostname = %target.hostname,
        schedule_id = request.schedule_id,
        origin = %request.origin,
        dependency = %down.name,
        "a dependency did not answer; not dispatching"
    );
    crate::dependencies::report_dispatch_down(
        &state.pool,
        request.origin,
        dispatched_run(target, request),
        down,
    )
    .await;
    crate::dependencies::release(power_ctx, &dependencies, site).await;
    release_target_power(state, released, request, &target.hostname).await;
    None
}

/// Advances the schedule's `last_run_at` to `request.now` and `next_run_at` to
/// the next cron occurrence from this moment, via the same [`db::advance_schedule_run`]
/// helper `scheduler::mark_schedule_triggered_once` uses for a scheduled
/// tick's own successful dispatch. Without this, a manual "Run now" or a
/// caught-up run left the schedule looking exactly as overdue as before it
/// ran: the Overview page's "Last run" never moved, and a later scheduled
/// tick could re-trigger the very occurrence this run just covered.
///
/// Returns whether the bookkeeping actually landed, so the caller only counts
/// this run as having triggered the schedule once it truly has - the same
/// contract [`db::advance_schedule_run`] gives the scheduler.
async fn record_schedule_triggered(state: &AppState, request: &RunRequest) -> bool {
    let schedule_id = request.schedule_id;
    let tz = match db::get_schedule_timezone(&state.pool).await {
        Ok(tz) => tz,
        Err(e) => {
            tracing::error!(
                schedule_id,
                error = %e,
                "failed to load timezone, not marking schedule triggered"
            );
            return false;
        }
    };
    db::advance_schedule_run(
        &state.pool,
        schedule_id,
        &request.cron_expression,
        &tz,
        request.now,
    )
    .await
}

/// Releases this run's `PowerSessionTracker` reservations, tearing down
/// whichever host(s) it was the last participant on -- mirroring `scheduler.rs`'s
/// `teardown_power_for_target`, but dispatch here never wakes anything itself, so
/// there's no pre-run snapshot to re-fetch: the current agent/repo rows are simply
/// fetched fresh. A row fetch failure is logged and that host's teardown skipped,
/// matching `ensure_target_power`'s existing best-effort convention.
async fn release_target_power(
    state: &AppState,
    target: ReleasedTarget,
    request: &RunRequest,
    hostname: &str,
) {
    let ReleasedTarget {
        agent_id,
        repo_id,
        reserved_repo_host: repo_host_id,
    } = target;
    let origin = request.origin;
    let run_id = request.run_id.as_str();
    let owner = power::HoldOwner::target(run_id, agent_id, repo_id);
    let power_ctx = power::PowerCtx {
        pool: &state.pool,
        registry: &state.registry,
        ui_broadcast: &state.ui_broadcast,
        power_sessions: &state.power_sessions,
    };
    match db::get_agent_by_id(&state.pool, agent_id).await {
        Ok(agent) => power::teardown_agent_power(power_ctx, &agent, repo_id, run_id).await,
        Err(e) => {
            tracing::warn!(agent_id, error = %e, %origin, "failed to load agent for power teardown");
            // teardown_agent_power would otherwise have released this --
            // without it, the reservation's count never reaches zero again,
            // permanently disabling shutdown/stop for this host. There's no
            // fresh row to act on, so this is a best-effort release of the
            // bookkeeping alone, with no SSH action attempted.
            state
                .power_sessions
                .end(power::PowerHostKey::Agent(agent_id), owner)
                .await;
        }
    }
    match db::get_repo_by_id(&state.pool, repo_id).await {
        Ok(repo) => {
            power::teardown_repo_power(power_ctx, &repo, repo_host_id, agent_id, run_id, hostname)
                .await;
        }
        Err(e) => {
            tracing::warn!(repo_id, error = %e, %origin, "failed to load repo for power teardown");
            state
                .power_sessions
                .end(power::PowerHostKey::RepoHost(repo_host_id), owner)
                .await;
        }
    }
}

/// The reservations one finished target holds, handed to
/// [`release_target_power`].
#[derive(Debug, Clone, Copy)]
struct ReleasedTarget {
    agent_id: i64,
    repo_id: i64,
    /// The repository host reserved when the run started.
    reserved_repo_host: i64,
}

/// What [`trigger_target`] did with one target.
#[derive(Debug, Clone, PartialEq, Eq)]
enum TargetDispatch {
    /// The run-now command reached the agent.
    Sent,
    /// The run-now command did not go out, for the reason given.
    NotSent(Unsent),
    /// The run was cancelled before its command went out, so none was sent.
    CancelledBeforeDispatch,
    /// The agent has started the run already, so no second command was sent.
    AlreadyStarted,
}

/// Why a run's command did not reach its agent.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Unsent {
    /// The agent was not connected for the config push or for the command.
    AgentNotConnected,
    /// The agent's configuration could not be assembled.
    ConfigError,
    /// The agent does not have the borg the repository needs.
    NoBorg2(AgentWithoutBorg2),
}

impl Unsent {
    /// Why a run with this outcome was not run, as its report reads.
    fn reason(&self, hostname: &str) -> String {
        match self {
            Self::AgentNotConnected => format!(
                "not run: agent '{hostname}' was not connected when the catch-up run was sent"
            ),
            Self::ConfigError => {
                format!("not run: the configuration for agent '{hostname}' could not be assembled")
            }
            Self::NoBorg2(why) => format!("not run: {why}"),
        }
    }
}

/// [`trigger_target`], reduced to whether the command was actually sent (i.e.
/// the agent was reachable for both steps).
#[cfg(test)]
async fn push_config_and_trigger_target(
    state: &AppState,
    target: &db::ScheduleRunTarget,
    request: &RunRequest,
    repo_id: RepoId,
) -> bool {
    trigger_target(state, target, request, repo_id).await == TargetDispatch::Sent
}

/// Pushes a fresh config to the target agent, then sends the run-now command for
/// the schedule type, unless the run was cancelled in the meantime - see
/// [`send_trigger`].
async fn trigger_target(
    state: &AppState,
    target: &db::ScheduleRunTarget,
    request: &RunRequest,
    repo_id: RepoId,
) -> TargetDispatch {
    let origin = request.origin;
    let schedule_id = request.schedule_id;
    if let Err(unsent) = check_borg(state, target, repo_id).await {
        return TargetDispatch::NotSent(unsent);
    }
    let config = crate::borg_2::config_message(
        &state.pool,
        &state.registry,
        &state.encryption_key,
        target.agent_id,
    );
    let config_pushed = match config.await {
        Ok(config) => {
            if state
                .registry
                .send_to(target.agent_id, config)
                .await
                .is_ok()
            {
                Ok(())
            } else {
                tracing::warn!(
                    hostname = %target.hostname,
                    %origin,
                    "agent not connected for config push"
                );
                Err(Unsent::AgentNotConnected)
            }
        }
        Err(e) => {
            tracing::warn!(
                hostname = %target.hostname,
                error = %e,
                %origin,
                "failed to assemble config"
            );
            Err(Unsent::ConfigError)
        }
    };

    if let Err(unsent) = config_pushed {
        return TargetDispatch::NotSent(unsent);
    }

    let msg = match request.schedule_type {
        ScheduleType::Check => ServerToAgent::RunCheckNow {
            repo_id,
            request_id: None,
        },
        ScheduleType::Verify => ServerToAgent::RunVerifyNow {
            repo_id,
            request_id: None,
        },
        ScheduleType::Backup => ServerToAgent::RunBackupNow {
            repo_id,
            schedule_id: Some(schedule_id),
            request_id: None,
            run_id: Some(request.run_id.clone()),
        },
    };

    let site = run_event_site(target, request, repo_id.0);
    match send_trigger(&state.pool, &state.registry, site, msg).await {
        Ok(TriggerSent::Sent) => {
            tracing::info!(
                hostname = %target.hostname,
                schedule_id,
                %origin,
                "triggered"
            );
            TargetDispatch::Sent
        }
        Ok(TriggerSent::CancelledBeforeDispatch) => TargetDispatch::CancelledBeforeDispatch,
        Ok(TriggerSent::AlreadyStarted) => TargetDispatch::AlreadyStarted,
        Err(e) => {
            tracing::warn!(
                hostname = %target.hostname,
                error = %e,
                %origin,
                "agent not connected"
            );
            TargetDispatch::NotSent(Unsent::AgentNotConnected)
        }
    }
}

/// Checks that the agent has the borg the repository needs.
async fn check_borg(
    state: &AppState,
    target: &db::ScheduleRunTarget,
    repo_id: RepoId,
) -> Result<(), Unsent> {
    let version = db::get_repo_borg_version(&state.pool, repo_id.0)
        .await
        .map_err(|e| {
            tracing::warn!(repo_id = repo_id.0, error = %e, "failed to read the borg version");
            Unsent::ConfigError
        })?;
    borg_2::agent_can_open(&state.registry, target.agent_id, &target.hostname, version)
        .await
        .map_err(Unsent::NoBorg2)
}

/// What [`send_trigger`] did with a trigger the agent was there to receive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TriggerSent {
    /// The trigger went out.
    Sent,
    /// The run was cancelled before its trigger went out, so it was not sent.
    CancelledBeforeDispatch,
    /// The agent has started the run already, so it was not sent again.
    AlreadyStarted,
}

/// Sends a run's trigger (`RunBackupNow` and the like) to its agent, unless
/// the run was cancelled, or has started, since its pending report was
/// recorded. Every
/// dispatch of a run - a scheduled tick, Run now and a catch-up - sends it
/// through here.
///
/// A cancel sends `CancelBackup` at once, while a dispatch first wakes hosts,
/// waits for the repository and pushes a config. Without this check the
/// cancel could reach the agent first: the agent, running nothing yet, would
/// answer that it has nothing to cancel, and then run the backup anyway, its
/// report matching no run.
///
/// The report rows stay locked until the trigger is queued for the agent, and
/// [`db::dispatch::cancel_pending_backup_reports`] waits for that lock, so the cancel's
/// own `CancelBackup` can only be queued after the trigger. The agent handles
/// both in order, so it cancels the run it was just given.
///
/// A failed check is logged and the trigger sent all the same, as it was
/// before runs could be cancelled ahead of their dispatch.
///
/// # Errors
///
/// Returns the trigger back if the agent is not connected.
pub(crate) async fn send_trigger(
    pool: &sqlx::PgPool,
    registry: &AgentRegistry,
    target: power::RunEventSite<'_>,
    msg: ServerToAgent,
) -> Result<TriggerSent, Box<tokio::sync::mpsc::error::SendError<ServerToAgent>>> {
    let power::RunEventSite {
        run_id,
        agent_id,
        repo_id,
        hostname,
    } = target;
    let is_check = matches!(
        msg,
        ServerToAgent::RunCheckNow { .. } | ServerToAgent::RunVerifyNow { .. }
    );
    // Before the lock, which holds a database connection of its own.
    let trigger = repo_jobs::prepare(pool, registry, agent_id, msg).await;
    let lock = match db::dispatch::lock_report_for_dispatch(pool, run_id, agent_id, repo_id).await {
        Ok(db::dispatch::DispatchLock::Cancelled) => {
            trigger.discard(pool).await;
            return Ok(TriggerSent::CancelledBeforeDispatch);
        }
        Ok(db::dispatch::DispatchLock::AlreadyStarted) => {
            trigger.discard(pool).await;
            return Ok(TriggerSent::AlreadyStarted);
        }
        Ok(db::dispatch::DispatchLock::Locked(tx)) => Some(tx),
        Err(e) => {
            tracing::error!(
                hostname = %hostname,
                repo_id,
                error = %e,
                "failed to check whether the run was cancelled; sending its trigger anyway"
            );
            None
        }
    };
    // Before it is sent: the result can be in before the sender goes on.
    if is_check {
        crate::open_checks::set_sent(pool, target, true).await;
    }
    let sent = trigger.send(pool, registry).await;
    if is_check && sent.is_err() {
        crate::open_checks::set_sent(pool, target, false).await;
    }
    if let Some(tx) = lock {
        // Nothing was written: committing only releases the lock, and a
        // failure to do so releases it just the same when the connection
        // drops the transaction.
        let _released = tx.commit().await;
    }
    sent.map(|()| TriggerSent::Sent)
}

async fn broadcast_backup_started(
    state: &AppState,
    target: &db::ScheduleRunTarget,
    repo_id: RepoId,
    schedule_id: i64,
) {
    if let Ok(target_name) = db::get_repo_name(&state.pool, repo_id.0).await {
        let started_at = Timestamp::now();
        state.ui_broadcast.set_active_backup(ActiveBackupSnapshot {
            hostname: target.hostname.clone(),
            agent_id: target.agent_id,
            target_name: target_name.clone(),
            archive_name: None,
            schedule_id: Some(schedule_id),
            repo_id: repo_id.0,
            progress_line: None,
            hook_lines: std::collections::VecDeque::new(),
            started_at,
        });
        state.ui_broadcast.send(ServerToUi::BackupStarted {
            hostname: target.hostname.clone(),
            agent_id: target.agent_id,
            target_name,
            archive_name: None,
            schedule_id: Some(schedule_id),
            started_at,
        });
    }
    state.ui_broadcast.send(ServerToUi::DataChanged);
}

#[cfg(test)]
mod tests {
    use db::InsertRepoParams;

    use super::*;

    #[test]
    fn run_origin_reads_as_the_kind_of_run_it_names() {
        assert_eq!(RunOrigin::Manual.to_string(), "manual run");
        assert_eq!(RunOrigin::CatchUp.to_string(), "catch-up run");
    }

    /// The key material this module's tests derive their encryption key from.
    const TEST_KEY_MATERIAL: &[u8] = b"run-dispatch-power-test-key";

    fn test_app_state(pool: sqlx::PgPool) -> AppState {
        crate::test_support::build_test_state(pool, TEST_KEY_MATERIAL)
    }

    /// Puts both of a target's hosts in the state a finished run leaves behind:
    /// reserved and recorded as woken. `siblings` is how many *other* runs are
    /// holding the same two hosts at the same time.
    async fn reserve_woken_hosts(
        state: &AppState,
        agent_id: i64,
        repo_host_id: i64,
        siblings: usize,
    ) {
        for key in [
            power::PowerHostKey::Agent(agent_id),
            power::PowerHostKey::RepoHost(repo_host_id),
        ] {
            for _ in 0..=siblings {
                state
                    .power_sessions
                    .reserve(key, crate::power::TEST_HOLD)
                    .await;
            }
            state.power_sessions.record_outcome(key, true, false).await;
        }
    }

    /// Releases the pair the way a finished run does.
    async fn release_after_run(state: &AppState, agent_id: i64, repo: &db::RepoRow, run_id: &str) {
        release_target_power(
            state,
            ReleasedTarget {
                agent_id,
                repo_id: repo.id,
                reserved_repo_host: repo.repo_host_id,
            },
            &RunRequest {
                repo_ids: vec![RepoId(repo.id)],
                schedule_type: ScheduleType::Backup,
                schedule_id: 1,
                cron_expression: "0 2 * * *".to_owned(),
                now: Timestamp::now(),
                run_id: run_id.to_owned(),
                origin: RunOrigin::Manual,
            },
            "manual-power-host",
        )
        .await;
    }

    async fn insert_power_enabled_agent_and_repo(
        pool: &sqlx::PgPool,
    ) -> (db::AgentRow, db::RepoRow) {
        let agent = db::insert_agent(pool, "manual-power-host", None, "hash", None, None)
            .await
            .unwrap();
        let agent = crate::test_support::update_agent_power(
            pool,
            agent.id,
            crate::test_support::unanswered_shutdown_power(true),
        )
        .await
        .unwrap();

        let passphrase_encrypted = shared::crypto::encrypt_passphrase(
            "test-pass",
            &shared::crypto::derive_key(b"test-secret-key-for-schedules").unwrap(),
        )
        .unwrap();
        let repo = db::insert_repo(
            pool,
            &InsertRepoParams {
                name: "manual-power-repo",
                repo_path: "/backup/test",
                ssh_user: "borg",
                ssh_host: "127.0.0.1",
                ssh_port: 1,
                passphrase_encrypted: &passphrase_encrypted,
                compression: "lz4",
                encryption: "repokey",
                owner_id: None,
                sync_schedule: None,
            },
        )
        .await
        .unwrap();
        crate::test_support::update_repo_host_power(
            pool,
            repo.repo_host_id,
            crate::test_support::RepoPowerPatch {
                wake_enabled: true,
                wake_mac_address: Some("3C:97:0E:2B:9A:44"),
                wake_broadcast_address: None,
                wake_timeout_seconds: 180,
                shutdown_after_backup: true,
            },
        )
        .await
        .unwrap();
        let repo = db::get_repo_by_id(pool, repo.id).await.unwrap();

        (agent, repo)
    }

    /// An agent, a repository `assemble_config` can actually build a config
    /// for (passphrase encrypted with this module's own `TEST_KEY_MATERIAL`,
    /// matching `test_app_state`'s encryption key, and an SSH host key set -
    /// mirroring `scheduler.rs`'s own `setup_due_schedule`), and a schedule
    /// with one target on that agent.
    async fn insert_schedule_with_target(
        pool: &sqlx::PgPool,
        hostname: &str,
        cron_expression: &str,
    ) -> (db::AgentRow, db::RepoRow, db::ScheduleRow) {
        let agent = db::insert_agent(pool, hostname, None, "hash", None, None)
            .await
            .unwrap();
        let passphrase_encrypted = shared::crypto::encrypt_passphrase(
            "test-pass",
            &shared::crypto::derive_key(TEST_KEY_MATERIAL).unwrap(),
        )
        .unwrap();
        let repo = db::insert_repo(
            pool,
            &InsertRepoParams {
                name: &format!("{hostname}-repo"),
                repo_path: "/backup/test",
                ssh_user: "borg",
                ssh_host: "127.0.0.1",
                ssh_port: 22,
                passphrase_encrypted: &passphrase_encrypted,
                compression: "lz4",
                encryption: "none",
                owner_id: None,
                sync_schedule: None,
            },
        )
        .await
        .unwrap();
        db::update_repo_ssh_host_key(pool, repo.id, "ssh-ed25519 AAAATEST")
            .await
            .unwrap();
        let schedule = db::insert_schedule(
            pool,
            repo.id,
            &db::ScheduleParams {
                keep_yearly: 0,
                ..db::ScheduleParams::for_test("run-dispatch-test-schedule", cron_expression)
            },
            None,
        )
        .await
        .unwrap();
        db::insert_schedule_targets(pool, schedule.id, &[(agent.id, 0)])
            .await
            .unwrap();
        (agent, repo, schedule)
    }

    /// Regression test for the "manual runs don't update the schedule's last
    /// run" bug: `record_schedule_triggered` is the piece `run_target` calls
    /// once dispatch reaches a target, and on its own must advance both
    /// `last_run_at` (to the moment the run was asked for) and `next_run_at`
    /// (to the next cron occurrence from it) - exactly what
    /// `scheduler::mark_schedule_triggered_once` does for a scheduled tick.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn record_schedule_triggered_advances_last_run_and_next_run_at(pool: sqlx::PgPool) {
        let (_agent, _repo, schedule) =
            insert_schedule_with_target(&pool, "record-triggered-host", "0 2 * * *").await;
        let state = test_app_state(pool.clone());
        let now = Timestamp::now();

        record_schedule_triggered(
            &state,
            &RunRequest {
                repo_ids: vec![],
                schedule_type: ScheduleType::Backup,
                schedule_id: schedule.id,
                cron_expression: schedule.cron_expression.clone(),
                now,
                run_id: "run-record-triggered".to_owned(),
                origin: RunOrigin::Manual,
            },
        )
        .await;

        let updated = db::get_schedule_by_id(&pool, schedule.id).await.unwrap();
        assert_eq!(
            updated.last_run_at.map(Timestamp::unix_secs),
            Some(now.unix_secs()),
            "last_run_at must advance to the moment the run was asked for"
        );
        assert!(
            updated.next_run_at.is_some_and(|next| next > now),
            "next_run_at must advance past this run, not stay at whatever it was before"
        );
    }

    /// Plays the agent's part of a backup: once `rx` - its end of the
    /// registry channel - receives the backup trigger, reports that backup
    /// done. Returns without reporting if the channel closes first.
    ///
    /// Waits for the trigger rather than publishing up front, since the
    /// waiter subscribes only right before the trigger goes out (#748): an
    /// outcome published any earlier is, correctly, never seen.
    async fn complete_backup_once_triggered(
        bus: &completion_bus::CompletionBus,
        rx: &mut tokio::sync::mpsc::Receiver<ServerToAgent>,
        agent_id: i64,
        repo_id: i64,
    ) {
        while let Some(message) = rx.recv().await {
            if matches!(message, ServerToAgent::RunBackupNow { .. }) {
                bus.publish(completion_bus::OperationOutcome {
                    agent_id,
                    repo_id,
                    kind: ScheduleType::Backup,
                    run_id: None,
                    success: true,
                });
                return;
            }
        }
    }

    /// A Run now of `schedule`'s backup on `agent` as `run_id`: the target
    /// and the request `run_target` takes for it.
    fn manual_backup(
        agent: &db::AgentRow,
        repo: &db::RepoRow,
        schedule: &db::ScheduleRow,
        run_id: &str,
    ) -> (db::ScheduleRunTarget, RunRequest) {
        let target = db::ScheduleRunTarget {
            agent_id: agent.id,
            hostname: agent.hostname.clone(),
        };
        let request = RunRequest {
            repo_ids: vec![RepoId(repo.id)],
            schedule_type: ScheduleType::Backup,
            schedule_id: schedule.id,
            cron_expression: schedule.cron_expression.clone(),
            now: Timestamp::now(),
            run_id: run_id.to_owned(),
            origin: RunOrigin::Manual,
        };
        (target, request)
    }

    /// Dispatches `run_target` against a freshly registered (but otherwise
    /// silent) agent for a one-target schedule with the given
    /// `cron_expression`, publishing a successful completion concurrently so
    /// the wait inside `run_target` resolves immediately instead of idling on
    /// the connectivity-poll interval - see `wait_for_completion`'s own
    /// `poll_interval`. Returns whether the schedule was marked triggered and
    /// the schedule row re-fetched afterwards, so the success- and
    /// failure-path tests below can share this setup instead of each
    /// repeating it.
    async fn dispatch_against_live_agent(
        pool: &sqlx::PgPool,
        hostname: &str,
        cron_expression: &str,
        run_id: &str,
    ) -> (bool, db::ScheduleRow) {
        let (agent, repo, schedule) =
            insert_schedule_with_target(pool, hostname, cron_expression).await;
        let state = test_app_state(pool.clone());
        let (tx, mut rx) = tokio::sync::mpsc::channel(32);
        state
            .registry
            .register(agent.id, tx, false, None, None)
            .await;

        let (target, request) = manual_backup(&agent, &repo, &schedule, run_id);
        let mut marked_triggered = false;

        tokio::join!(
            run_target(
                &state,
                &target,
                &request,
                RepoId(repo.id),
                &mut marked_triggered
            ),
            complete_backup_once_triggered(&state.completion_bus, &mut rx, agent.id, repo.id)
        );

        let updated = db::get_schedule_by_id(pool, schedule.id).await.unwrap();
        (marked_triggered, updated)
    }

    /// The `run_id` of the next backup trigger `rx` - the agent's end of the
    /// registry channel - receives, skipping the config pushes ahead of it.
    async fn next_backup_trigger(rx: &mut tokio::sync::mpsc::Receiver<ServerToAgent>) -> String {
        let wait = async {
            loop {
                let message = rx.recv().await.expect("registry channel open");
                if let ServerToAgent::RunBackupNow { run_id, .. } = message {
                    break run_id.expect("a run's trigger carries its run_id");
                }
            }
        };
        tokio::time::timeout(std::time::Duration::from_secs(10), wait)
            .await
            .expect("the backup must be triggered")
    }

    /// #748: a run queued on the repo lock behind another run of the same
    /// agent and repository must not take that run's completion as its own.
    /// Had it subscribed before queueing, the first run's completion would
    /// sit in its receiver, and once it got the lock and sent its own command
    /// it would return at once - releasing the lock, the op tracker and its
    /// hold on the host while its own backup was still running.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_queued_run_does_not_take_the_previous_runs_completion_as_its_own(
        pool: sqlx::PgPool,
    ) {
        let (agent, repo, schedule) =
            insert_schedule_with_target(&pool, "queued-run-host", "0 2 * * *").await;
        let state = test_app_state(pool.clone());
        let (tx, mut rx) = tokio::sync::mpsc::channel(32);
        state
            .registry
            .register(agent.id, tx, false, None, None)
            .await;
        let spawn_run = |run_id: &str| {
            let state = state.clone();
            let (target, request) = manual_backup(&agent, &repo, &schedule, run_id);
            let repo_id = RepoId(repo.id);
            tokio::spawn(async move {
                let mut marked_triggered = false;
                run_target(&state, &target, &request, repo_id, &mut marked_triggered).await
            })
        };
        let finish = |run: tokio::task::JoinHandle<bool>| async move {
            tokio::time::timeout(std::time::Duration::from_secs(10), run)
                .await
                .expect("the run must finish once its own backup reports back")
                .expect("the run must not panic")
        };
        let complete_backup = || {
            state
                .completion_bus
                .publish(completion_bus::OperationOutcome {
                    agent_id: agent.id,
                    repo_id: repo.id,
                    kind: ScheduleType::Backup,
                    run_id: None,
                    success: true,
                });
        };

        let first = spawn_run("first-run");
        assert_eq!(next_backup_trigger(&mut rx).await, "first-run");

        let second = spawn_run("second-run");
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while state.repo_lock.queued(repo.id).await == 0 {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the second run must queue on the repo lock the first one holds");

        complete_backup();
        assert!(finish(first).await, "the first run reached its agent");

        assert_eq!(
            next_backup_trigger(&mut rx).await,
            "second-run",
            "the second run must take the lock and send its own command"
        );
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        assert!(
            !second.is_finished(),
            "the second run must keep waiting for its own backup, not end on the first one's \
             completion"
        );
        assert!(
            state.repo_op_tracker.get(repo.id).await.is_some(),
            "the repository must still show the second run's backup as running"
        );

        complete_backup();
        assert!(finish(second).await, "the second run reached its agent");
        assert!(state.repo_op_tracker.get(repo.id).await.is_none());
    }

    /// A run started by hand and cancelled in the job queue is not sent,
    /// whether it was waiting for its turn or for its repository.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_run_cancelled_in_the_job_queue_is_not_sent(pool: sqlx::PgPool) {
        let (agent, repo, schedule) =
            insert_schedule_with_target(&pool, "queue-cancel-host", "0 2 * * *").await;
        let state = test_app_state(pool.clone());
        let (tx, mut rx) = tokio::sync::mpsc::channel(32);
        state
            .registry
            .register(agent.id, tx, false, None, None)
            .await;
        let jobs = state.repo_lock.jobs();
        let (target, request) = manual_backup(&agent, &repo, &schedule, "queue-cancel");
        let mut marked = false;
        let cancelled_while = |reason| async move {
            crate::test_support::wait_until_held_up(jobs, reason).await;
            assert_eq!(jobs.withdraw_for_schedule(schedule.id), 1);
        };

        let turn = crate::test_support::take_the_only_turn(&pool, jobs).await;
        let _held = state.repo_lock.acquire(repo.id).await;
        let (sent, ()) = tokio::join!(
            run_target(&state, &target, &request, RepoId(repo.id), &mut marked),
            cancelled_while(shared::job_queue::JobWaitReason::OverallLimit),
        );
        assert!(!sent);

        drop(turn);
        let (sent, ()) = tokio::join!(
            run_target(&state, &target, &request, RepoId(repo.id), &mut marked),
            cancelled_while(shared::job_queue::JobWaitReason::Repository),
        );
        assert!(!sent);

        assert!(!marked, "nothing was dispatched");
        assert!(rx.try_recv().is_err(), "nothing may reach the agent");
        assert_eq!(jobs.list().len(), 0);
    }

    /// The end of a run takes down only its own backup: another agent that is
    /// backing up into the same repository stays shown, and busy.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn the_end_of_a_run_leaves_another_agents_backup_shown(pool: sqlx::PgPool) {
        let (agent, repo, schedule) =
            insert_schedule_with_target(&pool, "shared-repo-host", "0 2 * * *").await;
        let other_agent_id = agent.id.saturating_add(1);
        let state = test_app_state(pool.clone());
        let (tx, mut rx) = tokio::sync::mpsc::channel(32);
        state
            .registry
            .register(agent.id, tx, false, None, None)
            .await;
        let run = {
            let state = state.clone();
            let (target, request) = manual_backup(&agent, &repo, &schedule, "own-run");
            let repo_id = RepoId(repo.id);
            tokio::spawn(async move {
                let mut marked_triggered = false;
                run_target(&state, &target, &request, repo_id, &mut marked_triggered).await
            })
        };
        next_backup_trigger(&mut rx).await;
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while !state.repo_op_tracker.agent_is_busy(agent.id).await {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the run must be shown once its command went out");
        state
            .repo_op_tracker
            .start_agent_backup(repo.id, other_agent_id, "other-host".to_owned())
            .await;

        state
            .completion_bus
            .publish(completion_bus::OperationOutcome {
                agent_id: agent.id,
                repo_id: repo.id,
                kind: ScheduleType::Backup,
                run_id: None,
                success: true,
            });
        let reached = tokio::time::timeout(std::time::Duration::from_secs(10), run)
            .await
            .expect("the run must finish once its backup reports back")
            .expect("the run must not panic");

        assert!(reached);
        let shown = state.repo_op_tracker.get(repo.id).await;
        assert_eq!(shown.map(|op| op.actor).as_deref(), Some("other-host"));
        assert!(!state.repo_op_tracker.agent_is_busy(agent.id).await);
    }

    /// A check is shown as the operation it is while it runs, not as a backup
    /// in progress.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_manual_check_is_shown_as_a_check_while_it_runs(pool: sqlx::PgPool) {
        let (agent, repo, schedule) =
            insert_schedule_with_target(&pool, "manual-check-host", "0 2 * * *").await;
        let state = test_app_state(pool.clone());
        let (tx, _rx) = tokio::sync::mpsc::channel(32);
        state
            .registry
            .register(agent.id, tx, false, None, None)
            .await;
        let mut ui_rx = state.ui_broadcast.subscribe();
        let (target, request) = manual_backup(&agent, &repo, &schedule, "manual-check-run");
        let request = RunRequest {
            schedule_type: ScheduleType::Check,
            ..request
        };

        let finish_once_shown = async {
            let shown = tokio::time::timeout(std::time::Duration::from_secs(10), ui_rx.recv())
                .await
                .expect("the check must be announced")
                .unwrap();
            assert!(state.ui_broadcast.current_active_backups().is_empty());
            state
                .completion_bus
                .publish(completion_bus::OperationOutcome {
                    agent_id: agent.id,
                    repo_id: repo.id,
                    kind: ScheduleType::Check,
                    run_id: None,
                    success: true,
                });
            shown
        };
        let mut marked_triggered = false;
        let (sent, shown) = tokio::join!(
            run_target(
                &state,
                &target,
                &request,
                RepoId(repo.id),
                &mut marked_triggered
            ),
            finish_once_shown
        );

        assert!(sent);
        assert!(
            matches!(
                &shown,
                ServerToUi::RepoOpChanged { op: Some(op), .. }
                    if op.kind == shared::protocol::RepoOpKind::AgentCheck
            ),
            "{shown:?}"
        );
        assert_eq!(
            crate::test_support::jobs_on_record(&pool, agent.id).await,
            [crate::repo_jobs::RepoJobKind::Check],
            "the relay signs its logins"
        );
        assert!(!state.repo_op_tracker.any_active().await);
    }

    /// Nothing ends an operation for a backup that reached no agent, so a run
    /// queued for an offline host must not mark its repository busy or read as
    /// a backup in progress. The UI is told to look at its pending report.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_manual_backup_to_an_offline_agent_leaves_the_repo_idle(pool: sqlx::PgPool) {
        let (agent, repo, schedule) =
            insert_schedule_with_target(&pool, "offline-manual-host", "0 2 * * *").await;
        let state = test_app_state(pool.clone());
        let mut ui_rx = state.ui_broadcast.subscribe();
        let (target, request) = manual_backup(&agent, &repo, &schedule, "offline-manual-run");

        let sent = run_target(&state, &target, &request, RepoId(repo.id), &mut false).await;

        assert!(!sent, "no agent was there to send the run to");
        assert!(!state.repo_op_tracker.any_active().await);
        assert!(state.ui_broadcast.current_active_backups().is_empty());
        let events: Vec<_> = std::iter::from_fn(|| ui_rx.try_recv().ok()).collect();
        assert!(
            events.iter().any(|e| matches!(e, ServerToUi::DataChanged)),
            "{events:?}"
        );
        assert!(
            !events.iter().any(|e| matches!(
                e,
                ServerToUi::BackupStarted { .. } | ServerToUi::RepoOpChanged { .. }
            )),
            "{events:?}"
        );
    }

    /// Regression test for the same bug, one level up: `run_target` - what a
    /// manual "Run now" and a caught-up run both dispatch through - must
    /// itself call `record_schedule_triggered` once it actually reaches the
    /// agent, not just when the whole run finishes.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn run_target_marks_the_schedule_triggered_once_dispatch_reaches_the_agent(
        pool: sqlx::PgPool,
    ) {
        let (marked_triggered, updated) = dispatch_against_live_agent(
            &pool,
            "run-target-triggers-host",
            "0 2 * * *",
            "run-target-triggers",
        )
        .await;

        assert!(
            marked_triggered,
            "run_target must mark the schedule triggered once it reaches the agent"
        );
        assert!(
            updated.last_run_at.is_some(),
            "a manual run that reached the agent must advance last_run_at"
        );
    }

    /// Regression test for a review finding on this same bug fix: reaching the
    /// agent is not the same as the bookkeeping succeeding. An unevaluatable
    /// cron means `record_schedule_triggered` reports failure, and `run_target`
    /// must not set `marked_triggered` on a failure - doing so anyway would
    /// permanently foreclose a later target in the same run from getting
    /// another chance to record it, silently reproducing the staleness bug
    /// this fix exists for.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn run_target_does_not_mark_triggered_when_the_bookkeeping_fails(pool: sqlx::PgPool) {
        let (marked_triggered, updated) = dispatch_against_live_agent(
            &pool,
            "run-target-bad-cron-host",
            "not a cron",
            "run-target-bad-cron",
        )
        .await;

        assert!(
            !marked_triggered,
            "a bookkeeping failure must not be reported as the schedule having been marked \
             triggered"
        );
        assert!(
            updated.last_run_at.is_none(),
            "a failed advance must leave last_run_at untouched"
        );
    }

    /// An agent that takes the config push but is gone by the time the
    /// trigger follows it has not been reached: the run is not counted as
    /// dispatched, so the schedule is not marked triggered.
    ///
    /// The test holds the run's report row the way a dispatch does, so the
    /// trigger cannot go out until the agent has disconnected.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn run_target_does_not_dispatch_to_an_agent_gone_after_its_config_push(
        pool: sqlx::PgPool,
    ) {
        let (agent, repo, schedule) =
            insert_schedule_with_target(&pool, "gone-after-config-host", "0 2 * * *").await;
        let state = test_app_state(pool.clone());
        let (tx, mut rx) = tokio::sync::mpsc::channel(32);
        state
            .registry
            .register(agent.id, tx, false, None, None)
            .await;
        let run_id = "run-gone-after-config";
        db::insert_backup_pending(
            &pool,
            agent.id,
            repo.id,
            Some(schedule.id),
            run_id,
            Timestamp::now(),
        )
        .await
        .unwrap();
        let Ok(db::dispatch::DispatchLock::Locked(held)) =
            db::dispatch::lock_report_for_dispatch(&pool, run_id, agent.id, repo.id).await
        else {
            panic!("the pending report must be lockable");
        };
        let (target, request) = manual_backup(&agent, &repo, &schedule, run_id);
        let mut marked_triggered = false;

        let ((sent, first), logs) = crate::test_support::formatted_logs_while(async {
            tokio::join!(
                run_target(
                    &state,
                    &target,
                    &request,
                    RepoId(repo.id),
                    &mut marked_triggered
                ),
                async {
                    // The config push is through; the trigger waits on the
                    // report row until the agent is gone.
                    let first = rx.recv().await;
                    state.registry.unregister(agent.id).await;
                    held.commit().await.unwrap();
                    first
                }
            )
        })
        .await;

        assert!(
            matches!(first, Some(ServerToAgent::ConfigUpdate(_))),
            "the agent must have been there for the config push; got {first:?}"
        );
        assert!(!sent, "a trigger that reached no agent is not a dispatch");
        assert!(
            logs.contains("agent not connected") && !logs.contains("for config push"),
            "the trigger send, not the config push, must be what failed: {logs}"
        );
        assert!(
            !marked_triggered,
            "a run that reached no agent must not mark the schedule triggered"
        );
        let updated = db::get_schedule_by_id(&pool, schedule.id).await.unwrap();
        assert!(
            updated.last_run_at.is_none(),
            "a run that reached no agent must not advance last_run_at"
        );
    }

    /// A run whose report cannot be checked is dispatched all the same, as
    /// it was before runs could be cancelled ahead of their dispatch: a
    /// failing database must not also stop backups from starting.
    #[tokio::test]
    async fn send_trigger_sends_when_the_cancel_check_fails() {
        let pool = sqlx::PgPool::connect_lazy("postgres://localhost/nonexistent_test_db").unwrap();
        let registry = AgentRegistry::new();
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        registry.register(42, tx, false, None, None).await;

        let sent = send_trigger(
            &pool,
            &registry,
            power::RunEventSite {
                run_id: "run-unchecked",
                agent_id: 42,
                repo_id: 7,
                hostname: "unchecked-host",
            },
            ServerToAgent::RunCheckNow {
                repo_id: RepoId(7),
                request_id: None,
            },
        )
        .await
        .unwrap();

        assert_eq!(sent, TriggerSent::Sent);
        assert!(
            matches!(rx.try_recv(), Ok(ServerToAgent::RunCheckNow { .. })),
            "the trigger must reach the agent"
        );
    }

    /// A check a person asked for stays queued when its agent is gone by the
    /// time it is sent, and one the server started itself does not.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_check_that_reaches_no_agent_stays_queued_if_a_person_asked_for_it(
        pool: sqlx::PgPool,
    ) {
        let (agent, repo, schedule) =
            insert_schedule_with_target(&pool, "check-away-host", "0 2 * * *").await;
        for (run_id, trigger) in [
            ("run-asked-for", db::PendingTrigger::Manual),
            ("run-caught-up", db::PendingTrigger::Automatic),
        ] {
            let run = db::PendingRun {
                agent_id: agent.id,
                repo_id: repo.id,
                schedule_id: Some(schedule.id),
                run_id,
                triggered_at: Timestamp::now(),
            };
            db::insert_pending_run(&pool, ScheduleType::Verify, run, trigger)
                .await
                .unwrap();
            let site = power::RunEventSite {
                run_id,
                agent_id: agent.id,
                repo_id: repo.id,
                hostname: &agent.hostname,
            };
            let msg = ServerToAgent::RunVerifyNow {
                repo_id: RepoId(repo.id),
                request_id: None,
            };
            let sent = send_trigger(&pool, &AgentRegistry::new(), site, msg).await;
            assert!(sent.is_err(), "the agent is away");
            crate::open_checks::close_run(&pool, run_id).await;
        }

        let left = sqlx::query!("SELECT run_id, sent_at FROM open_check_runs")
            .fetch_all(&pool)
            .await
            .unwrap();
        let left: Vec<_> = left
            .iter()
            .map(|r| (r.run_id.as_str(), r.sent_at))
            .collect();
        assert_eq!(left, [("run-asked-for", None)]);
    }

    /// A pending run is dispatched as usual; one cancelled before its trigger
    /// went out is not sent at all.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn send_trigger_sends_a_pending_run_but_not_a_cancelled_one(pool: sqlx::PgPool) {
        let (agent, repo, schedule) =
            insert_schedule_with_target(&pool, "send-trigger-host", "0 2 * * *").await;
        let registry = AgentRegistry::new();
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        registry.register(agent.id, tx, false, None, None).await;
        let trigger = |run_id| power::RunEventSite {
            run_id,
            agent_id: agent.id,
            repo_id: repo.id,
            hostname: &agent.hostname,
        };
        let msg = |run_id: &str| ServerToAgent::RunBackupNow {
            repo_id: RepoId(repo.id),
            schedule_id: Some(schedule.id),
            request_id: None,
            run_id: Some(run_id.to_owned()),
        };
        for run_id in ["run-pending", "run-cancelled"] {
            db::insert_backup_pending(
                &pool,
                agent.id,
                repo.id,
                Some(schedule.id),
                run_id,
                Timestamp::now(),
            )
            .await
            .unwrap();
        }
        db::settle_pending_report_for_target(
            &pool,
            "run-cancelled",
            agent.id,
            repo.id,
            shared::types::ReportStatus::Cancelled,
            "cancelled",
        )
        .await
        .unwrap();

        let pending = send_trigger(&pool, &registry, trigger("run-pending"), msg("run-pending"))
            .await
            .unwrap();
        let cancelled = send_trigger(
            &pool,
            &registry,
            trigger("run-cancelled"),
            msg("run-cancelled"),
        )
        .await
        .unwrap();

        assert_eq!(pending, TriggerSent::Sent);
        assert_eq!(cancelled, TriggerSent::CancelledBeforeDispatch);
        let Ok(ServerToAgent::RunBackupNow { run_id, .. }) = rx.try_recv() else {
            panic!("the pending run's trigger must reach the agent");
        };
        assert_eq!(run_id.as_deref(), Some("run-pending"));
        assert!(
            rx.try_recv().is_err(),
            "the cancelled run's trigger must not be sent"
        );
    }

    /// A run its agent has started is not sent a second time. One the server
    /// gave up on may be: nothing says the agent still runs it.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn send_trigger_does_not_send_a_run_that_has_started(pool: sqlx::PgPool) {
        let (agent, repo, schedule) =
            insert_schedule_with_target(&pool, "send-once-host", "0 2 * * *").await;
        let registry = AgentRegistry::new();
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        registry.register(agent.id, tx, false, None, None).await;
        let send = || {
            let site = power::RunEventSite {
                run_id: "run-once",
                agent_id: agent.id,
                repo_id: repo.id,
                hostname: &agent.hostname,
            };
            let msg = ServerToAgent::RunBackupNow {
                repo_id: RepoId(repo.id),
                schedule_id: Some(schedule.id),
                request_id: None,
                run_id: Some("run-once".to_owned()),
            };
            send_trigger(&pool, &registry, site, msg)
        };
        let now = Timestamp::now();
        db::insert_backup_pending(&pool, agent.id, repo.id, Some(schedule.id), "run-once", now)
            .await
            .unwrap();
        let schedule_id = Some(schedule.id);
        db::insert_backup_started(
            &pool,
            agent.id,
            repo.id,
            schedule_id,
            now,
            None,
            Some("run-once"),
        )
        .await
        .unwrap();

        assert_eq!(send().await.unwrap(), TriggerSent::AlreadyStarted);
        assert!(rx.try_recv().is_err(), "it must not run twice");
        assert_eq!(
            crate::test_support::jobs_on_record(&pool, agent.id).await,
            [],
            "what is not sent leaves no job"
        );

        db::fail_started_backups_for_agent_restart(&pool, agent.id, &agent.hostname)
            .await
            .unwrap();
        assert_eq!(send().await.unwrap(), TriggerSent::Sent);
    }

    /// Gives a schedule a missed-backup streak of `count`, as earlier ticks
    /// that could not reach a host would have left it.
    async fn set_consecutive_failures(pool: &sqlx::PgPool, schedule_id: i64, count: i32) {
        sqlx::query!(
            "UPDATE schedules SET consecutive_failures = $2 WHERE id = $1",
            schedule_id,
            count,
        )
        .execute(pool)
        .await
        .unwrap();
    }

    /// Runs the schedule's first target through `run_targets_sequential` as a
    /// manual run, with `agent` either connected (its backup completing at
    /// once) or not, and returns the schedule's streak afterwards.
    async fn manual_run_streak_after(
        pool: &sqlx::PgPool,
        agent: &db::AgentRow,
        repo: &db::RepoRow,
        schedule: &db::ScheduleRow,
        connected: bool,
    ) -> i32 {
        let state = test_app_state(pool.clone());
        let (tx, mut rx) = tokio::sync::mpsc::channel(32);
        if connected {
            state
                .registry
                .register(agent.id, tx, false, None, None)
                .await;
        } else {
            // Nothing can reach the agent, so nothing ever completes.
            drop(tx);
        }
        let request = RunRequest {
            repo_ids: vec![RepoId(repo.id)],
            schedule_type: ScheduleType::Backup,
            schedule_id: schedule.id,
            cron_expression: schedule.cron_expression.clone(),
            now: Timestamp::now(),
            run_id: format!("manual-streak-{}", agent.hostname),
            origin: RunOrigin::Manual,
        };
        let targets = vec![db::ScheduleRunTarget {
            agent_id: agent.id,
            hostname: agent.hostname.clone(),
        }];
        tokio::join!(
            run_targets_sequential(state.clone(), targets, request),
            complete_backup_once_triggered(&state.completion_bus, &mut rx, agent.id, repo.id)
        );
        db::get_schedule_by_id(pool, schedule.id)
            .await
            .unwrap()
            .consecutive_failures
    }

    /// A Run now that reaches the host is as good a sign the host is back as a
    /// scheduled run is, so it clears the missed-backup streak the same way.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_manual_run_that_reaches_the_host_resets_the_missed_streak(pool: sqlx::PgPool) {
        let (agent, repo, schedule) =
            insert_schedule_with_target(&pool, "manual-streak-host", "0 2 * * *").await;
        set_consecutive_failures(&pool, schedule.id, 2).await;

        let streak = manual_run_streak_after(&pool, &agent, &repo, &schedule, true).await;

        assert_eq!(
            streak, 0,
            "a manual run that reached its host must reset the streak like a scheduled one"
        );
    }

    /// Pressing Run now on a host that is still offline proves nothing, so the
    /// streak stands.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_manual_run_that_reaches_no_host_keeps_the_missed_streak(pool: sqlx::PgPool) {
        let (agent, repo, schedule) =
            insert_schedule_with_target(&pool, "manual-streak-offline-host", "0 2 * * *").await;
        set_consecutive_failures(&pool, schedule.id, 2).await;

        let streak = manual_run_streak_after(&pool, &agent, &repo, &schedule, false).await;

        assert_eq!(
            streak, 2,
            "a manual run that reached nobody must not reset the streak"
        );
    }

    /// A Run now limited to the host that is up says nothing about the one that
    /// is still down, so a scheduled tick would not reset the streak here and
    /// neither does this.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_manual_run_keeps_the_streak_while_another_target_is_offline(pool: sqlx::PgPool) {
        let (agent, repo, schedule) =
            insert_schedule_with_target(&pool, "manual-streak-up-host", "0 2 * * *").await;
        let down = db::insert_agent(&pool, "manual-streak-down-host", None, "hash", None, None)
            .await
            .unwrap();
        db::insert_schedule_targets(&pool, schedule.id, &[(down.id, 1)])
            .await
            .unwrap();
        set_consecutive_failures(&pool, schedule.id, 2).await;

        let streak = manual_run_streak_after(&pool, &agent, &repo, &schedule, true).await;

        assert_eq!(
            streak, 2,
            "a target that is still offline must keep counting toward the auto-disable threshold"
        );
    }

    /// A reset the database refuses is logged, not retried or reported as
    /// done: the streak stays where it was, and the run carries on.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_streak_reset_the_database_rejects_keeps_the_streak(pool: sqlx::PgPool) {
        let (agent, _repo, schedule) =
            insert_schedule_with_target(&pool, "streak-reset-rejected-host", "0 2 * * *").await;
        set_consecutive_failures(&pool, schedule.id, 2).await;
        // NOT VALID leaves the existing row alone but refuses the reset's
        // write of 0, so the target lookup succeeds and only the update fails.
        sqlx::query!(
            "ALTER TABLE schedules ADD CONSTRAINT refuse_streak_reset CHECK (consecutive_failures \
             <> 0) NOT VALID"
        )
        .execute(&pool)
        .await
        .unwrap();
        let state = test_app_state(pool.clone());
        let (tx, _rx) = tokio::sync::mpsc::channel(32);
        state
            .registry
            .register(agent.id, tx, false, None, None)
            .await;

        reset_missed_streak_if_every_target_is_back(&pool, &state.registry, schedule.id).await;

        let streak = db::get_schedule_by_id(&pool, schedule.id)
            .await
            .unwrap()
            .consecutive_failures;
        assert_eq!(
            streak, 2,
            "a rejected reset must leave the streak as it was"
        );
    }

    /// When the schedule's targets cannot be looked up, the streak is left
    /// alone rather than reset on a guess.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_streak_reset_whose_target_lookup_fails_does_nothing(pool: sqlx::PgPool) {
        let (agent, _repo, schedule) =
            insert_schedule_with_target(&pool, "streak-lookup-failed-host", "0 2 * * *").await;
        set_consecutive_failures(&pool, schedule.id, 2).await;
        let state = test_app_state(pool.clone());
        let (tx, _rx) = tokio::sync::mpsc::channel(32);
        state
            .registry
            .register(agent.id, tx, false, None, None)
            .await;
        let closed = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy_with(pool.connect_options().as_ref().clone());
        closed.close().await;

        reset_missed_streak_if_every_target_is_back(&closed, &state.registry, schedule.id).await;

        let streak = db::get_schedule_by_id(&pool, schedule.id)
            .await
            .unwrap()
            .consecutive_failures;
        assert_eq!(
            streak, 2,
            "a failed target lookup must leave the streak as it was"
        );
    }

    /// Regression test for the "Run Now doesn't participate in
    /// `PowerSessionTracker`" bug: a sole reservation on both hosts must be
    /// torn down once a dispatched run releases it, exactly like the
    /// scheduler's own targets are.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn release_target_power_tears_down_sole_participant(pool: sqlx::PgPool) {
        let (agent, repo) = insert_power_enabled_agent_and_repo(&pool).await;
        let state = test_app_state(pool.clone());
        reserve_woken_hosts(&state, agent.id, repo.repo_host_id, 0).await;

        release_after_run(&state, agent.id, &repo, "run-manual-1").await;

        let events = db::run_events::list_run_events(&pool, "run-manual-1", agent.id, repo.id)
            .await
            .unwrap();
        let event_types: Vec<shared::types::RunEventType> =
            events.iter().map(|e| e.event_type).collect();
        assert_eq!(
            event_types,
            vec![
                shared::types::RunEventType::ShutdownSent,
                shared::types::RunEventType::ShutdownSent
            ],
            "release as the sole participant must attempt shutdown for both the agent and repo \
             hosts"
        );
    }

    /// Regression test for the same bug's other half: releasing while a
    /// sibling schedule's reservation is still held on both hosts must do
    /// nothing, since a concurrent run is still relying on them staying up.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn release_target_power_is_a_noop_with_a_sibling_reservation_held(pool: sqlx::PgPool) {
        let (agent, repo) = insert_power_enabled_agent_and_repo(&pool).await;
        let state = test_app_state(pool.clone());
        // One sibling reservation on each host, simulating this run racing a
        // concurrent scheduled run that targets the same agent and repo.
        reserve_woken_hosts(&state, agent.id, repo.repo_host_id, 1).await;

        release_after_run(&state, agent.id, &repo, "run-manual-2").await;

        let events = db::run_events::list_run_events(&pool, "run-manual-2", agent.id, repo.id)
            .await
            .unwrap();
        assert!(
            events.is_empty(),
            "release while a sibling reservation is still held must not tear anything down: \
             {events:?}"
        );
    }

    /// Two repositories on one host written by the same run share one power
    /// session: releasing the first must leave the machine up for the second,
    /// and only the last release shuts it down.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn repositories_on_one_host_share_its_power_session(pool: sqlx::PgPool) {
        let (agent, repo) = insert_power_enabled_agent_and_repo(&pool).await;
        let passphrase_encrypted = shared::crypto::encrypt_passphrase(
            "test-pass",
            &shared::crypto::derive_key(b"test-secret-key-for-schedules").unwrap(),
        )
        .unwrap();
        let sibling = db::insert_repo(
            &pool,
            &InsertRepoParams {
                name: "manual-power-repo-sibling",
                repo_path: "/backup/sibling",
                ssh_user: "borg",
                ssh_host: "127.0.0.1",
                ssh_port: 1,
                passphrase_encrypted: &passphrase_encrypted,
                compression: "lz4",
                encryption: "repokey",
                owner_id: None,
                sync_schedule: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(sibling.repo_host_id, repo.repo_host_id);
        let state = test_app_state(pool.clone());
        // One reservation per repository, as two targets of the same run take.
        reserve_woken_hosts(&state, agent.id, repo.repo_host_id, 1).await;

        release_after_run(&state, agent.id, &repo, "run-shared-1").await;
        let first = db::run_events::list_run_events(&pool, "run-shared-1", agent.id, repo.id)
            .await
            .unwrap();
        assert!(
            first.is_empty(),
            "the first repository to finish must not shut the host down under the second: \
             {first:?}"
        );

        release_after_run(&state, agent.id, &sibling, "run-shared-2").await;
        let last = db::run_events::list_run_events(&pool, "run-shared-2", agent.id, sibling.id)
            .await
            .unwrap();
        assert!(
            last.iter()
                .any(|e| e.event_type == shared::types::RunEventType::ShutdownSent),
            "the last repository to finish must shut the host down: {last:?}"
        );
    }

    /// Requires a dependency on `127.0.0.1:port` of `agent` in `schedule`,
    /// marked as not always online, and hands the target's waiting catch-up
    /// to `run_id` with a pending report, the way the dependency poller does.
    async fn catch_up_waiting_on_dependency(
        pool: &sqlx::PgPool,
        agent: &db::AgentRow,
        repo: &db::RepoRow,
        schedule: &db::ScheduleRow,
        port: i32,
        run_id: &str,
    ) -> i64 {
        let dependency = db::dependency_hosts::insert_dependency_host(
            pool,
            &db::dependency_hosts::NewDependencyHost {
                name: "dispatch-nas",
                address: "127.0.0.1",
                port,
                description: "",
                repo_host_id: None,
            },
        )
        .await
        .unwrap();
        crate::test_support::update_dependency_host_availability(
            pool,
            dependency.id,
            crate::test_support::DependencyAvailability {
                intermittent: true,
                recheck_minutes: 15,
                give_up_minutes: 0,
            },
        )
        .await
        .unwrap();
        db::dependency_hosts::replace_schedule_dependencies(
            pool,
            schedule.id,
            &[(agent.id, dependency.id)],
        )
        .await
        .unwrap();
        db::dependency_catch_ups::mark_dependency_catch_up(
            pool,
            schedule.id,
            agent.id,
            dependency.id,
            Timestamp::now()
                .checked_sub(shared::time::hours(1))
                .unwrap(),
        )
        .await
        .unwrap();
        assert!(
            db::dependency_catch_ups::hand_off_dependency_catch_up(
                pool,
                schedule.id,
                agent.id,
                run_id
            )
            .await
            .unwrap()
        );
        db::insert_backup_pending(
            pool,
            agent.id,
            repo.id,
            Some(schedule.id),
            run_id,
            Timestamp::now(),
        )
        .await
        .unwrap();
        dependency.id
    }

    async fn run_catch_up(
        state: &AppState,
        agent: &db::AgentRow,
        repo: &db::RepoRow,
        schedule: &db::ScheduleRow,
        run_id: &str,
    ) -> usize {
        run_targets_sequential(
            state.clone(),
            vec![db::ScheduleRunTarget {
                agent_id: agent.id,
                hostname: agent.hostname.clone(),
            }],
            RunRequest {
                repo_ids: vec![RepoId(repo.id)],
                schedule_type: ScheduleType::Backup,
                schedule_id: schedule.id,
                cron_expression: schedule.cron_expression.clone(),
                now: Timestamp::now(),
                run_id: run_id.to_owned(),
                origin: RunOrigin::CatchUp,
            },
        )
        .await
    }

    /// A catch-up run checks its dependencies before anything is sent: one
    /// that is away again keeps the run from being dispatched, settles its
    /// report as skipped, hands the marker back for the poller and releases
    /// every reservation the target took.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_catch_up_whose_dependency_is_away_again_is_not_dispatched(pool: sqlx::PgPool) {
        let (agent, repo, schedule) =
            insert_schedule_with_target(&pool, "dependency-away-host", "0 2 * * *").await;
        let dependency =
            catch_up_waiting_on_dependency(&pool, &agent, &repo, &schedule, 1, "run-dep-away")
                .await;
        let state = test_app_state(pool.clone());
        let (tx, mut rx) = tokio::sync::mpsc::channel(32);
        state
            .registry
            .register(agent.id, tx, false, None, None)
            .await;

        let dispatched = run_catch_up(&state, &agent, &repo, &schedule, "run-dep-away").await;

        assert_eq!(dispatched, 0);
        assert!(rx.try_recv().is_err(), "nothing may be sent to the agent");
        let reports = db::list_reports_for_schedule(&pool, schedule.id, 10, 0)
            .await
            .unwrap();
        assert_eq!(
            reports.iter().map(|r| r.status).collect::<Vec<_>>(),
            vec![shared::types::ReportStatus::Skipped]
        );
        let markers = db::dependency_catch_ups::list_dependency_catch_up_candidates(
            &pool,
            db::dependency_catch_ups::DependencyCatchUpFilter::Dependency(dependency),
        )
        .await
        .unwrap();
        assert_eq!(markers.len(), 1);
        assert_eq!(markers.first().unwrap().dispatched_run_id, None);
        for key in [
            power::PowerHostKey::Agent(agent.id),
            power::PowerHostKey::RepoHost(repo.repo_host_id),
        ] {
            assert_eq!(
                state.power_sessions.end(key, crate::power::TEST_HOLD).await,
                None,
                "every reservation must have been released"
            );
        }
    }

    /// A catch-up whose dependency answers but whose agent cannot be reached
    /// hands the marker back, so the wait does not silently end, and closes
    /// its own report: the retry is a run of its own.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_catch_up_that_never_reaches_its_agent_hands_the_marker_back(pool: sqlx::PgPool) {
        let (agent, repo, schedule) =
            insert_schedule_with_target(&pool, "dependency-up-host", "0 2 * * *").await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = i32::from(listener.local_addr().unwrap().port());
        let dependency =
            catch_up_waiting_on_dependency(&pool, &agent, &repo, &schedule, port, "run-dep-up")
                .await;
        let state = test_app_state(pool.clone());

        let dispatched = run_catch_up(&state, &agent, &repo, &schedule, "run-dep-up").await;

        assert_eq!(dispatched, 0);
        let markers = db::dependency_catch_ups::list_dependency_catch_up_candidates(
            &pool,
            db::dependency_catch_ups::DependencyCatchUpFilter::Dependency(dependency),
        )
        .await
        .unwrap();
        assert_eq!(markers.len(), 1);
        assert_eq!(markers.first().unwrap().dispatched_run_id, None);
        let reports = db::list_reports_for_schedule(&pool, schedule.id, 10, 0)
            .await
            .unwrap();
        assert_eq!(
            closed_reports(&reports),
            vec![(
                ReportStatus::Failed,
                Some(
                    "not run: agent 'dependency-up-host' was not connected when the catch-up run \
                     was sent"
                        .to_owned()
                ),
            )],
            "a catch-up that never reached its agent must not stay pending"
        );
    }

    /// Each report's status, and why it reads that way.
    fn closed_reports(reports: &[db::ReportRow]) -> Vec<(ReportStatus, Option<String>)> {
        reports
            .iter()
            .map(|r| (r.status, r.error_message.clone()))
            .collect()
    }

    /// A schedule with one target whose agent missed a run, and the pending
    /// report of the catch-up run that makes it up - an agent's catch-up, which
    /// holds no dependency marker.
    async fn pending_agent_catch_up(
        pool: &sqlx::PgPool,
        hostname: &str,
        run_id: &str,
    ) -> (db::AgentRow, db::RepoRow, db::ScheduleRow) {
        let (agent, repo, schedule) =
            insert_schedule_with_target(pool, hostname, "0 2 * * *").await;
        db::insert_automatic_backup_pending(
            pool,
            agent.id,
            repo.id,
            schedule.id,
            run_id,
            Timestamp::now(),
        )
        .await
        .unwrap();
        (agent, repo, schedule)
    }

    /// An agent that took the catch-up's config but is gone by the time its
    /// command is sent was never handed the run. Nothing replays a catch-up on
    /// reconnect, so its report is closed rather than left `pending`, and the
    /// repository does not show a backup that never started.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn an_agent_gone_before_its_catch_up_is_sent_fails_the_report(pool: sqlx::PgPool) {
        let (agent, repo, schedule) =
            pending_agent_catch_up(&pool, "catch-up-gone-host", "run-gone").await;
        let state = test_app_state(pool.clone());
        // Room for the config push only, so the command stays unsent until
        // the agent is gone.
        let (tx, rx) = tokio::sync::mpsc::channel(1);
        state
            .registry
            .register(agent.id, tx.clone(), false, None, None)
            .await;

        let (dispatched, ()) = tokio::join!(
            run_catch_up(&state, &agent, &repo, &schedule, "run-gone"),
            async {
                tokio::time::timeout(std::time::Duration::from_secs(30), async {
                    while tx.capacity() > 0 {
                        tokio::task::yield_now().await;
                    }
                })
                .await
                .expect("the config was never pushed");
                drop(rx);
            }
        );

        assert_eq!(dispatched, 0);
        let reports = db::list_reports_for_schedule(&pool, schedule.id, 10, 0)
            .await
            .unwrap();
        assert_eq!(
            closed_reports(&reports),
            vec![(
                ReportStatus::Failed,
                Some(
                    "not run: agent 'catch-up-gone-host' was not connected when the catch-up run \
                     was sent"
                        .to_owned()
                ),
            )]
        );
        assert!(
            state.repo_op_tracker.get(repo.id).await.is_none(),
            "a catch-up that was never sent must not show as running"
        );
    }

    /// A catch-up whose agent's configuration cannot be assembled sends
    /// nothing, and its report says why.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_catch_up_whose_config_cannot_be_assembled_fails_the_report(pool: sqlx::PgPool) {
        let (agent, repo, schedule) =
            pending_agent_catch_up(&pool, "catch-up-config-host", "run-config").await;
        // Not the key the repository's passphrase was encrypted with.
        let state =
            crate::test_support::build_test_state(pool.clone(), b"not-the-run-dispatch-key");
        let (tx, mut rx) = tokio::sync::mpsc::channel(32);
        state
            .registry
            .register(agent.id, tx, false, None, None)
            .await;

        let dispatched = run_catch_up(&state, &agent, &repo, &schedule, "run-config").await;

        assert_eq!(dispatched, 0);
        assert!(rx.try_recv().is_err(), "nothing may be sent to the agent");
        let reports = db::list_reports_for_schedule(&pool, schedule.id, 10, 0)
            .await
            .unwrap();
        assert_eq!(
            closed_reports(&reports),
            vec![(
                ReportStatus::Failed,
                Some(
                    "not run: the configuration for agent 'catch-up-config-host' could not be \
                     assembled"
                        .to_owned()
                ),
            )]
        );
    }

    /// A catch-up report that cannot be closed is logged, and the run still
    /// ends without being dispatched.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_catch_up_report_that_cannot_be_closed_is_logged(pool: sqlx::PgPool) {
        let (agent, repo, schedule) =
            pending_agent_catch_up(&pool, "catch-up-unsettled-host", "run-unsettled").await;
        // A pending report can still be recorded; settling it is refused.
        sqlx::query!(
            "ALTER TABLE backup_reports ADD CONSTRAINT test_keeps_reports_pending CHECK (status = \
             'pending') NOT VALID"
        )
        .execute(&pool)
        .await
        .unwrap();
        let state = test_app_state(pool.clone());

        let (dispatched, logs) = crate::test_support::formatted_logs_while(Box::pin(run_catch_up(
            &state,
            &agent,
            &repo,
            &schedule,
            "run-unsettled",
        )))
        .await;

        assert_eq!(dispatched, 0);
        assert!(
            logs.contains("failed to settle the report of a catch-up run that was not sent"),
            "{logs}"
        );
        let reports = db::list_reports_for_schedule(&pool, schedule.id, 10, 0)
            .await
            .unwrap();
        assert_eq!(
            closed_reports(&reports),
            vec![(ReportStatus::Pending, None)]
        );
    }

    /// A run whose repository cannot be loaded is not dispatched, and reserves
    /// nothing: going ahead without a reservation on the repository's host
    /// would let another run sharing that host shut it down underneath this
    /// one. Uses the same unreachable pool as the test below so the lookup
    /// fails deterministically.
    #[tokio::test]
    async fn run_target_does_not_dispatch_when_the_repository_cannot_be_loaded() {
        let pool = sqlx::PgPool::connect_lazy("postgres://localhost/nonexistent_test_db").unwrap();
        let state = test_app_state(pool);
        let agent_id = 999_998;
        let mut marked_triggered = false;

        let sent = run_target(
            &state,
            &db::ScheduleRunTarget {
                agent_id,
                hostname: "unloadable-repo-host".to_owned(),
            },
            &RunRequest {
                repo_ids: vec![RepoId(888_887)],
                schedule_type: ScheduleType::Backup,
                schedule_id: 1,
                cron_expression: "0 2 * * *".to_owned(),
                now: Timestamp::now(),
                run_id: "run-unloadable-repo".to_owned(),
                origin: RunOrigin::Manual,
            },
            RepoId(888_887),
            &mut marked_triggered,
        )
        .await;

        assert!(
            !sent,
            "a run whose repository cannot be loaded must not be dispatched"
        );
        assert!(!marked_triggered);
        assert!(
            state
                .power_sessions
                .end(
                    power::PowerHostKey::Agent(agent_id),
                    crate::power::TEST_HOLD
                )
                .await
                .is_none(),
            "nothing may be left reserved for the agent"
        );
    }

    /// Regression test: if the agent/repo row re-fetch inside
    /// `release_target_power` fails (transient DB error, or the row
    /// was deleted mid-run), the `PowerSessionTracker` reservation must
    /// still be released. Otherwise the session's count never returns to
    /// zero, silently and permanently disabling `shutdown_after_backup`/
    /// `stop_agent_after_backup` for that host until the server restarts.
    /// Uses a lazily-connected pool to a nonexistent database (matching
    /// `scheduler.rs`'s own `run_returns_promptly_when_shutdown_token_is_cancelled`
    /// test) so both row fetches fail deterministically without needing
    /// `DATABASE_URL`.
    #[tokio::test]
    async fn release_target_power_releases_the_reservation_even_when_the_row_fetch_fails() {
        let pool = sqlx::PgPool::connect_lazy("postgres://localhost/nonexistent_test_db").unwrap();
        let state = test_app_state(pool);
        let agent_id = 999_999;
        let repo_id = 888_888;
        let repo_host_id = 777_777;

        state
            .power_sessions
            .reserve(
                power::PowerHostKey::Agent(agent_id),
                crate::power::TEST_HOLD,
            )
            .await;
        state
            .power_sessions
            .reserve(
                power::PowerHostKey::RepoHost(repo_host_id),
                crate::power::TEST_HOLD,
            )
            .await;

        release_target_power(
            &state,
            ReleasedTarget {
                agent_id,
                repo_id,
                reserved_repo_host: repo_host_id,
            },
            &RunRequest {
                repo_ids: vec![RepoId(repo_id)],
                schedule_type: ScheduleType::Backup,
                schedule_id: 1,
                cron_expression: "0 2 * * *".to_owned(),
                now: Timestamp::now(),
                run_id: "run-manual-leak".to_owned(),
                origin: RunOrigin::Manual,
            },
            "leak-host",
        )
        .await;

        // If the reservation had leaked (the bug this regresses), this
        // would be the *first* decrement and return Some(..) instead of
        // None -- the tracker would still think a participant is present.
        assert!(
            state
                .power_sessions
                .end(
                    power::PowerHostKey::Agent(agent_id),
                    crate::power::TEST_HOLD
                )
                .await
                .is_none(),
            "the agent reservation must already be released by the failed fetch's fallback"
        );
        assert!(
            state
                .power_sessions
                .end(
                    power::PowerHostKey::RepoHost(repo_host_id),
                    crate::power::TEST_HOLD
                )
                .await
                .is_none(),
            "the repo reservation must already be released by the failed fetch's fallback"
        );
    }

    /// Regression test: when `assemble_config` fails - a transient DB error,
    /// or the agent row deleted mid-run - `push_config_and_trigger_target`
    /// must report the target unreachable and send nothing, rather than
    /// triggering a run against a config the agent never received.
    ///
    /// This arm was previously covered only by chance: no test drove it, and
    /// it registered as covered only when some unrelated test happened to
    /// fail a config assembly first. That made the line flap between covered
    /// and uncovered from run to run and moved the repository's aggregate
    /// coverage by a few hundredths of a percent either way, which is enough
    /// to fail `analyze-coverage-diff.js`'s strict comparison on an unrelated
    /// pull request.
    ///
    /// Uses a lazily-connected pool to a nonexistent database - the same
    /// deterministic, no-`DATABASE_URL` pattern as
    /// `release_target_power_releases_the_reservation_even_when_the_row_fetch_fails`
    /// above - so the fetch inside `assemble_config` fails on every run.
    #[tokio::test]
    async fn push_config_and_trigger_target_reports_unreachable_when_config_assembly_fails() {
        let pool = sqlx::PgPool::connect_lazy("postgres://localhost/nonexistent_test_db").unwrap();
        let state = test_app_state(pool);
        let target = db::ScheduleRunTarget {
            agent_id: 999_999,
            hostname: "unreachable-host".to_owned(),
        };

        let reachable = push_config_and_trigger_target(
            &state,
            &target,
            &RunRequest {
                repo_ids: vec![RepoId(888_888)],
                schedule_type: ScheduleType::Backup,
                schedule_id: 777_777,
                cron_expression: "0 2 * * *".to_owned(),
                now: Timestamp::now(),
                run_id: "run-manual-config-assembly-failure".to_owned(),
                origin: RunOrigin::Manual,
            },
            RepoId(888_888),
        )
        .await;

        assert!(
            !reachable,
            "a target whose config could not be assembled must be reported unreachable"
        );
    }
}
