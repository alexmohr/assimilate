// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The rollout's scheduling, against a fake driver whose hosts finish when
//! the test lets them, on paused time.

use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use shared::responses::{UpgradeHostState, UpgradeMethod, UpgradeRolloutState};
use tokio::sync::Semaphore;

use super::*;

struct Fake {
    connected: Mutex<HashSet<i64>>,
    busy: Mutex<HashSet<i64>>,
    failing: Mutex<HashMap<i64, String>>,
    started: Mutex<Vec<i64>>,
    running: AtomicUsize,
    most_running: AtomicUsize,
    release: Semaphore,
}

impl Fake {
    fn online(agents: &[i64]) -> Arc<Self> {
        let fake = Self {
            connected: Mutex::default(),
            busy: Mutex::default(),
            failing: Mutex::default(),
            started: Mutex::default(),
            running: AtomicUsize::default(),
            most_running: AtomicUsize::default(),
            release: Semaphore::new(0),
        };
        fake.connected.lock().unwrap().extend(agents);
        Arc::new(fake)
    }

    fn started(&self) -> Vec<i64> {
        self.started.lock().unwrap().clone()
    }
}

impl UpgradeDriver for Fake {
    fn is_connected(&self, agent_id: i64) -> impl Future<Output = bool> + Send {
        std::future::ready(self.connected.lock().unwrap().contains(&agent_id))
    }

    fn is_busy(&self, agent_id: i64) -> impl Future<Output = bool> + Send {
        std::future::ready(self.busy.lock().unwrap().contains(&agent_id))
    }

    async fn upgrade(&self, job: UpgradeJob, progress: Progress) -> Result<(), String> {
        self.started.lock().unwrap().push(job.agent_id);
        let now = self
            .running
            .fetch_add(1, Ordering::SeqCst)
            .saturating_add(1);
        self.most_running.fetch_max(now, Ordering::SeqCst);
        progress.set(UpgradeHostState::Installing);
        self.release.acquire().await.unwrap().forget();
        self.running.fetch_sub(1, Ordering::SeqCst);
        self.failing
            .lock()
            .unwrap()
            .get(&job.agent_id)
            .map_or(Ok(()), |error| Err(error.clone()))
    }

    fn changed(&self) {}
}

fn host(agent_id: i64, method: UpgradeMethod) -> PlannedHost {
    PlannedHost {
        agent_id,
        hostname: format!("host-{agent_id}"),
        domain: None,
        from_version: Some("1.0.0".to_owned()),
        method,
        ssh: None,
        already_current: false,
    }
}

fn self_updating(agents: &[i64]) -> Vec<PlannedHost> {
    agents
        .iter()
        .map(|&agent| host(agent, UpgradeMethod::SelfUpdate))
        .collect()
}

/// Lets the scheduler and the hosts run until nothing moves.
async fn settle() {
    tokio::time::sleep(Duration::from_millis(50)).await;
}

fn states(rollouts: &UpgradeRollouts) -> Vec<UpgradeHostState> {
    rollouts
        .status()
        .unwrap()
        .hosts
        .iter()
        .map(|host| host.state)
        .collect()
}

fn rollout_state(rollouts: &UpgradeRollouts) -> UpgradeRolloutState {
    rollouts.status().unwrap().state
}

#[tokio::test(start_paused = true)]
async fn no_more_hosts_are_upgraded_at_once_than_the_concurrency() {
    let fake = Fake::online(&[1, 2, 3, 4, 5]);
    let rollouts = UpgradeRollouts::default();
    rollouts
        .start(
            "2.0.0".to_owned(),
            2,
            self_updating(&[1, 2, 3, 4, 5]),
            Arc::clone(&fake),
        )
        .unwrap();
    settle().await;

    assert_eq!(fake.started(), [1, 2]);
    assert_eq!(
        states(&rollouts),
        [
            UpgradeHostState::Installing,
            UpgradeHostState::Installing,
            UpgradeHostState::Queued,
            UpgradeHostState::Queued,
            UpgradeHostState::Queued,
        ]
    );

    fake.release.add_permits(5);
    settle().await;
    tokio::time::sleep(scheduler::POLL.saturating_mul(3)).await;

    assert_eq!(fake.started(), [1, 2, 3, 4, 5]);
    assert_eq!(fake.most_running.load(Ordering::SeqCst), 2);
    assert!(
        states(&rollouts)
            .iter()
            .all(|s| *s == UpgradeHostState::Done)
    );
    assert_eq!(rollout_state(&rollouts), UpgradeRolloutState::Finished);
}

#[tokio::test(start_paused = true)]
async fn an_offline_agent_waits_without_holding_a_slot() {
    let fake = Fake::online(&[2]);
    let rollouts = UpgradeRollouts::default();
    rollouts
        .start(
            "2.0.0".to_owned(),
            1,
            self_updating(&[1, 2]),
            Arc::clone(&fake),
        )
        .unwrap();
    settle().await;

    assert_eq!(fake.started(), [2]);
    assert_eq!(
        states(&rollouts),
        [
            UpgradeHostState::WaitingForConnection,
            UpgradeHostState::Installing
        ]
    );

    fake.release.add_permits(1);
    fake.connected.lock().unwrap().insert(1);
    tokio::time::sleep(scheduler::POLL.saturating_mul(2)).await;
    assert_eq!(fake.started(), [2, 1]);

    fake.release.add_permits(1);
    tokio::time::sleep(scheduler::POLL.saturating_mul(2)).await;
    assert_eq!(
        states(&rollouts),
        [UpgradeHostState::Done, UpgradeHostState::Done]
    );
    assert_eq!(rollout_state(&rollouts), UpgradeRolloutState::Finished);
}

#[tokio::test(start_paused = true)]
async fn a_host_over_ssh_does_not_wait_for_its_agent() {
    let fake = Fake::online(&[]);
    let rollouts = UpgradeRollouts::default();
    rollouts
        .start(
            "2.0.0".to_owned(),
            1,
            vec![host(1, UpgradeMethod::Ssh)],
            Arc::clone(&fake),
        )
        .unwrap();
    settle().await;

    assert_eq!(fake.started(), [1]);
}

#[tokio::test(start_paused = true)]
async fn an_agent_that_never_connects_fails_when_its_wait_runs_out() {
    let fake = Fake::online(&[]);
    let rollouts = UpgradeRollouts::default();
    rollouts
        .start(
            "2.0.0".to_owned(),
            1,
            self_updating(&[1]),
            Arc::clone(&fake),
        )
        .unwrap();

    tokio::time::sleep(LIFETIME.saturating_sub(Duration::from_mins(1))).await;
    assert_eq!(states(&rollouts), [UpgradeHostState::WaitingForConnection]);

    tokio::time::sleep(Duration::from_mins(2)).await;
    let rollout = rollouts.status().unwrap();
    assert_eq!(
        rollout.hosts.first().unwrap().state,
        UpgradeHostState::Failed
    );
    assert_eq!(
        rollout.hosts.first().unwrap().error.as_deref(),
        Some("the agent did not connect")
    );
    assert_eq!(rollout.state, UpgradeRolloutState::Finished);
    assert_eq!(fake.started(), Vec::<i64>::new());
}

/// Each host waits for its own agent: retrying one host restarts its wait,
/// and leaves the others' as they were.
#[tokio::test(start_paused = true)]
async fn a_retry_restarts_the_wait_of_that_host_only() {
    let fake = Fake::online(&[1]);
    fake.failing
        .lock()
        .unwrap()
        .insert(1, "the updater refused".to_owned());
    let rollouts = UpgradeRollouts::default();
    rollouts
        .start(
            "2.0.0".to_owned(),
            1,
            self_updating(&[1, 2]),
            Arc::clone(&fake),
        )
        .unwrap();
    fake.release.add_permits(1);
    settle().await;
    assert_eq!(
        states(&rollouts),
        [
            UpgradeHostState::Failed,
            UpgradeHostState::WaitingForConnection
        ]
    );

    tokio::time::sleep(LIFETIME / 2).await;
    fake.connected.lock().unwrap().remove(&1);
    rollouts.retry(1, None, Arc::clone(&fake)).unwrap();
    tokio::time::sleep(LIFETIME / 2 + Duration::from_mins(1)).await;
    assert_eq!(
        states(&rollouts),
        [
            UpgradeHostState::WaitingForConnection,
            UpgradeHostState::Failed
        ],
        "the first host was retried half way and still waits; the second ran out"
    );

    tokio::time::sleep(LIFETIME / 2).await;
    assert_eq!(
        states(&rollouts),
        [UpgradeHostState::Failed, UpgradeHostState::Failed]
    );
    assert_eq!(rollout_state(&rollouts), UpgradeRolloutState::Finished);
}

#[tokio::test(start_paused = true)]
async fn a_busy_agent_waits_for_its_backup_without_holding_a_slot() {
    let fake = Fake::online(&[1, 2]);
    fake.busy.lock().unwrap().insert(1);
    let rollouts = UpgradeRollouts::default();
    rollouts
        .start(
            "2.0.0".to_owned(),
            1,
            self_updating(&[1, 2]),
            Arc::clone(&fake),
        )
        .unwrap();
    settle().await;

    assert_eq!(
        states(&rollouts),
        [
            UpgradeHostState::WaitingForBackup,
            UpgradeHostState::Installing
        ]
    );

    fake.busy.lock().unwrap().clear();
    fake.release.add_permits(2);
    tokio::time::sleep(scheduler::POLL.saturating_mul(3)).await;
    assert_eq!(fake.started(), [2, 1]);
    assert_eq!(rollout_state(&rollouts), UpgradeRolloutState::Finished);
}

#[tokio::test(start_paused = true)]
async fn a_failed_host_does_not_stop_the_others_and_can_be_retried() {
    let fake = Fake::online(&[1, 2]);
    fake.failing
        .lock()
        .unwrap()
        .insert(1, "signature check failed".to_owned());
    let rollouts = UpgradeRollouts::default();
    rollouts
        .start(
            "2.0.0".to_owned(),
            1,
            self_updating(&[1, 2]),
            Arc::clone(&fake),
        )
        .unwrap();
    fake.release.add_permits(2);
    tokio::time::sleep(scheduler::POLL.saturating_mul(3)).await;

    let rollout = rollouts.status().unwrap();
    assert_eq!(rollout.state, UpgradeRolloutState::Finished);
    assert_eq!(
        rollout.hosts.first().unwrap().state,
        UpgradeHostState::Failed
    );
    assert_eq!(
        rollout.hosts.first().unwrap().error.as_deref(),
        Some("signature check failed")
    );
    assert_eq!(rollout.hosts.get(1).unwrap().state, UpgradeHostState::Done);

    assert_eq!(
        rollouts.retry(2, None, Arc::clone(&fake)).unwrap_err(),
        RolloutError::NotFailed
    );
    assert_eq!(
        rollouts.retry(9, None, Arc::clone(&fake)).unwrap_err(),
        RolloutError::NotInRollout
    );

    fake.failing.lock().unwrap().clear();
    let retried = rollouts.retry(1, None, Arc::clone(&fake)).unwrap();
    assert_eq!(retried.state, UpgradeRolloutState::Running);
    assert_eq!(
        retried.hosts.first().unwrap().state,
        UpgradeHostState::Queued
    );
    assert_eq!(retried.hosts.first().unwrap().error, None);

    fake.release.add_permits(1);
    tokio::time::sleep(scheduler::POLL.saturating_mul(3)).await;
    assert_eq!(
        states(&rollouts),
        [UpgradeHostState::Done, UpgradeHostState::Done]
    );
    assert_eq!(rollout_state(&rollouts), UpgradeRolloutState::Finished);
}

#[tokio::test(start_paused = true)]
async fn stopping_lets_running_hosts_finish_and_starts_no_other() {
    let fake = Fake::online(&[1, 2, 3]);
    let rollouts = UpgradeRollouts::default();
    rollouts
        .start(
            "2.0.0".to_owned(),
            1,
            self_updating(&[1, 2, 3]),
            Arc::clone(&fake),
        )
        .unwrap();
    settle().await;

    let stopping = rollouts.stop().unwrap();
    assert_eq!(stopping.state, UpgradeRolloutState::Stopping);
    assert_eq!(
        states(&rollouts),
        [
            UpgradeHostState::Installing,
            UpgradeHostState::Stopped,
            UpgradeHostState::Stopped,
        ]
    );
    assert_eq!(
        rollouts.retry(1, None, Arc::clone(&fake)).unwrap_err(),
        RolloutError::Stopping
    );

    fake.release.add_permits(3);
    tokio::time::sleep(scheduler::POLL.saturating_mul(3)).await;
    assert_eq!(fake.started(), [1]);
    assert_eq!(*states(&rollouts).first().unwrap(), UpgradeHostState::Done);
    assert_eq!(rollout_state(&rollouts), UpgradeRolloutState::Finished);
}

#[tokio::test(start_paused = true)]
async fn a_host_already_on_the_target_version_is_done_at_once() {
    let fake = Fake::online(&[1]);
    let rollouts = UpgradeRollouts::default();
    let current = PlannedHost {
        already_current: true,
        ..host(1, UpgradeMethod::SelfUpdate)
    };

    let started = rollouts
        .start("2.0.0".to_owned(), 1, vec![current], Arc::clone(&fake))
        .unwrap();
    assert_eq!(started.hosts.first().unwrap().state, UpgradeHostState::Done);
    settle().await;

    assert_eq!(fake.started(), Vec::<i64>::new());
    assert_eq!(rollout_state(&rollouts), UpgradeRolloutState::Finished);
}

#[tokio::test(start_paused = true)]
async fn one_rollout_runs_at_a_time_and_only_a_finished_one_is_dismissed() {
    let fake = Fake::online(&[1]);
    let rollouts = UpgradeRollouts::default();
    assert_eq!(rollouts.stop().unwrap_err(), RolloutError::NotFound);
    rollouts
        .start(
            "2.0.0".to_owned(),
            1,
            self_updating(&[1]),
            Arc::clone(&fake),
        )
        .unwrap();

    assert_eq!(
        rollouts
            .start(
                "2.0.0".to_owned(),
                1,
                self_updating(&[1]),
                Arc::clone(&fake)
            )
            .unwrap_err(),
        RolloutError::AlreadyRunning
    );
    assert_eq!(rollouts.dismiss().unwrap_err(), RolloutError::StillRunning);

    fake.release.add_permits(1);
    tokio::time::sleep(scheduler::POLL.saturating_mul(2)).await;
    rollouts.dismiss().unwrap();
    assert!(rollouts.status().is_none());
}

#[test]
fn the_ssh_password_is_never_in_debug_output() {
    let target = SshTarget {
        host: "web-01".to_owned(),
        user: "root".to_owned(),
        port: 22,
        password: Some("hunter2".to_owned()),
    };

    let debug = format!("{target:?}");

    assert!(!debug.contains("hunter2"), "{debug}");
    assert!(debug.contains("[REDACTED]"), "{debug}");
}

fn ssh_target(host: &str) -> SshTarget {
    SshTarget {
        host: host.to_owned(),
        user: "root".to_owned(),
        port: 22,
        password: None,
    }
}

#[tokio::test(start_paused = true)]
async fn a_retry_with_new_ssh_details_uses_them_from_then_on() {
    let fake = Fake::online(&[]);
    fake.failing
        .lock()
        .unwrap()
        .insert(1, "connection refused".to_owned());
    let rollouts = UpgradeRollouts::default();
    let over_ssh = PlannedHost {
        ssh: Some(ssh_target("old.example")),
        ..host(1, UpgradeMethod::Ssh)
    };
    rollouts
        .start("2.0.0".to_owned(), 1, vec![over_ssh], Arc::clone(&fake))
        .unwrap();
    fake.release.add_permits(1);
    tokio::time::sleep(scheduler::POLL.saturating_mul(2)).await;
    assert_eq!(
        rollouts.retryable(1).unwrap(),
        (UpgradeMethod::Ssh, Some(ssh_target("old.example")))
    );

    rollouts
        .retry(1, Some(ssh_target("new.example")), Arc::clone(&fake))
        .unwrap();
    fake.release.add_permits(1);
    tokio::time::sleep(scheduler::POLL.saturating_mul(2)).await;

    assert_eq!(fake.started(), [1, 1]);
    assert_eq!(
        rollouts.retryable(1).unwrap(),
        (UpgradeMethod::Ssh, Some(ssh_target("new.example")))
    );
}

/// Stopping a rollout whose hosts all wait finishes it at once; stopping it
/// again changes nothing, and its scheduler ends on its own.
#[tokio::test(start_paused = true)]
async fn stopping_a_rollout_with_nothing_running_finishes_it() {
    let fake = Fake::online(&[]);
    let rollouts = UpgradeRollouts::default();
    rollouts
        .start(
            "2.0.0".to_owned(),
            1,
            self_updating(&[1]),
            Arc::clone(&fake),
        )
        .unwrap();
    settle().await;
    assert_eq!(states(&rollouts), [UpgradeHostState::WaitingForConnection]);

    let stopped = rollouts.stop().unwrap();
    assert_eq!(stopped.state, UpgradeRolloutState::Finished);
    settle().await;
    let again = rollouts.stop().unwrap();

    assert_eq!(again.state, UpgradeRolloutState::Finished);
    assert_eq!(states(&rollouts), [UpgradeHostState::Stopped]);
    fake.connected.lock().unwrap().insert(1);
    tokio::time::sleep(scheduler::POLL.saturating_mul(2)).await;
    assert_eq!(fake.started(), Vec::<i64>::new());
}

/// A rollout dismissed while its scheduler waits is gone for the scheduler
/// too: nothing is started for it afterwards.
#[tokio::test(start_paused = true)]
async fn a_dismissed_rollout_starts_nothing_more() {
    let fake = Fake::online(&[]);
    let rollouts = UpgradeRollouts::default();
    rollouts
        .start(
            "2.0.0".to_owned(),
            1,
            self_updating(&[1]),
            Arc::clone(&fake),
        )
        .unwrap();
    settle().await;

    rollouts.stop().unwrap();
    rollouts.dismiss().unwrap();
    fake.connected.lock().unwrap().insert(1);
    tokio::time::sleep(scheduler::POLL.saturating_mul(2)).await;

    assert!(rollouts.status().is_none());
    assert_eq!(fake.started(), Vec::<i64>::new());
}

/// The scheduler of a rollout that is gone is told to exit, and starts
/// nothing.
#[test]
fn advancing_a_rollout_that_is_gone_ends_its_scheduler() {
    let rollouts = UpgradeRollouts::default();

    assert!(rollouts.waiting(0).is_none());
    let advance = rollouts.advance(0, &[], tokio::time::Instant::now());

    assert!(advance.starts.is_empty());
    assert!(!advance.changed);
    assert!(advance.exit);
}

/// What the scheduler observed of a host that is no longer waiting, or of
/// one the rollout does not have, is ignored.
#[tokio::test(start_paused = true)]
async fn observations_of_hosts_that_do_not_wait_are_ignored() {
    let fake = Fake::online(&[1, 2]);
    let rollouts = UpgradeRollouts::default();
    let current = PlannedHost {
        already_current: true,
        ..host(1, UpgradeMethod::SelfUpdate)
    };
    rollouts
        .start(
            "2.0.0".to_owned(),
            1,
            vec![current, host(2, UpgradeMethod::SelfUpdate)],
            Arc::clone(&fake),
        )
        .unwrap();
    let online = store::Observation {
        connected: true,
        busy: false,
    };

    let advance = rollouts.advance(0, &[(7, online), (0, online)], tokio::time::Instant::now());

    assert!(advance.starts.is_empty());
    assert!(!advance.changed);
    assert!(!advance.exit);
    assert_eq!(
        states(&rollouts),
        [UpgradeHostState::Done, UpgradeHostState::Queued]
    );
}

/// A host's progress reports only the steps of an upgrade under way; its
/// end is for the rollout to record.
#[tokio::test(start_paused = true)]
async fn progress_reports_only_the_steps_of_an_upgrade() {
    let fake = Fake::online(&[1]);
    let rollouts = UpgradeRollouts::default();
    rollouts
        .start(
            "2.0.0".to_owned(),
            1,
            self_updating(&[1]),
            Arc::clone(&fake),
        )
        .unwrap();
    let online = store::Observation {
        connected: true,
        busy: false,
    };
    let mut advance = rollouts.advance(0, &[(0, online)], tokio::time::Instant::now());
    let (job, progress) = advance.starts.pop().unwrap();
    assert_eq!(job.agent_id, 1);
    assert_eq!(states(&rollouts), [UpgradeHostState::Fetching]);

    progress.set(UpgradeHostState::Done);
    assert_eq!(states(&rollouts), [UpgradeHostState::Fetching]);
    progress.set(UpgradeHostState::Reconnecting);
    assert_eq!(states(&rollouts), [UpgradeHostState::Reconnecting]);

    rollouts.finish_host(&progress, Ok(()));
    assert_eq!(states(&rollouts), [UpgradeHostState::Done]);
}
