// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use std::time::Duration;

use shared::types::ScheduleType;
use tokio::sync::broadcast;

use super::registry::AgentRegistry;

/// How often to check that the agent is still connected while waiting for it to
/// report completion. Borg backups have no fixed upper bound on duration (a large
/// repository can legitimately take many hours), so the wait itself has no timeout;
/// this poll is only a way to notice early that the agent has gone away.
const CONNECTIVITY_POLL_INTERVAL: Duration = Duration::from_secs(30);

/// How long a wait goes on for an agent process that lost its connection to
/// come back. A server or reverse-proxy restart cuts every agent's socket at
/// once; the agent reconnects within seconds and its backup, still running,
/// reports once it is back, so giving up on the first missed poll would close
/// a run that is about to report.
pub(crate) const RECONNECT_GRACE: Duration = Duration::from_mins(5);

/// How often a wait checks on the agent, and how long it waits for one that
/// went away.
#[derive(Debug, Clone, Copy)]
struct WaitTiming {
    poll_interval: Duration,
    reconnect_grace: Duration,
}

/// The result of a triggered operation reported by the agent.
#[derive(Debug, Clone)]
pub struct OperationOutcome {
    /// ID of the agent that completed the operation.
    pub agent_id: i64,
    /// Repository ID the operation was performed on.
    pub repo_id: i64,
    /// Which kind of operation finished: a backup, a check or a verify.
    ///
    /// A waiter only accepts an outcome of the kind it dispatched, so a
    /// stale backup announcement (a cancel, or an abandonment on reconnect)
    /// is never taken as the end of a check on the same agent and repository.
    pub kind: ScheduleType,
    /// The run that finished, when the operation is a run the server
    /// dispatched and the report of its end names it.
    pub run_id: Option<String>,
    /// Whether the operation succeeded.
    pub success: bool,
}

/// The operation a caller dispatched and now waits for: which agent runs it,
/// on which repository, and what kind of operation it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AwaitedOperation<'a> {
    /// ID of the agent the command was sent to.
    pub agent_id: i64,
    /// Repository the command runs against.
    pub repo_id: i64,
    /// The kind of operation the command started.
    pub kind: ScheduleType,
    /// The run the command started, for a backup, whose result names it.
    pub run_id: Option<&'a str>,
}

impl OperationOutcome {
    /// Whether this outcome reports the end of `awaited`. One that names
    /// another run does not: the late result of a run the server had given up
    /// on arrives while the next backup of the same agent and repository is
    /// already awaited. An outcome that names no run (a cancel, a rejection,
    /// an old agent) concludes whichever is.
    #[must_use]
    pub fn concludes(&self, awaited: AwaitedOperation<'_>) -> bool {
        self.agent_id == awaited.agent_id
            && self.repo_id == awaited.repo_id
            && self.kind == awaited.kind
            && self
                .run_id
                .as_deref()
                .zip(awaited.run_id)
                .is_none_or(|(finished, awaited)| finished == awaited)
    }
}

/// Broadcast bus for operation completion events, allowing callers to await
/// the result of a triggered backup, check, or verify.
#[derive(Clone, Debug)]
pub struct CompletionBus {
    tx: broadcast::Sender<OperationOutcome>,
}

impl CompletionBus {
    /// Create a new completion bus with a 256-capacity channel.
    #[must_use]
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(256);
        Self { tx }
    }

    /// Publish an operation outcome to all subscribers.
    pub fn publish(&self, outcome: OperationOutcome) {
        let _ = self.tx.send(outcome);
    }

    /// Subscribe to completion events.
    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<OperationOutcome> {
        self.tx.subscribe()
    }
}

impl Default for CompletionBus {
    fn default() -> Self {
        Self::new()
    }
}

/// The result of waiting for a triggered operation to finish.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompletionOutcome {
    /// The operation completed successfully.
    Success,
    /// The operation failed.
    Failed,
    /// The agent disconnected (or the bus shut down) before reporting completion.
    /// Sequential schedules treat this the same as a failure, but it's tracked
    /// separately so callers can log the distinct cause.
    AgentDisconnected,
}

/// Waits for the completion event of `awaited` on `rx`.
///
/// `rx` must be subscribed only once the caller holds the repository's lock,
/// right before it sends the command. Subscribing any earlier - say, before
/// queueing on the lock behind another run on the same agent and repository -
/// buffers that earlier run's completion, which this wait would then take as
/// its own and return while its own operation is still running (#748).
///
/// There is deliberately no fixed timeout: a legitimate backup of a large
/// repository can run for many hours, and bailing out early would let the next
/// target in a sequential schedule start while the prior one is still running.
/// Instead, the wait is bounded only by the agent's connection: once the agent
/// is gone it can no longer report completion, so that is the terminal
/// outcome. An agent that names its process (its Hello's instance id) gets
/// [`RECONNECT_GRACE`] to come back as that same process, whose report then
/// still ends the wait; one that comes back as another process lost the
/// operation with the old one.
pub async fn wait_for_completion(
    registry: &AgentRegistry,
    rx: broadcast::Receiver<OperationOutcome>,
    awaited: AwaitedOperation<'_>,
) -> CompletionOutcome {
    wait_for_completion_with_timing(
        registry,
        rx,
        awaited,
        WaitTiming {
            poll_interval: CONNECTIVITY_POLL_INTERVAL,
            reconnect_grace: RECONNECT_GRACE,
        },
    )
    .await
}

/// Where the agent running an awaited operation stands at one poll.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AgentPresence {
    /// Connected as the process it ran the operation in, or as a process
    /// the server cannot tell apart from it.
    Running,
    /// Not connected, but it may come back as the same process.
    Away,
    /// Gone for good: not connected without a process to come back as, or
    /// connected as another process.
    Gone,
}

async fn agent_presence(
    registry: &AgentRegistry,
    agent_id: i64,
    instance: Option<&str>,
) -> AgentPresence {
    match (registry.instance_id(agent_id).await, instance) {
        (Some(_), None) => AgentPresence::Running,
        (Some(now), Some(instance)) if now.as_deref() == Some(instance) => AgentPresence::Running,
        (Some(_), Some(_)) | (None, None) => AgentPresence::Gone,
        (None, Some(_)) => AgentPresence::Away,
    }
}

async fn wait_for_completion_with_timing(
    registry: &AgentRegistry,
    mut rx: broadcast::Receiver<OperationOutcome>,
    awaited: AwaitedOperation<'_>,
    timing: WaitTiming,
) -> CompletionOutcome {
    let instance = registry.instance_id(awaited.agent_id).await.flatten();
    let mut away_since: Option<tokio::time::Instant> = None;
    // Outlives each turn of the loop: a timer started anew for every outcome
    // on the bus would never fire while other agents report faster than it.
    let mut poll = tokio::time::interval(timing.poll_interval);
    poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // The first tick completes at once.
    poll.tick().await;
    loop {
        tokio::select! {
            outcome = rx.recv() => {
                match outcome {
                    Ok(o) if o.concludes(awaited) => {
                        return if o.success {
                            CompletionOutcome::Success
                        } else {
                            CompletionOutcome::Failed
                        };
                    }
                    Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(broadcast::error::RecvError::Closed) => {
                        return CompletionOutcome::AgentDisconnected;
                    }
                }
            }
            _ = poll.tick() => {
                match agent_presence(registry, awaited.agent_id, instance.as_deref()).await {
                    AgentPresence::Running => away_since = None,
                    AgentPresence::Gone => return CompletionOutcome::AgentDisconnected,
                    AgentPresence::Away => {
                        let since = *away_since.get_or_insert_with(tokio::time::Instant::now);
                        if since.elapsed() >= timing.reconnect_grace {
                            return CompletionOutcome::AgentDisconnected;
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A backup by agent `1` of repository `1`: what every waiter below
    /// dispatched unless a test says otherwise.
    const BACKUP: AwaitedOperation<'static> = AwaitedOperation {
        agent_id: 1,
        repo_id: 1,
        kind: ScheduleType::Backup,
        run_id: None,
    };

    fn finished(
        agent_id: i64,
        repo_id: i64,
        kind: ScheduleType,
        success: bool,
    ) -> OperationOutcome {
        OperationOutcome {
            agent_id,
            repo_id,
            kind,
            run_id: None,
            success,
        }
    }

    #[tokio::test]
    async fn wait_for_completion_returns_success_on_matching_outcome() {
        let bus = CompletionBus::new();
        let registry = AgentRegistry::new();
        let rx = bus.subscribe();

        bus.publish(finished(1, 1, ScheduleType::Backup, true));

        let outcome = wait_for_completion(&registry, rx, BACKUP).await;
        assert_eq!(outcome, CompletionOutcome::Success);
    }

    #[tokio::test]
    async fn wait_for_completion_ignores_unrelated_outcomes() {
        let bus = CompletionBus::new();
        let registry = AgentRegistry::new();
        let rx = bus.subscribe();

        bus.publish(finished(2, 1, ScheduleType::Backup, true));
        bus.publish(finished(1, 2, ScheduleType::Backup, true));
        bus.publish(finished(1, 1, ScheduleType::Backup, false));

        let outcome = wait_for_completion(&registry, rx, BACKUP).await;
        assert_eq!(outcome, CompletionOutcome::Failed);
    }

    #[tokio::test]
    async fn wait_for_completion_ignores_outcomes_of_another_kind() {
        // A backup announcement for the same agent and repository - say, a
        // cancel of a backup that is no longer running - must not end the
        // wait for a check: the check is still running on the agent.
        let bus = CompletionBus::new();
        let registry = AgentRegistry::new();
        let rx = bus.subscribe();

        bus.publish(finished(1, 1, ScheduleType::Backup, false));
        bus.publish(finished(1, 1, ScheduleType::Verify, false));
        bus.publish(finished(1, 1, ScheduleType::Check, true));

        let check = AwaitedOperation {
            kind: ScheduleType::Check,
            ..BACKUP
        };
        let outcome = wait_for_completion(&registry, rx, check).await;
        assert_eq!(outcome, CompletionOutcome::Success);
    }

    /// The late result of a run the server had given up on names that run, so
    /// it does not end the wait for the backup dispatched after it.
    #[tokio::test]
    async fn wait_for_completion_ignores_the_result_of_another_run() {
        let bus = CompletionBus::new();
        let registry = AgentRegistry::new();
        let rx = bus.subscribe();

        bus.publish(OperationOutcome {
            run_id: Some("run-late".to_owned()),
            ..finished(1, 1, ScheduleType::Backup, true)
        });
        bus.publish(OperationOutcome {
            run_id: Some("run-awaited".to_owned()),
            ..finished(1, 1, ScheduleType::Backup, false)
        });

        let awaited = AwaitedOperation {
            run_id: Some("run-awaited"),
            ..BACKUP
        };
        let outcome = wait_for_completion(&registry, rx, awaited).await;
        assert_eq!(outcome, CompletionOutcome::Failed);
    }

    /// An end that names no run - a cancel, or an agent too old to name it -
    /// is that of whichever backup is awaited.
    #[test]
    fn an_outcome_without_a_run_id_concludes_any_awaited_run() {
        let awaited = AwaitedOperation {
            run_id: Some("run-awaited"),
            ..BACKUP
        };
        assert!(finished(1, 1, ScheduleType::Backup, false).concludes(awaited));
        assert!(!finished(1, 1, ScheduleType::Check, false).concludes(awaited));
    }

    /// Polls every 10ms, so disconnect-driven tests resolve quickly, and
    /// gives a reconnecting agent 200ms.
    const FAST: WaitTiming = WaitTiming {
        poll_interval: Duration::from_millis(10),
        reconnect_grace: Duration::from_millis(200),
    };

    /// A waiter for agent `1`/repo `1` with agent `1` connected as the
    /// process `instance`, already running.
    async fn waiter_for_instance(
        instance: &str,
    ) -> (
        CompletionBus,
        AgentRegistry,
        tokio::task::JoinHandle<CompletionOutcome>,
    ) {
        let bus = CompletionBus::new();
        let registry = AgentRegistry::new();
        let (tx, _) = tokio::sync::mpsc::channel(1);
        registry
            .register(1, tx, false, None, Some(instance.to_owned()))
            .await;
        let rx = bus.subscribe();
        let wait = tokio::spawn({
            let registry = registry.clone();
            async move { wait_for_completion_with_timing(&registry, rx, BACKUP, FAST).await }
        });
        // Lets the wait see the agent's process before a test takes it away.
        tokio::time::sleep(Duration::from_millis(30)).await;
        (bus, registry, wait)
    }

    /// A server or proxy restart cuts the agent's socket mid-backup; the
    /// same agent process reconnects and reports. That report ends the wait,
    /// rather than the run having been given up on the first missed poll.
    #[tokio::test]
    async fn a_report_after_the_same_agent_reconnects_ends_the_wait() {
        let (bus, registry, wait) = waiter_for_instance("process-a").await;

        tokio::time::sleep(Duration::from_millis(30)).await;
        registry.unregister(1).await;
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert!(
            !wait.is_finished(),
            "the wait gives the agent time to come back"
        );
        let (tx, _) = tokio::sync::mpsc::channel(1);
        registry
            .register(1, tx, false, None, Some("process-a".to_owned()))
            .await;
        // Past the grace: back in time, the agent is waited on again.
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!wait.is_finished());
        bus.publish(finished(1, 1, ScheduleType::Backup, true));

        let outcome = tokio::time::timeout(Duration::from_secs(1), wait)
            .await
            .expect("the report ends the wait")
            .unwrap();
        assert_eq!(outcome, CompletionOutcome::Success);
    }

    /// A report the agent sends while it is still away (queued, then
    /// delivered on its next connection) is not lost either.
    #[tokio::test]
    async fn a_report_published_while_the_agent_is_away_ends_the_wait() {
        let (bus, registry, wait) = waiter_for_instance("process-a").await;

        registry.unregister(1).await;
        tokio::time::sleep(Duration::from_millis(30)).await;
        bus.publish(finished(1, 1, ScheduleType::Backup, false));

        let outcome = tokio::time::timeout(Duration::from_secs(1), wait)
            .await
            .expect("the report ends the wait")
            .unwrap();
        assert_eq!(outcome, CompletionOutcome::Failed);
    }

    #[tokio::test]
    async fn an_agent_that_does_not_come_back_in_time_is_given_up_on() {
        let (_bus, registry, wait) = waiter_for_instance("process-a").await;

        registry.unregister(1).await;

        let outcome = tokio::time::timeout(Duration::from_secs(2), wait)
            .await
            .expect("the wait ends once the grace is over")
            .unwrap();
        assert_eq!(outcome, CompletionOutcome::AgentDisconnected);
    }

    /// Back as another process, the agent lost the operation with the old
    /// one: nothing will report it.
    #[tokio::test]
    async fn an_agent_that_comes_back_as_another_process_is_given_up_on() {
        let (_bus, registry, wait) = waiter_for_instance("process-a").await;

        registry.unregister(1).await;
        let (tx, _) = tokio::sync::mpsc::channel(1);
        registry
            .register(1, tx, false, None, Some("process-b".to_owned()))
            .await;

        let outcome = tokio::time::timeout(Duration::from_millis(150), wait)
            .await
            .expect("the wait ends at the next poll, without waiting out the grace")
            .unwrap();
        assert_eq!(outcome, CompletionOutcome::AgentDisconnected);
    }

    /// Sets up a `CompletionBus`/`AgentRegistry` pair with agent `1` connected
    /// and a `wait_for_completion_with_timing` waiter (10ms poll, so
    /// disconnect-driven tests resolve quickly) already running against
    /// agent `1`/repo `1`. Shared by every test below that needs a waiter in
    /// the background to then race some event against.
    async fn setup_connected_waiter() -> (
        CompletionBus,
        AgentRegistry,
        tokio::task::JoinHandle<CompletionOutcome>,
    ) {
        let bus = CompletionBus::new();
        let registry = AgentRegistry::new();
        let (tx, _) = tokio::sync::mpsc::channel(1);
        registry.register(1, tx, false, None, None).await;

        let rx = bus.subscribe();
        let wait = tokio::spawn({
            let registry = registry.clone();
            async move { wait_for_completion_with_timing(&registry, rx, BACKUP, FAST).await }
        });
        (bus, registry, wait)
    }

    #[tokio::test]
    async fn wait_for_completion_keeps_waiting_while_agent_stays_connected() {
        // A long-running backup must not be abandoned just because it's slow;
        // with no completion event and a connected agent, the wait never resolves
        // on its own.
        let (_bus, _registry, wait) = setup_connected_waiter().await;

        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!wait.is_finished());
        wait.abort();
    }

    #[tokio::test]
    async fn wait_for_completion_detects_agent_disconnect() {
        let (_bus, registry, wait) = setup_connected_waiter().await;

        tokio::time::sleep(Duration::from_millis(30)).await;
        registry.unregister(1).await;

        let outcome = tokio::time::timeout(Duration::from_secs(1), wait)
            .await
            .expect("wait_for_completion should resolve shortly after disconnect")
            .expect("task should not panic");
        assert_eq!(outcome, CompletionOutcome::AgentDisconnected);
    }

    /// Every outcome on the bus wakes every waiter, so a busy server - or one
    /// agent repeating a message - must not keep the connectivity check from
    /// ever being reached.
    #[tokio::test(start_paused = true)]
    async fn unrelated_outcomes_do_not_put_off_the_disconnect_check() {
        let (bus, registry, wait) = setup_connected_waiter().await;
        tokio::time::sleep(Duration::from_millis(30)).await;
        registry.unregister(1).await;

        let chatter = tokio::spawn(async move {
            loop {
                bus.publish(finished(2, 2, ScheduleType::Backup, false));
                tokio::time::sleep(Duration::from_millis(3)).await;
            }
        });
        let outcome = tokio::time::timeout(Duration::from_secs(1), wait).await;
        chatter.abort();

        assert_eq!(
            outcome
                .expect("the wait ends although the bus is never quiet")
                .unwrap(),
            CompletionOutcome::AgentDisconnected
        );
    }

    #[tokio::test]
    async fn wait_for_completion_wakes_on_abandonment_event_despite_agent_staying_connected() {
        // Simulates an agent reconnect under the same hostname: the registry
        // never reports a disconnect (a replacement registration keeps
        // `is_connected` true throughout), so the only way a waiter tied to
        // the abandoned session can ever resolve is an explicit publish - the
        // same one `abandon_stale_operations_on_reconnect` sends once it marks
        // the stale backup as failed.
        let (bus, registry, wait) = setup_connected_waiter().await;

        tokio::time::sleep(Duration::from_millis(30)).await;
        // The agent reconnects under the same ID - registry still shows it
        // connected the whole time.
        let (tx2, _) = tokio::sync::mpsc::channel(1);
        let replaced = registry.register(1, tx2, false, None, None).await;
        assert!(replaced);
        assert!(registry.is_connected(1).await);

        bus.publish(finished(1, 1, ScheduleType::Backup, false));

        let outcome = tokio::time::timeout(Duration::from_secs(1), wait)
            .await
            .expect("wait_for_completion should resolve once the abandonment event is published")
            .expect("task should not panic");
        assert_eq!(outcome, CompletionOutcome::Failed);
    }
}
