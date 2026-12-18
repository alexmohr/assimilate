// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Catching up a run that failed because the *repository* was not there.
//!
//! The mirror of [`crate::catch_up`], and deliberately not symmetric with it.
//! An agent announces its own return by reconnecting its websocket, so the
//! agent half is event-driven: one handler, no waiting, no polling. A
//! repository has no connection to the server and no way to say anything, so
//! this half has to ask its host - on the host's `catch_up_recheck_minutes`,
//! until it answers or its give-up window runs out. Both are set on the
//! repository host, beside the switch that says it is not always online: how
//! often to ask a machine, and how long to wait for it, are facts about that
//! machine rather than about any schedule or repository that uses it.
//!
//! Three rules hold the whole thing together:
//!
//! * **One probe per host per pass.** Several schedules, and several
//!   repositories, can be waiting on the same host; one SSH connection answers
//!   all of them.
//! * **Decided once.** A marker is cleared as soon as it is acted on, whatever
//!   the outcome, exactly as the agent half does at reconnect. A catch-up that
//!   is dropped because the next regular run is imminent is not carried
//!   forward, because that run does the same work.
//! * **Bounded.** Without `catch_up_give_up_minutes` a weekly schedule can wait
//!   a full week on a host that is never coming back, reporting nothing worse
//!   than "skipped" the whole time. Past the window the marker is dropped and
//!   the run is reported as a plain backup failure, because that is what it is.

use std::collections::BTreeMap;

use shared::{time::Timestamp, types::SystemEventType};
use uuid::Uuid;

use crate::{
    AppState,
    catch_up::{
        AbandonedCatchUp, AbandonedPair, CatchUpRun, give_up_deadline, has_room_before_next_run,
        record_system_event, report_abandoned_catch_up, spawn_catch_up_run,
    },
    db::{
        self,
        catch_up::{RepoCatchUpCandidate, RepoCatchUpFilter},
    },
    error::ApiError,
};

/// How often the poller wakes. This is not the re-check interval an operator
/// configures - that is per schedule, and enforced against
/// `catch_up_last_probe_at`. This is only how finely those intervals are
/// honoured, so a 15-minute setting fires within a minute of 15 minutes rather
/// than whenever the next backup happens to be due.
const DEFAULT_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_mins(1);

/// Overridable via `SCHEDULER_REPO_CATCH_UP_INTERVAL_SECS`, for the same reason
/// [`crate::scheduler`]'s intervals are: a coverage-instrumented e2e run sets it
/// past the length of the run so only the guaranteed-immediate first tick fires.
pub(crate) fn poll_interval() -> std::time::Duration {
    crate::scheduler::duration_from_env_secs(
        "SCHEDULER_REPO_CATCH_UP_INTERVAL_SECS",
        DEFAULT_POLL_INTERVAL,
    )
}

/// What should happen to one pending marker, decided without touching the
/// database or the network so the rules can be tested on their own. Shared by
/// every poller that waits for a machine to come back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PendingAction {
    /// The marker no longer qualifies - the machine no longer marked as not
    /// always online, or the schedule (or repository) disabled. Drop it
    /// without running anything and without reporting a failure: nobody is
    /// waiting on this any more.
    Drop,
    /// The give-up window has passed. Drop the marker and report the run as
    /// failed, because it is never going to happen.
    GiveUp,
    /// Still waiting, but not due another probe yet.
    Wait,
    /// Due a probe: ask the machine whether it is back.
    Probe,
}

/// The timing of one wait: when it started, when the machine was last asked,
/// and how often and for how long to keep asking.
#[derive(Debug, Clone, Copy)]
pub(crate) struct WaitWindow {
    pub(crate) pending_for: Timestamp,
    pub(crate) last_probe_at: Option<Timestamp>,
    pub(crate) recheck_minutes: i32,
    pub(crate) give_up_minutes: i32,
}

impl WaitWindow {
    /// When the machine is next due to be asked whether it is back.
    ///
    /// Measured from the last probe, or from the missed occurrence when it has
    /// not been asked yet. The first probe of a wait is therefore due one
    /// interval after the occurrence, which for a run that failed slowly is
    /// already in the past - deliberately, because by then the news is worth
    /// having at once.
    pub(crate) fn next_probe_at(self) -> Timestamp {
        let from = self.last_probe_at.unwrap_or(self.pending_for);
        // An interval that overflows the calendar leaves the probe due now,
        // which is the harmless direction: one extra probe rather than a wait
        // that silently never ends.
        from.checked_add(shared::time::minutes(i64::from(self.recheck_minutes)))
            .unwrap_or(from)
    }

    /// When this catch-up stops being worth waiting for, or `None` when the
    /// schedule is set to wait indefinitely.
    pub(crate) fn give_up_at(self) -> Option<Timestamp> {
        give_up_deadline(self.pending_for, self.give_up_minutes)
    }

    /// Give up, probe or wait, for a marker that still qualifies.
    pub(crate) fn action(self, now: Timestamp) -> PendingAction {
        // Ordered ahead of the probe: a marker past its window is abandoned
        // rather than asked one more time, so the window means what it says -
        // except for one that never had a chance to be asked. A window equal
        // to the re-check interval (which validation allows) puts the first
        // probe exactly on the deadline, and giving up first would abandon it
        // unasked; it gets that one probe, and the next pass gives up if the
        // machine still does not answer.
        if let Some(deadline) = self.give_up_at()
            && now >= deadline
        {
            let never_asked = self.last_probe_at.is_none() && self.next_probe_at() >= deadline;
            if !never_asked {
                return PendingAction::GiveUp;
            }
        }
        if now >= self.next_probe_at() {
            PendingAction::Probe
        } else {
            PendingAction::Wait
        }
    }
}

/// One machine's markers, sorted by what each one needs.
pub(crate) struct Triage<C> {
    pub(crate) to_drop: Vec<C>,
    pub(crate) to_abandon: Vec<C>,
    /// Still waiting for the machine, whether due a probe or not.
    pub(crate) waiting: Vec<C>,
    /// Whether any of `waiting` is due a probe.
    pub(crate) due: bool,
}

pub(crate) fn triage<C>(group: Vec<C>, mut action: impl FnMut(&C) -> PendingAction) -> Triage<C> {
    let mut sorted = Triage {
        to_drop: Vec::new(),
        to_abandon: Vec::new(),
        waiting: Vec::new(),
        due: false,
    };
    for candidate in group {
        match action(&candidate) {
            PendingAction::Drop => sorted.to_drop.push(candidate),
            PendingAction::GiveUp => sorted.to_abandon.push(candidate),
            PendingAction::Probe => {
                sorted.due = true;
                sorted.waiting.push(candidate);
            }
            PendingAction::Wait => sorted.waiting.push(candidate),
        }
    }
    sorted
}

fn window(candidate: &RepoCatchUpCandidate) -> WaitWindow {
    WaitWindow {
        pending_for: candidate.pending_for,
        last_probe_at: candidate.last_probe_at,
        recheck_minutes: candidate.recheck_minutes,
        give_up_minutes: candidate.give_up_minutes,
    }
}

fn next_action(candidate: &RepoCatchUpCandidate, now: Timestamp) -> PendingAction {
    if !candidate.waits || !candidate.schedule_enabled || !candidate.repo_enabled {
        return PendingAction::Drop;
    }
    window(candidate).action(now)
}

/// Whether this pass may probe a host that is not yet due one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProbePolicy {
    /// Honour each schedule's re-check interval - the poller's own behaviour.
    Scheduled,
    /// Ask now regardless, because a human pressed the button rather than
    /// editing the interval down and back to force one.
    Forced,
}

/// What one pass did, so the "check now" endpoint can say something more useful
/// than "ok".
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PassOutcome {
    /// Hosts actually asked this pass.
    pub probed: usize,
    /// Of those, how many answered.
    pub reachable: usize,
    /// Catch-up runs started.
    pub started: usize,
    /// Markers abandoned because their give-up window had passed.
    pub abandoned: usize,
    /// Markers dropped because they no longer qualified, or because the next
    /// regular run was too close to be worth pre-empting.
    pub dropped: usize,
}

/// One poller pass over every host with a catch-up waiting on it.
pub async fn run_pending_repo_catch_ups(state: &AppState) {
    let candidates = match db::catch_up::list_repo_catch_up_candidates(
        &state.pool,
        RepoCatchUpFilter::All,
    )
    .await
    {
        Ok(candidates) => candidates,
        Err(e) => {
            tracing::error!(error = %e, "failed to look up pending repository catch-ups");
            return;
        }
    };
    run_pass(state, candidates, Timestamp::now(), ProbePolicy::Scheduled).await;
}

async fn waiting(
    state: &AppState,
    filter: RepoCatchUpFilter,
) -> Result<Vec<shared::responses::CatchUpWaitResponse>, ApiError> {
    let now = Timestamp::now();
    Ok(
        db::catch_up::list_repo_catch_up_candidates(&state.pool, filter)
            .await?
            .into_iter()
            .filter(|c| next_action(c, now) != PendingAction::Drop)
            .map(|c| shared::responses::CatchUpWaitResponse {
                schedule_id: c.schedule_id,
                schedule_name: c.schedule_name.clone(),
                repo_id: Some(c.repo_id),
                repo_name: Some(c.repo_name.clone()),
                pending_for: c.pending_for,
                last_probe_at: c.last_probe_at,
                next_probe_at: Some(window(&c).next_probe_at()),
                give_up_at: window(&c).give_up_at(),
            })
            .collect(),
    )
}

/// Every schedule waiting on any repository of one host, with the clocks that
/// say when it is next asked and when the wait runs out - the list on the
/// Power & dependencies pane of the host's machine.
///
/// Filtered to the markers that are still live: one the poller would drop on
/// its next pass is not something to show as pending.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the candidate lookup fails.
pub(crate) async fn waiting_for_host(
    state: &AppState,
    repo_host_id: i64,
) -> Result<Vec<shared::responses::CatchUpWaitResponse>, ApiError> {
    waiting(state, RepoCatchUpFilter::Host(repo_host_id)).await
}

/// Asks one host whether it is back, right now, and catches up every schedule
/// waiting on any of its repositories if it is.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the candidate lookup fails.
pub(crate) async fn check_host_now(
    state: &AppState,
    repo_host_id: i64,
) -> Result<PassOutcome, ApiError> {
    let candidates = db::catch_up::list_repo_catch_up_candidates(
        &state.pool,
        RepoCatchUpFilter::Host(repo_host_id),
    )
    .await?;
    Ok(run_pass(state, candidates, Timestamp::now(), ProbePolicy::Forced).await)
}

/// Asks one host whether it answers SSH right now, whether or not anything is
/// waiting on it, and remembers the answer on its machine. A host no
/// repository uses has no SSH login to ask with, and counts as not answering.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the repository lookup fails.
pub(crate) async fn probe_host(state: &AppState, repo_host_id: i64) -> Result<bool, ApiError> {
    let Some(first) = db::repo_hosts::list_repos_on_host(&state.pool, repo_host_id)
        .await?
        .into_iter()
        .next()
    else {
        return Ok(false);
    };
    let repo = db::get_repo_by_id(&state.pool, first.id).await?;
    let reachable = crate::power::repo_reachable(&repo).await;
    record_machine_check(state, &repo, reachable).await;
    Ok(reachable)
}

async fn record_machine_check(state: &AppState, repo: &db::RepoRow, reachable: bool) {
    if let Err(e) = db::machines::record_machine_check(
        &state.pool,
        repo.machine_id,
        reachable,
        Timestamp::now(),
    )
    .await
    {
        tracing::warn!(repo_id = repo.id, error = %e, "failed to record a host check");
    }
}

async fn run_pass(
    state: &AppState,
    candidates: Vec<RepoCatchUpCandidate>,
    now: Timestamp,
    policy: ProbePolicy,
) -> PassOutcome {
    let mut by_host: BTreeMap<i64, Vec<RepoCatchUpCandidate>> = BTreeMap::new();
    for candidate in candidates {
        by_host
            .entry(candidate.repo_host_id)
            .or_default()
            .push(candidate);
    }

    let mut outcome = PassOutcome::default();
    for (repo_host_id, group) in by_host {
        outcome.merge(process_host(state, repo_host_id, group, now, policy).await);
    }
    outcome
}

/// Everything waiting on one host, settled with at most one SSH probe.
async fn process_host(
    state: &AppState,
    repo_host_id: i64,
    group: Vec<RepoCatchUpCandidate>,
    now: Timestamp,
    policy: ProbePolicy,
) -> PassOutcome {
    let mut outcome = PassOutcome::default();
    let Triage {
        to_drop,
        to_abandon,
        waiting,
        due,
    } = triage(group, |c| next_action(c, now));
    for candidate in &to_drop {
        let dropped = drop_marker(state, candidate, "no longer eligible").await;
        outcome.dropped = outcome.dropped.saturating_add(usize::from(dropped));
    }
    for candidate in &to_abandon {
        let abandoned = abandon(state, candidate, now).await;
        outcome.abandoned = outcome.abandoned.saturating_add(usize::from(abandoned));
    }

    if waiting.is_empty() || (!due && policy == ProbePolicy::Scheduled) {
        return outcome;
    }

    // Any waiting repository will do: they all share the host's address, and
    // the probe asks the machine whether it answers, not one repository. One
    // removed while this pass runs is skipped for the next, so it cannot hold
    // up the others waiting on the same host.
    let mut repo = None;
    for candidate in &waiting {
        match db::get_repo_by_id(&state.pool, candidate.repo_id).await {
            Ok(found) => {
                repo = Some(found);
                break;
            }
            Err(e) => tracing::warn!(
                repo_host_id,
                repo_id = candidate.repo_id,
                error = %e,
                "pending repository catch-up: repository could not be loaded"
            ),
        }
    }
    let Some(repo) = repo else {
        tracing::error!(
            repo_host_id,
            "pending repository catch-up: no repository waiting on the host could be loaded"
        );
        return outcome;
    };
    let reachable = crate::power::repo_reachable(&repo).await;
    record_machine_check(state, &repo, reachable).await;
    outcome.probed = outcome.probed.saturating_add(1);
    if reachable {
        outcome.reachable = outcome.reachable.saturating_add(1);
    }

    let (schedule_ids, repo_ids): (Vec<i64>, Vec<i64>) =
        waiting.iter().map(|c| (c.schedule_id, c.repo_id)).unzip();
    if let Err(e) =
        db::catch_up::record_repo_catch_up_probe(&state.pool, &schedule_ids, &repo_ids, now).await
    {
        // Without a recorded probe the interval means nothing, so stop rather
        // than probe this host again on every pass from here on.
        tracing::error!(repo_host_id, error = %e, "failed to record a repository catch-up probe");
        return outcome;
    }

    if !reachable {
        tracing::debug!(
            repo_host_id,
            ssh_host = %repo.ssh_host,
            waiting = waiting.len(),
            "pending repository catch-up: still not answering"
        );
        return outcome;
    }

    for candidate in waiting {
        if dispatch(state, &candidate, now).await {
            outcome.started = outcome.started.saturating_add(1);
        } else {
            outcome.dropped = outcome.dropped.saturating_add(1);
        }
    }
    outcome
}

/// Runs one schedule's catch-up for the repository that just answered, unless
/// the next regular run is close enough that it would do the same work anyway.
///
/// Returns whether a run was started. Either way the marker is gone: the
/// decision is made once, here.
async fn dispatch(state: &AppState, candidate: &RepoCatchUpCandidate, now: Timestamp) -> bool {
    // Handed off rather than simply dropped, under the run id the catch-up
    // will carry: should that run fail against the repository again, the new
    // wait keeps this occurrence instead of starting its window over.
    let run_id = Uuid::new_v4().to_string();
    match db::catch_up::hand_off_repo_catch_up(
        &state.pool,
        candidate.schedule_id,
        candidate.repo_id,
        &run_id,
    )
    .await
    {
        Ok(true) => {}
        // Taken by a concurrent pass (the poller and "Check now" can overlap):
        // that one runs it, and running it here too would back it up twice.
        Ok(false) => return false,
        Err(e) => {
            tracing::error!(
                schedule_id = candidate.schedule_id,
                repo_id = candidate.repo_id,
                error = %e,
                "repository catch-up: failed to clear the marker, leaving it for the next pass"
            );
            return false;
        }
    }
    if !has_room_before_next_run(candidate.next_run_at, candidate.min_lead_minutes, now) {
        tracing::info!(
            schedule_id = candidate.schedule_id,
            repo_id = candidate.repo_id,
            missed_occurrence = %candidate.pending_for,
            "repository catch-up: skipped, the next scheduled run is too close"
        );
        return false;
    }
    let schedule_type = candidate.schedule_type;
    let targets = match db::get_schedule_targets_for_run(&state.pool, candidate.schedule_id).await {
        Ok(targets) if !targets.is_empty() => targets,
        Ok(_) => {
            tracing::warn!(
                schedule_id = candidate.schedule_id,
                "repository catch-up: no target host left to run it, skipping"
            );
            return false;
        }
        Err(e) => {
            tracing::error!(
                schedule_id = candidate.schedule_id,
                error = %e,
                "repository catch-up: failed to resolve target hosts"
            );
            return false;
        }
    };

    tracing::info!(
        schedule_id = candidate.schedule_id,
        repo_id = candidate.repo_id,
        missed_occurrence = %candidate.pending_for,
        "repository catch-up: repository is back, running the occurrence it missed"
    );
    record_system_event(
        state,
        SystemEventType::ScheduleCatchUp,
        &candidate.repo_name,
        &format!(
            "Catching up the run schedule '{}' missed at {} while repository '{}' was unreachable",
            candidate.schedule_name, candidate.pending_for, candidate.repo_name
        ),
    )
    .await;

    // Only the repository that was away: every other repository of this
    // schedule was written on the day, and re-running them would duplicate a
    // backup that already succeeded.
    spawn_catch_up_run(
        state,
        CatchUpRun {
            schedule_id: candidate.schedule_id,
            schedule_type,
            cron_expression: candidate.cron_expression.clone(),
            targets,
            repo_ids: vec![candidate.repo_id],
            now,
            run_id,
        },
    )
    .await;
    true
}

/// Gives up on a catch-up whose window has run out, and reports the run as the
/// failure it turned out to be.
///
/// Returns whether the wait was actually ended: a marker that could not be
/// cleared is left for the next pass rather than reported now and again then.
async fn abandon(state: &AppState, candidate: &RepoCatchUpCandidate, now: Timestamp) -> bool {
    if !drop_marker(state, candidate, "give-up window passed").await {
        return false;
    }
    tracing::warn!(
        schedule_id = candidate.schedule_id,
        repo_id = candidate.repo_id,
        missed_occurrence = %candidate.pending_for,
        waited_minutes = candidate.give_up_minutes,
        "repository catch-up: abandoned, the repository did not come back in time"
    );
    // Every host that would have written this repository, and only this
    // repository: the schedule's others were written on the day.
    let pairs = db::get_schedule_targets_for_run(&state.pool, candidate.schedule_id)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|target| AbandonedPair {
            agent_id: target.agent_id,
            hostname: target.hostname,
            repo_id: candidate.repo_id,
            repo_name: candidate.repo_name.clone(),
        })
        .collect();
    report_abandoned_catch_up(
        state,
        &AbandonedCatchUp {
            schedule_id: candidate.schedule_id,
            schedule_name: &candidate.schedule_name,
            pending_for: candidate.pending_for,
            give_up_minutes: candidate.give_up_minutes,
            absent: format!("repository '{}'", candidate.repo_name),
            event_host: &candidate.repo_name,
            next_run_at: candidate.next_run_at,
            pairs,
            now,
        },
    )
    .await;
    true
}

/// Clears one marker, returning whether it is now safe to act on it. A failed
/// clear means the marker is still set, and acting anyway would run the same
/// catch-up again on the next pass; a marker someone else cleared first (the
/// poller and "Check now" can race) is theirs to act on, not this caller's.
async fn drop_marker(state: &AppState, candidate: &RepoCatchUpCandidate, why: &str) -> bool {
    match db::catch_up::clear_repo_catch_up_pending(
        &state.pool,
        candidate.schedule_id,
        candidate.repo_id,
    )
    .await
    {
        Ok(taken) => taken,
        Err(e) => {
            tracing::error!(
                schedule_id = candidate.schedule_id,
                repo_id = candidate.repo_id,
                why,
                error = %e,
                "failed to clear a repository catch-up marker; leaving it for the next pass"
            );
            false
        }
    }
}

impl PassOutcome {
    /// Folds one host's result into the pass total.
    pub(crate) fn merge(&mut self, other: Self) {
        self.probed = self.probed.saturating_add(other.probed);
        self.reachable = self.reachable.saturating_add(other.reachable);
        self.started = self.started.saturating_add(other.started);
        self.abandoned = self.abandoned.saturating_add(other.abandoned);
        self.dropped = self.dropped.saturating_add(other.dropped);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> Timestamp {
        Timestamp::utc(2026, 9, 6, 9, 0, 0).unwrap()
    }

    /// A miss recorded at 02:00 this morning, seven hours before `now()`,
    /// re-checked every 15 minutes and never yet probed.
    fn candidate() -> RepoCatchUpCandidate {
        RepoCatchUpCandidate {
            schedule_id: 1,
            schedule_name: "Nightly servers".to_owned(),
            schedule_type: shared::types::ScheduleType::Backup,
            cron_expression: "0 2 * * *".to_owned(),
            repo_id: 7,
            repo_name: "borg-nas".to_owned(),
            repo_host_id: 3,
            pending_for: Timestamp::utc(2026, 9, 6, 2, 0, 0).unwrap(),
            last_probe_at: None,
            next_run_at: Some(Timestamp::utc(2026, 9, 7, 2, 0, 0).unwrap()),
            min_lead_minutes: 120,
            recheck_minutes: 15,
            give_up_minutes: 0,
            waits: true,
            schedule_enabled: true,
            repo_enabled: true,
        }
    }

    #[test]
    fn a_marker_never_probed_is_due_one_interval_after_the_miss() {
        let c = candidate();
        assert_eq!(
            window(&c).next_probe_at(),
            c.pending_for + shared::time::minutes(15)
        );
        assert_eq!(next_action(&c, now()), PendingAction::Probe);
    }

    #[test]
    fn a_marker_probed_moments_ago_waits_out_its_interval() {
        let mut c = candidate();
        c.last_probe_at = Some(now() - shared::time::minutes(6));
        assert_eq!(next_action(&c, now()), PendingAction::Wait);
    }

    #[test]
    fn a_marker_probed_a_full_interval_ago_is_due_again() {
        let mut c = candidate();
        c.last_probe_at = Some(now() - shared::time::minutes(15));
        assert_eq!(next_action(&c, now()), PendingAction::Probe);
    }

    /// Every gate is the operator saying they no longer want this run, so none
    /// of them reports a failure - the marker is simply dropped.
    #[test]
    fn a_marker_whose_schedule_stopped_qualifying_is_dropped() {
        for break_it in [
            (|c: &mut RepoCatchUpCandidate| c.waits = false) as fn(&mut _),
            |c: &mut RepoCatchUpCandidate| c.schedule_enabled = false,
            |c: &mut RepoCatchUpCandidate| c.repo_enabled = false,
        ] {
            let mut c = candidate();
            break_it(&mut c);
            assert_eq!(next_action(&c, now()), PendingAction::Drop);
        }
    }

    #[test]
    fn zero_means_wait_indefinitely() {
        let c = candidate();
        assert_eq!(c.give_up_minutes, 0);
        assert_eq!(window(&c).give_up_at(), None);
        // A week past the miss and it is still only ever due another probe.
        assert_eq!(
            next_action(&c, now() + shared::time::days(7)),
            PendingAction::Probe
        );
    }

    #[test]
    fn a_wait_past_its_window_is_given_up_on() {
        let mut c = candidate();
        c.give_up_minutes = 3 * 24 * 60;
        assert_eq!(
            window(&c).give_up_at(),
            Some(c.pending_for + shared::time::days(3))
        );
        assert_eq!(
            next_action(&c, c.pending_for + shared::time::days(3)),
            PendingAction::GiveUp
        );
    }

    /// The window is measured from the missed occurrence, not from the last
    /// probe, so probing does not extend it.
    #[test]
    fn probing_does_not_extend_the_give_up_window() {
        let mut c = candidate();
        c.give_up_minutes = 60;
        c.last_probe_at = Some(c.pending_for + shared::time::minutes(45));
        assert_eq!(
            next_action(&c, c.pending_for + shared::time::minutes(61)),
            PendingAction::GiveUp
        );
    }

    /// Giving up wins over probing: a marker that is both past its window and
    /// due a probe is abandoned rather than asked one more time, so the window
    /// means what it says.
    #[test]
    fn giving_up_is_decided_before_probing() {
        let mut c = candidate();
        c.give_up_minutes = 30;
        let later = c.pending_for + shared::time::hours(2);
        assert!(later >= window(&c).next_probe_at());
        assert_eq!(next_action(&c, later), PendingAction::GiveUp);
    }

    /// A window no longer than the re-check interval would otherwise be given up
    /// on at the very moment its first probe comes due, without the host ever
    /// being asked. It gets that probe; once asked, the window holds.
    #[test]
    fn a_window_equal_to_the_interval_is_probed_once_before_giving_up() {
        let mut c = candidate();
        c.give_up_minutes = c.recheck_minutes;
        let deadline = c.pending_for + shared::time::minutes(i64::from(c.recheck_minutes));
        assert_eq!(next_action(&c, deadline), PendingAction::Probe);

        c.last_probe_at = Some(deadline);
        assert_eq!(next_action(&c, deadline), PendingAction::GiveUp);
    }

    /// A disqualified marker is dropped even after its window has passed: there
    /// is no failure to report for a run nobody is waiting for any more.
    #[test]
    fn dropping_wins_over_giving_up() {
        let mut c = candidate();
        c.give_up_minutes = 30;
        c.schedule_enabled = false;
        assert_eq!(
            next_action(&c, c.pending_for + shared::time::days(1)),
            PendingAction::Drop
        );
    }

    #[test]
    fn a_wait_inside_its_window_keeps_going() {
        let mut c = candidate();
        c.give_up_minutes = 3 * 24 * 60;
        assert_eq!(
            next_action(&c, c.pending_for + shared::time::days(2)),
            PendingAction::Probe
        );
    }

    #[test]
    fn pass_outcomes_add_up() {
        let mut a = PassOutcome {
            probed: 1,
            reachable: 1,
            started: 2,
            abandoned: 0,
            dropped: 1,
        };
        let b = PassOutcome {
            probed: 2,
            reachable: 0,
            started: 0,
            abandoned: 3,
            dropped: 1,
        };
        a.merge(b);
        assert_eq!(
            a,
            PassOutcome {
                probed: 3,
                reachable: 1,
                started: 2,
                abandoned: 3,
                dropped: 2,
            }
        );
    }

    /// A repository removed while a pass runs must not hold up the others
    /// waiting on the same host: the probe falls back to the next one. The
    /// host here refuses connections, so the probe answers at once.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_removed_repository_does_not_hold_up_its_hosts_probe(pool: sqlx::PgPool) {
        let repo = db::insert_repo(
            &pool,
            &db::InsertRepoParams {
                name: "still-here",
                repo_path: "/backup/still-here",
                ssh_user: "borg",
                ssh_host: "127.0.0.1",
                ssh_port: 1,
                passphrase_encrypted: b"encrypted_data",
                compression: "lz4",
                encryption: "repokey",
                owner_id: None,
                sync_schedule: None,
            },
        )
        .await
        .unwrap();
        let state = crate::test_support::build_test_state(pool, b"repo-catch-up-test-key-material");

        let gone = RepoCatchUpCandidate {
            repo_id: 999_999,
            repo_host_id: repo.repo_host_id,
            ..candidate()
        };
        let present = RepoCatchUpCandidate {
            repo_id: repo.id,
            repo_host_id: repo.repo_host_id,
            ..candidate()
        };

        let outcome = process_host(
            &state,
            repo.repo_host_id,
            vec![gone, present],
            now(),
            ProbePolicy::Forced,
        )
        .await;

        assert_eq!(outcome.probed, 1, "the host must still be asked");
        assert_eq!(outcome.reachable, 0);
    }

    /// A repository on a host that refuses SSH at once.
    async fn repo_refusing_ssh(pool: &sqlx::PgPool, name: &str) -> db::RepoRow {
        db::insert_repo(
            pool,
            &db::InsertRepoParams {
                name,
                repo_path: "/backup/refusing",
                ssh_user: "borg",
                ssh_host: "127.0.0.1",
                ssh_port: 1,
                passphrase_encrypted: b"encrypted_data",
                compression: "lz4",
                encryption: "repokey",
                owner_id: None,
                sync_schedule: None,
            },
        )
        .await
        .unwrap()
    }

    /// A host no repository uses any more has no SSH login to ask with, so
    /// asking it answers "not reachable" without trying to connect.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_host_no_repository_uses_counts_as_not_answering(pool: sqlx::PgPool) {
        let repo = repo_refusing_ssh(&pool, "moved-away").await;
        db::delete_repo(&pool, repo.id).await.unwrap();
        let state = crate::test_support::build_test_state(pool, b"repo-catch-up-test-key-material");

        assert!(!probe_host(&state, repo.repo_host_id).await.unwrap());
    }

    /// A check that cannot be remembered on the machine is logged, not
    /// raised: the answer itself still decides what the pass does.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_host_check_that_cannot_be_remembered_is_logged(pool: sqlx::PgPool) {
        use tracing_subscriber::layer::SubscriberExt as _;

        let repo = repo_refusing_ssh(&pool, "unrecorded").await;
        pool.close().await;
        let state = crate::test_support::build_test_state(pool, b"repo-catch-up-test-key-material");
        let logs = crate::log_buffer::LogBuffer::default();
        let subscriber = tracing_subscriber::registry()
            .with(crate::log_buffer::LogBufferLayer::new(logs.clone()));
        let _subscriber_guard = crate::test_support::set_test_default(subscriber);

        record_machine_check(&state, &repo, false).await;

        assert_eq!(
            logs.entries(
                usize::MAX,
                Some("warn"),
                Some("failed to record a host check")
            )
            .len(),
            1
        );
    }

    /// A repository that comes back too close to its schedule's next run is
    /// not caught up - that run does the same work - and the marker is gone
    /// rather than left for the next pass. Pinned to a fixed clock: the demo's
    /// "Check now" always has room, so without this the branch would only be
    /// exercised on the days the calendar happened to put the next run close.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_catch_up_too_close_to_the_next_run_is_dropped_not_run(pool: sqlx::PgPool) {
        let repo = db::insert_repo(
            &pool,
            &db::InsertRepoParams {
                name: "back-too-late",
                repo_path: "/backup/back-too-late",
                ssh_user: "borg",
                ssh_host: "127.0.0.1",
                ssh_port: 1,
                passphrase_encrypted: b"encrypted_data",
                compression: "lz4",
                encryption: "repokey",
                owner_id: None,
                sync_schedule: None,
            },
        )
        .await
        .unwrap();
        let schedule = db::insert_schedule(
            &pool,
            repo.id,
            &db::ScheduleParams::for_test("too-close-schedule", "0 2 * * *"),
            None,
        )
        .await
        .unwrap();
        // A host to run it on, so that only the floor stands between the
        // marker and a started run.
        let agent = db::insert_agent(&pool, "too-close-host", None, "hash", None, None)
            .await
            .unwrap();
        db::insert_schedule_targets(&pool, schedule.id, &[(agent.id, 0)])
            .await
            .unwrap();
        let pending_for = candidate().pending_for;
        db::catch_up::mark_repo_catch_up_pending(&pool, schedule.id, repo.id, pending_for, None)
            .await
            .unwrap();
        let state = crate::test_support::build_test_state(pool, b"repo-catch-up-test-key-material");

        // The next run is an hour away, inside the two-hour floor.
        let too_close = RepoCatchUpCandidate {
            schedule_id: schedule.id,
            repo_id: repo.id,
            repo_host_id: repo.repo_host_id,
            next_run_at: now().checked_add(shared::time::hours(1)),
            min_lead_minutes: 120,
            ..candidate()
        };

        assert!(
            !dispatch(&state, &too_close, now()).await,
            "a catch-up inside the floor must not be started"
        );
        assert!(
            db::catch_up::list_repo_catch_up_candidates(
                &state.pool,
                RepoCatchUpFilter::Schedule(schedule.id),
            )
            .await
            .unwrap()
            .is_empty(),
            "the decision is made once: the marker must not wait for another pass"
        );
        assert!(
            !dispatch(&state, &too_close, now()).await,
            "a marker already taken must not be acted on a second time"
        );
    }

    /// A schedule with one target, waiting to catch up on its repository, and
    /// the candidate the poller would read for it.
    async fn waiting_catch_up(pool: &sqlx::PgPool, name: &str) -> RepoCatchUpCandidate {
        let agent = db::insert_agent(pool, &format!("{name}-agent"), None, "hash", None, None)
            .await
            .unwrap();
        let repo = db::insert_repo(
            pool,
            &db::InsertRepoParams {
                name,
                repo_path: "/backup/catch-up",
                ssh_user: "borg",
                ssh_host: "127.0.0.1",
                ssh_port: 1,
                passphrase_encrypted: b"encrypted_data",
                compression: "lz4",
                encryption: "repokey",
                owner_id: None,
                sync_schedule: None,
            },
        )
        .await
        .unwrap();
        let schedule = db::insert_schedule(
            pool,
            repo.id,
            &db::ScheduleParams::for_test(name, "0 2 * * *"),
            None,
        )
        .await
        .unwrap();
        db::insert_schedule_targets(pool, schedule.id, &[(agent.id, 0)])
            .await
            .unwrap();
        db::catch_up::mark_repo_catch_up_pending(pool, schedule.id, repo.id, now(), None)
            .await
            .unwrap();
        db::catch_up::list_repo_catch_up_candidates(pool, RepoCatchUpFilter::Schedule(schedule.id))
            .await
            .unwrap()
            .into_iter()
            .next()
            .unwrap()
    }

    /// A repository that never came back inside the window is given up on once: its
    /// marker is cleared, the activity log says so, and a second pass finds nothing
    /// left to give up on.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn an_abandoned_repo_catch_up_is_reported_once_and_its_marker_cleared(
        pool: sqlx::PgPool,
    ) {
        let candidate = waiting_catch_up(&pool, "gave-up-repo").await;
        let state = crate::test_support::build_test_state(pool.clone(), b"repo-catch-up-test-key");

        assert!(abandon(&state, &candidate, now()).await);

        let events = db::get_system_events(
            &pool,
            10,
            shared::types::AcknowledgedFilter::All,
            crate::db::SystemEventScope::default(),
        )
        .await
        .unwrap();
        let reported: Vec<_> = events
            .iter()
            .filter(|e| e.event_type == shared::types::SystemEventType::ScheduleCatchUpAbandoned)
            .collect();
        assert_eq!(reported.len(), 1, "one report for the one repository");
        let message = &reported.first().unwrap().message;
        assert!(
            message.contains("repository 'gave-up-repo' did not come back"),
            "{message}"
        );
        assert!(
            db::catch_up::list_repo_catch_up_candidates(
                &state.pool,
                RepoCatchUpFilter::Schedule(candidate.schedule_id),
            )
            .await
            .unwrap()
            .is_empty()
        );
        assert!(
            !abandon(&state, &candidate, now()).await,
            "a marker already taken is not acted on again"
        );
        state
            .task_registry
            .shutdown(std::time::Duration::from_secs(30))
            .await;
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_catch_up_with_room_before_the_next_run_is_dispatched(pool: sqlx::PgPool) {
        let candidate = RepoCatchUpCandidate {
            next_run_at: Some(Timestamp::utc(2026, 9, 9, 9, 0, 0).unwrap()),
            min_lead_minutes: 120,
            ..waiting_catch_up(&pool, "catch-up-with-room").await
        };
        let state = crate::test_support::build_test_state(pool.clone(), b"repo-catch-up-test-key");

        let started = dispatch(&state, &candidate, now()).await;

        assert!(
            started,
            "three days out leaves plenty of room for a catch-up"
        );
        state
            .background_task_tracker
            .assert_idle(std::time::Duration::from_secs(30))
            .await;
    }
}
