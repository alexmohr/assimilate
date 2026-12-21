// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The rollout running on the server, or the last one, and every change made
//! to it: by the API, by its scheduler, and by the hosts being upgraded.

use std::{
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use shared::{
    responses::{
        UpgradeHostState, UpgradeHostStatus, UpgradeMethod, UpgradeRolloutResponse,
        UpgradeRolloutState,
    },
    time::Timestamp,
};
use tokio::{sync::Notify, time::Instant};

use super::{LIFETIME, PlannedHost, SshTarget, UpgradeDriver, UpgradeJob, is_active, scheduler};

/// Why the rollout refused a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RolloutError {
    /// A rollout is running already.
    #[error("an upgrade rollout is already running; stop it or wait for it to finish")]
    AlreadyRunning,
    /// There is no rollout.
    #[error("no upgrade rollout is running or recent")]
    NotFound,
    /// The host is not in the rollout.
    #[error("that agent is not part of the upgrade rollout")]
    NotInRollout,
    /// Only a failed host can be retried.
    #[error("only a host whose upgrade failed can be retried")]
    NotFailed,
    /// The rollout is stopping.
    #[error("the upgrade rollout is stopping; retry the host once it has finished")]
    Stopping,
    /// The rollout has not finished.
    #[error("the upgrade rollout is still running; stop it first")]
    StillRunning,
}

struct Host {
    status: UpgradeHostStatus,
    ssh: Option<SshTarget>,
    /// Counts the host's upgrades, so a report from an earlier one is
    /// ignored.
    attempt: u64,
    /// Until when its agent is waited for if it is offline: the rollout's
    /// start, or the host's last retry, plus [`LIFETIME`].
    deadline: Instant,
}

struct Rollout {
    id: u64,
    state: UpgradeRolloutState,
    target_version: String,
    concurrency: u8,
    started_at: Timestamp,
    hosts: Vec<Host>,
    /// Whether a scheduler task drives the rollout.
    scheduler_running: bool,
}

impl Rollout {
    fn response(&self) -> UpgradeRolloutResponse {
        UpgradeRolloutResponse {
            state: self.state,
            target_version: self.target_version.clone(),
            concurrency: self.concurrency,
            hosts: self.hosts.iter().map(|host| host.status.clone()).collect(),
            started_at: self.started_at,
        }
    }

    fn active(&self) -> usize {
        self.hosts
            .iter()
            .filter(|host| is_active(host.status.state))
            .count()
    }

    /// Marks every host that has not started as stopped, and finishes the
    /// rollout once nothing runs.
    fn settle_stopping(&mut self) {
        self.hosts
            .iter_mut()
            .filter(|host| !host.status.state.is_settled() && !is_active(host.status.state))
            .for_each(|host| host.status.state = UpgradeHostState::Stopped);
        if self.active() == 0 {
            self.finish();
        }
    }

    fn finish(&mut self) {
        self.state = UpgradeRolloutState::Finished;
        self.scheduler_running = false;
    }
}

/// What the scheduler found out about a waiting host.
#[derive(Debug, Clone, Copy)]
pub(super) struct Observation {
    pub(super) connected: bool,
    pub(super) busy: bool,
}

/// What the scheduler is to do after [`UpgradeRollouts::advance`].
pub(super) struct Advance {
    /// Hosts to start upgrading.
    pub(super) starts: Vec<(UpgradeJob, Progress)>,
    /// Whether the rollout changed.
    pub(super) changed: bool,
    /// Whether the scheduler is done.
    pub(super) exit: bool,
}

#[derive(Default)]
struct Inner {
    rollout: Option<Rollout>,
    next_id: u64,
}

/// The rollout running on the server, or the last one.
#[derive(Clone, Default)]
pub struct UpgradeRollouts {
    inner: Arc<Mutex<Inner>>,
    wake: Arc<Notify>,
}

impl UpgradeRollouts {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Starts a rollout of `hosts` to `target_version`, `concurrency` at a
    /// time, upgraded by `driver`.
    ///
    /// # Errors
    ///
    /// Returns [`RolloutError::AlreadyRunning`] if one has not finished.
    pub fn start<D: UpgradeDriver>(
        &self,
        target_version: String,
        concurrency: u8,
        hosts: Vec<PlannedHost>,
        driver: Arc<D>,
    ) -> Result<UpgradeRolloutResponse, RolloutError> {
        let mut inner = self.lock();
        if inner
            .rollout
            .as_ref()
            .is_some_and(|rollout| rollout.state != UpgradeRolloutState::Finished)
        {
            return Err(RolloutError::AlreadyRunning);
        }
        let id = inner.next_id;
        inner.next_id = id.wrapping_add(1);
        let rollout = Rollout {
            id,
            state: UpgradeRolloutState::Running,
            target_version,
            concurrency,
            started_at: Timestamp::now(),
            hosts: hosts.into_iter().map(Host::from).collect(),
            scheduler_running: true,
        };
        let response = rollout.response();
        inner.rollout = Some(rollout);
        drop(inner);
        tokio::spawn(scheduler::run(self.clone(), id, driver));
        Ok(response)
    }

    /// The rollout as it stands, `None` when there is none.
    #[must_use]
    pub fn status(&self) -> Option<UpgradeRolloutResponse> {
        self.lock().rollout.as_ref().map(Rollout::response)
    }

    /// Stops the rollout: hosts being upgraded finish, the others are not
    /// started.
    ///
    /// # Errors
    ///
    /// Returns [`RolloutError::NotFound`] if there is none.
    pub fn stop(&self) -> Result<UpgradeRolloutResponse, RolloutError> {
        let mut inner = self.lock();
        let rollout = inner.rollout.as_mut().ok_or(RolloutError::NotFound)?;
        match rollout.state {
            UpgradeRolloutState::Running | UpgradeRolloutState::Stopping => {
                rollout.state = UpgradeRolloutState::Stopping;
                rollout.settle_stopping();
            }
            UpgradeRolloutState::Finished => {}
        }
        let response = rollout.response();
        drop(inner);
        self.wake.notify_one();
        Ok(response)
    }

    /// How the host `agent_id` was upgraded, and where it was reached, for a
    /// retry to be checked against.
    ///
    /// # Errors
    ///
    /// Returns why the host cannot be retried.
    pub fn retryable(
        &self,
        agent_id: i64,
    ) -> Result<(UpgradeMethod, Option<SshTarget>), RolloutError> {
        let inner = self.lock();
        let rollout = inner.rollout.as_ref().ok_or(RolloutError::NotFound)?;
        let host = rollout
            .hosts
            .iter()
            .find(|host| host.status.agent_id == agent_id)
            .ok_or(RolloutError::NotInRollout)?;
        check_retryable(rollout.state, host)?;
        Ok((host.status.method, host.ssh.clone()))
    }

    /// Puts the failed host `agent_id` back in the queue, with `ssh` in place
    /// of the SSH details it had when given. A finished rollout runs again.
    ///
    /// # Errors
    ///
    /// Returns why the host cannot be retried.
    pub fn retry<D: UpgradeDriver>(
        &self,
        agent_id: i64,
        ssh: Option<SshTarget>,
        driver: Arc<D>,
    ) -> Result<UpgradeRolloutResponse, RolloutError> {
        let mut inner = self.lock();
        let rollout = inner.rollout.as_mut().ok_or(RolloutError::NotFound)?;
        let state = rollout.state;
        let host = rollout
            .hosts
            .iter_mut()
            .find(|host| host.status.agent_id == agent_id)
            .ok_or(RolloutError::NotInRollout)?;
        check_retryable(state, host)?;
        host.status.state = UpgradeHostState::Queued;
        host.status.error = None;
        host.deadline = deadline_from(Instant::now());
        if ssh.is_some() {
            host.ssh = ssh;
        }
        rollout.state = UpgradeRolloutState::Running;
        let spawn = !rollout.scheduler_running;
        rollout.scheduler_running = true;
        let (id, response) = (rollout.id, rollout.response());
        drop(inner);
        if spawn {
            tokio::spawn(scheduler::run(self.clone(), id, driver));
        }
        self.wake.notify_one();
        Ok(response)
    }

    /// Forgets a finished rollout.
    ///
    /// # Errors
    ///
    /// Returns [`RolloutError::StillRunning`] if it has not finished.
    pub fn dismiss(&self) -> Result<(), RolloutError> {
        let mut inner = self.lock();
        match inner.rollout.as_ref().map(|rollout| rollout.state) {
            None => Ok(()),
            Some(UpgradeRolloutState::Finished) => {
                inner.rollout = None;
                Ok(())
            }
            Some(UpgradeRolloutState::Running | UpgradeRolloutState::Stopping) => {
                Err(RolloutError::StillRunning)
            }
        }
    }

    /// The hosts of rollout `id` waiting to start, by index, with their
    /// agent; `None` once the rollout is gone.
    pub(super) fn waiting(&self, id: u64) -> Option<Vec<(usize, i64)>> {
        let inner = self.lock();
        let rollout = inner.rollout.as_ref().filter(|rollout| rollout.id == id)?;
        Some(
            rollout
                .hosts
                .iter()
                .enumerate()
                .filter(|(_, host)| {
                    !host.status.state.is_settled() && !is_active(host.status.state)
                })
                .map(|(index, host)| (index, host.status.agent_id))
                .collect(),
        )
    }

    /// Moves rollout `id` on, given what was `observed` of its waiting hosts
    /// at `now`: starts as many as there are free slots, and finishes the
    /// rollout once every host is settled.
    pub(super) fn advance(
        &self,
        id: u64,
        observed: &[(usize, Observation)],
        now: Instant,
    ) -> Advance {
        let mut inner = self.lock();
        let Some(rollout) = inner.rollout.as_mut().filter(|rollout| rollout.id == id) else {
            return Advance {
                starts: Vec::new(),
                changed: false,
                exit: true,
            };
        };
        let before = rollout.response();
        let mut starts = Vec::new();
        match rollout.state {
            UpgradeRolloutState::Running => {
                let mut free = usize::from(rollout.concurrency).saturating_sub(rollout.active());
                let target_version = rollout.target_version.clone();
                for (index, seen) in observed {
                    let Some(host) = rollout.hosts.get_mut(*index) else {
                        continue;
                    };
                    if host.status.state.is_settled() || is_active(host.status.state) {
                        continue;
                    }
                    let expired = now >= host.deadline;
                    let next = next_state(host.status.method, *seen, expired, free > 0);
                    host.status.state = next;
                    match next {
                        UpgradeHostState::Fetching => {
                            free = free.saturating_sub(1);
                            host.attempt = host.attempt.wrapping_add(1);
                            starts.push((
                                host.job(&target_version),
                                Progress {
                                    rollouts: self.clone(),
                                    id,
                                    index: *index,
                                    attempt: host.attempt,
                                },
                            ));
                        }
                        UpgradeHostState::Failed => {
                            host.status.error = Some("the agent did not connect".to_owned());
                        }
                        UpgradeHostState::Queued
                        | UpgradeHostState::WaitingForBackup
                        | UpgradeHostState::WaitingForConnection
                        | UpgradeHostState::Installing
                        | UpgradeHostState::Reconnecting
                        | UpgradeHostState::Done
                        | UpgradeHostState::Stopped => {}
                    }
                }
                if rollout
                    .hosts
                    .iter()
                    .all(|host| host.status.state.is_settled())
                {
                    rollout.finish();
                }
            }
            UpgradeRolloutState::Stopping => rollout.settle_stopping(),
            UpgradeRolloutState::Finished => rollout.scheduler_running = false,
        }
        let after = rollout.response();
        Advance {
            starts,
            changed: !same(&before, &after),
            exit: !rollout.scheduler_running,
        }
    }

    /// Records how the host `progress` reports for ended.
    pub(super) fn finish_host(&self, progress: &Progress, result: Result<(), String>) {
        let changed = progress.update(|host| {
            match result {
                Ok(()) => host.status.state = UpgradeHostState::Done,
                Err(error) => {
                    host.status.state = UpgradeHostState::Failed;
                    host.status.error = Some(error);
                }
            }
            true
        });
        if changed {
            self.wake.notify_one();
        }
    }

    /// Waits until something changed, or `poll` passed.
    pub(super) async fn wait(&self, poll: Duration) {
        let _ = tokio::time::timeout(poll, self.wake.notified()).await;
    }
}

/// Refuses to retry `host` of a rollout in `state` unless its upgrade failed
/// and the rollout is not stopping.
fn check_retryable(state: UpgradeRolloutState, host: &Host) -> Result<(), RolloutError> {
    match state {
        UpgradeRolloutState::Stopping => Err(RolloutError::Stopping),
        UpgradeRolloutState::Running | UpgradeRolloutState::Finished => {
            if host.status.state == UpgradeHostState::Failed {
                Ok(())
            } else {
                Err(RolloutError::NotFailed)
            }
        }
    }
}

/// Where a waiting host goes next: an offline agent that updates itself
/// waits for its connection until its own wait ends, a busy one
/// for its backup, and any other starts if there is a free slot.
fn next_state(
    method: UpgradeMethod,
    seen: Observation,
    expired: bool,
    slot_free: bool,
) -> UpgradeHostState {
    let needs_connection = match method {
        UpgradeMethod::SelfUpdate => true,
        UpgradeMethod::Ssh => false,
    };
    if needs_connection && !seen.connected {
        return if expired {
            UpgradeHostState::Failed
        } else {
            UpgradeHostState::WaitingForConnection
        };
    }
    if seen.busy {
        return UpgradeHostState::WaitingForBackup;
    }
    if slot_free {
        UpgradeHostState::Fetching
    } else {
        UpgradeHostState::Queued
    }
}

/// When a rollout started or retried at `now` stops waiting for agents.
fn deadline_from(now: Instant) -> Instant {
    now.checked_add(LIFETIME).unwrap_or(now)
}

fn same(a: &UpgradeRolloutResponse, b: &UpgradeRolloutResponse) -> bool {
    a.state == b.state
        && a.hosts.len() == b.hosts.len()
        && a.hosts
            .iter()
            .zip(&b.hosts)
            .all(|(a, b)| a.state == b.state && a.error == b.error)
}

impl From<PlannedHost> for Host {
    fn from(planned: PlannedHost) -> Self {
        Self {
            status: UpgradeHostStatus {
                agent_id: planned.agent_id,
                hostname: planned.hostname,
                domain: planned.domain,
                method: planned.method,
                state: if planned.already_current {
                    UpgradeHostState::Done
                } else {
                    UpgradeHostState::Queued
                },
                from_version: planned.from_version,
                error: None,
            },
            ssh: planned.ssh,
            attempt: 0,
            deadline: deadline_from(Instant::now()),
        }
    }
}

impl Host {
    fn job(&self, target_version: &str) -> UpgradeJob {
        UpgradeJob {
            agent_id: self.status.agent_id,
            hostname: self.status.hostname.clone(),
            domain: self.status.domain.clone(),
            from_version: self.status.from_version.clone(),
            method: self.status.method,
            ssh: self.ssh.clone(),
            target_version: target_version.to_owned(),
        }
    }
}

/// Where one host's upgrade reports how it is going.
#[derive(Clone)]
pub struct Progress {
    rollouts: UpgradeRollouts,
    id: u64,
    index: usize,
    attempt: u64,
}

impl Progress {
    /// A progress that belongs to no rollout, for tests of one host's upgrade.
    #[cfg(test)]
    pub(crate) fn detached() -> Self {
        Self {
            rollouts: UpgradeRollouts::default(),
            id: 0,
            index: 0,
            attempt: 0,
        }
    }

    /// Reports that the host's upgrade moved on to `state`, one of the states
    /// of a host being upgraded. A report for an upgrade that has ended is
    /// ignored.
    pub fn set(&self, state: UpgradeHostState) {
        if !is_active(state) {
            return;
        }
        self.update(|host| {
            let changed = host.status.state != state;
            host.status.state = state;
            changed
        });
    }

    /// Applies `change` to the host if this upgrade of it is still running,
    /// and returns whether it changed anything.
    fn update(&self, change: impl FnOnce(&mut Host) -> bool) -> bool {
        let mut inner = self.rollouts.lock();
        inner
            .rollout
            .as_mut()
            .filter(|rollout| rollout.id == self.id)
            .and_then(|rollout| rollout.hosts.get_mut(self.index))
            .filter(|host| host.attempt == self.attempt && is_active(host.status.state))
            .is_some_and(change)
    }
}
