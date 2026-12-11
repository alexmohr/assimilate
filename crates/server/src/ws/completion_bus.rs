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
    /// Whether the operation succeeded.
    pub success: bool,
}

/// The operation a caller dispatched and now waits for: which agent runs it,
/// on which repository, and what kind of operation it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AwaitedOperation {
    /// ID of the agent the command was sent to.
    pub agent_id: i64,
    /// Repository the command runs against.
    pub repo_id: i64,
    /// The kind of operation the command started.
    pub kind: ScheduleType,
}

impl OperationOutcome {
    /// Whether this outcome reports the end of `awaited`.
    #[must_use]
    pub fn concludes(&self, awaited: AwaitedOperation) -> bool {
        self.agent_id == awaited.agent_id
            && self.repo_id == awaited.repo_id
            && self.kind == awaited.kind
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
/// Instead, the wait is bounded only by the agent's connection: if the agent
/// disconnects, it can no longer report completion, so that's treated as the
/// terminal outcome.
pub async fn wait_for_completion(
    registry: &AgentRegistry,
    rx: broadcast::Receiver<OperationOutcome>,
    awaited: AwaitedOperation,
) -> CompletionOutcome {
    wait_for_completion_with_poll_interval(registry, rx, awaited, CONNECTIVITY_POLL_INTERVAL).await
}

async fn wait_for_completion_with_poll_interval(
    registry: &AgentRegistry,
    mut rx: broadcast::Receiver<OperationOutcome>,
    awaited: AwaitedOperation,
    poll_interval: Duration,
) -> CompletionOutcome {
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
            () = tokio::time::sleep(poll_interval) => {
                if !registry.is_connected(awaited.agent_id).await {
                    return CompletionOutcome::AgentDisconnected;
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
    const BACKUP: AwaitedOperation = AwaitedOperation {
        agent_id: 1,
        repo_id: 1,
        kind: ScheduleType::Backup,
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

    /// Sets up a `CompletionBus`/`AgentRegistry` pair with agent `1` connected
    /// and a `wait_for_completion_with_poll_interval` waiter (10ms poll, so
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
            async move {
                wait_for_completion_with_poll_interval(
                    &registry,
                    rx,
                    BACKUP,
                    Duration::from_millis(10),
                )
                .await
            }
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
