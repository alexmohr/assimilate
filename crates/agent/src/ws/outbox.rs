// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The agent's messages for the server, kept until they are written.
//!
//! A message taken off the queue is held here until its send succeeds. A
//! send that fails, or a connection that ends while it is under way, leaves
//! it in place, and the next connection sends it before anything queued
//! after it: a `BackupCompleted` that finished as the link dropped still
//! reaches the server.

use shared::protocol::AgentToServer;
use tokio::sync::mpsc;

use super::WsError;

/// The queue of messages for the server, and the one being sent.
#[derive(Debug)]
pub(super) struct Outbox {
    queue: mpsc::Receiver<AgentToServer>,
    unsent: Option<AgentToServer>,
}

impl Outbox {
    pub(super) fn new(queue: mpsc::Receiver<AgentToServer>) -> Self {
        Self {
            queue,
            unsent: None,
        }
    }

    /// The message to send next: the one an earlier send left behind, else
    /// the next one queued. It stays here until [`Self::sent`] lets go of it.
    /// `None` once nothing is left and every sender is gone.
    ///
    /// Cancel safe: a call dropped while it waits for the queue loses
    /// nothing.
    pub(super) async fn next(&mut self) -> Option<&AgentToServer> {
        if self.unsent.is_none() {
            self.unsent = self.queue.recv().await;
        }
        self.unsent.as_ref()
    }

    /// Lets go of the message [`Self::next`] handed out, now that it was
    /// written, or can never be.
    pub(super) fn sent(&mut self) -> Option<AgentToServer> {
        self.unsent.take()
    }

    /// Drops the message [`Self::next`] handed out, which failed to
    /// serialize: it never will, and retrying it would end every connection.
    pub(super) fn unserializable(&mut self, error: serde_json::Error) -> WsError {
        self.unsent = None;
        WsError::Serialize(error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cancelled(repo: i64) -> AgentToServer {
        AgentToServer::BackupCancelled {
            repo_id: shared::types::RepoId(repo),
        }
    }

    /// The repository `msg`, one of [`cancelled`]'s, names.
    fn repo(msg: Option<&AgentToServer>) -> Option<serde_json::Value> {
        let value = serde_json::to_value(msg?).unwrap();
        value.pointer("/payload/repo_id").cloned()
    }

    #[tokio::test]
    async fn a_message_not_yet_sent_is_handed_out_again_before_later_ones() {
        let (tx, rx) = mpsc::channel(4);
        let mut outbox = Outbox::new(rx);
        tx.send(cancelled(1)).await.unwrap();
        tx.send(cancelled(2)).await.unwrap();

        assert_eq!(repo(outbox.next().await), Some(1.into()));
        // The send failed: nothing called `sent`.
        assert_eq!(repo(outbox.next().await), Some(1.into()));

        assert_eq!(repo(outbox.sent().as_ref()), Some(1.into()));
        assert_eq!(repo(outbox.next().await), Some(2.into()));
    }

    #[tokio::test]
    async fn the_held_message_outlives_the_senders() {
        let (tx, rx) = mpsc::channel(1);
        let mut outbox = Outbox::new(rx);
        tx.send(cancelled(3)).await.unwrap();
        drop(tx);

        assert_eq!(repo(outbox.next().await), Some(3.into()));
        assert_eq!(repo(outbox.next().await), Some(3.into()));
        outbox.sent();
        assert!(outbox.next().await.is_none());
    }

    #[tokio::test]
    async fn a_message_that_cannot_be_serialized_is_dropped() {
        let (tx, rx) = mpsc::channel(2);
        let mut outbox = Outbox::new(rx);
        tx.send(cancelled(1)).await.unwrap();
        tx.send(cancelled(2)).await.unwrap();

        assert_eq!(repo(outbox.next().await), Some(1.into()));
        let error = serde_json::from_str::<u8>("not a number").unwrap_err();
        assert!(matches!(
            outbox.unserializable(error),
            WsError::Serialize(_)
        ));
        assert_eq!(repo(outbox.next().await), Some(2.into()));
    }
}
