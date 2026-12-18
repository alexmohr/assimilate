// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Whether the agent is connected to the server right now, for work that
//! needs the server while it runs: a borg login borrows the server's key
//! through its SSH relay, which goes away whenever the agent's connection
//! does.

use std::time::Duration;

use tokio::sync::watch;

/// The agent's connection to the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkState {
    /// Not connected: connecting, or waiting to reconnect.
    Down,
    /// Connected and introduced to the server.
    Up,
}

/// Where the WebSocket client says whether it is connected.
#[derive(Debug)]
pub struct LinkReporter(watch::Sender<LinkState>);

impl LinkReporter {
    pub fn report(&self, state: LinkState) {
        self.0.send_replace(state);
    }

    /// The state last reported.
    #[must_use]
    pub fn state(&self) -> LinkState {
        *self.0.borrow()
    }
}

/// What work waiting for the server reads the connection's state from.
#[derive(Debug, Clone)]
pub struct ServerLink(watch::Receiver<LinkState>);

impl ServerLink {
    /// Waits until the agent is connected, for at most `timeout`. Returns
    /// whether it is.
    pub async fn wait_up(&self, timeout: Duration) -> bool {
        let mut state = self.0.clone();
        tokio::time::timeout(
            timeout,
            state.wait_for(|state| matches!(state, LinkState::Up)),
        )
        .await
        .is_ok_and(|waited| waited.is_ok())
    }
}

/// A connection state starting out [`LinkState::Down`]: the reporting end
/// for the WebSocket client, the reading end for the work that needs it.
#[must_use]
pub fn channel() -> (LinkReporter, ServerLink) {
    let (tx, rx) = watch::channel(LinkState::Down);
    (LinkReporter(tx), ServerLink(rx))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn waiting_ends_as_soon_as_the_agent_reconnects() {
        let (reporter, link) = channel();
        let waiter = tokio::spawn(async move { link.wait_up(Duration::from_mins(5)).await });
        tokio::time::sleep(Duration::from_millis(50)).await;
        reporter.report(LinkState::Up);
        let up = tokio::time::timeout(Duration::from_secs(10), waiter)
            .await
            .expect("the wait ends with the reconnect");
        assert!(up.unwrap());
    }

    #[tokio::test]
    async fn waiting_gives_up_after_its_timeout() {
        let (reporter, link) = channel();
        let started = tokio::time::Instant::now();
        assert!(!link.wait_up(Duration::from_millis(100)).await);
        assert!(started.elapsed() >= Duration::from_millis(100));
        assert_eq!(reporter.state(), LinkState::Down);
    }

    #[tokio::test]
    async fn an_agent_already_connected_does_not_wait() {
        let (reporter, link) = channel();
        reporter.report(LinkState::Up);
        assert!(link.wait_up(Duration::ZERO).await);
    }

    /// With the client gone the agent is shutting down: nothing reconnects.
    #[tokio::test]
    async fn a_client_that_is_gone_never_reconnects() {
        let (reporter, link) = channel();
        drop(reporter);
        assert!(!link.wait_up(Duration::from_secs(1)).await);
    }
}
