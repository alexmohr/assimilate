// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Runs each of the scheduler's loops as its own task, so one that panics is
//! logged and started again rather than silently taking every other loop down
//! with it.

use std::time::Duration;

use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

/// How long a loop that stopped unexpectedly waits before it is started
/// again, so one that fails on every pass does not spin.
const RESTART_DELAY: Duration = Duration::from_secs(30);

/// Aborts the task when dropped, so a loop never outlives its supervisor.
struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Runs `start()`'s loop on its own task until it returns, which a loop does
/// once `shutdown_token` fires. A loop that panics instead is logged as
/// `name` and, unless shutdown has begun, started afresh after
/// [`RESTART_DELAY`].
pub(super) async fn supervise<F, Fut>(
    name: &'static str,
    shutdown_token: CancellationToken,
    start: F,
) where
    F: Fn() -> Fut,
    Fut: Future<Output = ()> + Send + 'static,
{
    loop {
        let mut task = AbortOnDrop(tokio::spawn(start()));
        let Err(error) = (&mut task.0).await else {
            return;
        };
        tracing::error!(
            task = name,
            %error,
            "scheduler loop stopped unexpectedly, restarting it"
        );
        tokio::select! {
            biased;
            () = shutdown_token.cancelled() => return,
            () = tokio::time::sleep(RESTART_DELAY) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    use tokio::time::Instant;
    use tracing_subscriber::layer::SubscriberExt;

    use super::*;
    use crate::log_buffer::{LogBuffer, LogBufferLayer};

    fn restart_logs(logs: &LogBuffer) -> usize {
        logs.entries(
            usize::MAX,
            Some("error"),
            Some("scheduler loop stopped unexpectedly"),
        )
        .len()
    }

    /// A loop that panics is logged and started again after the delay, and
    /// the supervisor returns once the restarted loop returns; one that
    /// panics while shutdown is under way is logged but not started again.
    ///
    /// Both cases in one test: the log line's callsite must only ever be hit
    /// under this test's subscriber, or a test on another thread registering
    /// it first can leave this one's subscriber uninterested.
    #[tokio::test(start_paused = true)]
    async fn a_panicked_loop_is_logged_and_restarted_unless_shutting_down() {
        let logs = LogBuffer::default();
        let subscriber = tracing_subscriber::registry().with(LogBufferLayer::new(logs.clone()));
        let _guard = crate::test_support::set_test_default(subscriber);
        let starts = Arc::new(AtomicUsize::new(0));

        let started = Instant::now();
        supervise("test loop", CancellationToken::new(), || {
            let starts = Arc::clone(&starts);
            async move {
                assert!(
                    starts.fetch_add(1, Ordering::SeqCst) > 0,
                    "first run panics"
                );
            }
        })
        .await;

        assert_eq!(starts.load(Ordering::SeqCst), 2);
        assert_eq!(restart_logs(&logs), 1);
        assert!(started.elapsed() >= RESTART_DELAY);

        let shutdown_token = CancellationToken::new();
        let starts = Arc::new(AtomicUsize::new(0));
        supervise("test loop", shutdown_token.clone(), || {
            let starts = Arc::clone(&starts);
            let shutdown_token = shutdown_token.clone();
            async move {
                starts.fetch_add(1, Ordering::SeqCst);
                shutdown_token.cancel();
                panic!("loop failed during shutdown");
            }
        })
        .await;

        assert_eq!(starts.load(Ordering::SeqCst), 1);
        assert_eq!(restart_logs(&logs), 2);
    }

    /// Dropping the supervisor aborts the loop it is running.
    #[tokio::test]
    async fn dropping_the_supervisor_stops_its_loop() {
        let (sender, receiver) = tokio::sync::oneshot::channel::<()>();
        let sender = std::sync::Mutex::new(Some(sender));
        let supervisor = supervise("test loop", CancellationToken::new(), move || {
            let sender = sender.lock().unwrap().take();
            // Never ready, and holds the sender until the loop is aborted.
            std::future::poll_fn(move |_| {
                let _held_until_aborted = &sender;
                std::task::Poll::<()>::Pending
            })
        });

        let mut supervisor = Box::pin(supervisor);
        assert!(
            tokio::time::timeout(Duration::from_millis(50), &mut supervisor)
                .await
                .is_err(),
            "the loop never returns on its own"
        );
        drop(supervisor);

        assert!(
            receiver.await.is_err(),
            "aborting the loop drops its sender"
        );
    }
}
