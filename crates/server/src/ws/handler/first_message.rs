// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The first message of an agent connection: the `Hello` or enrollment it
//! must open with within [`HELLO_TIMEOUT`], and how the connection is closed
//! when it does not.

use axum::extract::ws::Message;
use futures_util::{Sink, Stream, StreamExt};
use shared::{
    agent_channel::{ChannelError, ws::WsChannelError},
    protocol::AgentToServer,
    snapshot::FsSnapshotKind,
};

use super::close::{send_close, send_retry_later};
use crate::{
    AppState,
    ws::pre_auth::{AgentBuildText, HELLO_TIMEOUT, InvalidBuildText},
};

/// Why a connection that sent neither a `Hello` nor an `Enroll` within
/// [`HELLO_TIMEOUT`] is closed.
pub(super) const HELLO_TIMEOUT_REASON: &str = "timed out waiting for Hello";

/// Why a connection whose first message the channel could not read, such as
/// one over the pre-auth size limit, is closed.
pub(super) const UNREADABLE_HELLO_REASON: &str = "could not read the Hello message";

pub(super) struct HelloFields {
    pub(super) hostname: String,
    pub(super) token: String,
    pub(super) agent_version: String,
    pub(super) agent_git_sha: Option<String>,
    pub(super) agent_build_time: Option<String>,
    pub(super) agent_commit_count: Option<u32>,
    pub(super) supports_restart: bool,
    pub(super) restart_unavailable_reason: Option<String>,
    pub(super) instance_id: Option<String>,
    pub(super) snapshot_tools: Vec<FsSnapshotKind>,
    pub(super) borg: Option<shared::borg::BorgStatus>,
    pub(super) running_backups: Option<Vec<String>>,
}

impl HelloFields {
    /// The agent's version, once it and every other build detail the `Hello`
    /// reports can be logged and stored as they are.
    pub(super) fn build_version(&self) -> Result<AgentBuildText<'_>, InvalidBuildText> {
        [
            self.agent_git_sha.as_deref(),
            self.agent_build_time.as_deref(),
        ]
        .into_iter()
        .flatten()
        .try_for_each(|detail| AgentBuildText::parse(detail).map(drop))?;
        AgentBuildText::parse(&self.agent_version)
    }
}

/// What an agent opens a connection with.
pub(super) enum FirstMessage {
    /// An agent with a token.
    Hello(Box<HelloFields>),
    /// A host trading an enrollment token for one.
    Enroll(super::enroll::EnrollRequest),
}

/// Why a connection did not open with a usable first message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum NoFirstMessage {
    /// It sent something else, closed, or sent a frame that failed the
    /// channel's checks: a client that does not speak the protocol, or one
    /// whose frames were altered, replayed or malformed, which retrying will
    /// not change.
    Unexpected,
    /// The connection failed reading it, a message over the pre-auth limit
    /// included. An agent may only have been unlucky, so it may retry.
    Unreadable,
}

/// An error reading a connection's first message, which says whether the
/// agent may retry after it.
pub(super) trait FirstReadError {
    /// [`NoFirstMessage::Unreadable`] if trying again may get through,
    /// [`NoFirstMessage::Unexpected`] if it cannot.
    fn no_first_message(&self) -> NoFirstMessage;
}

impl<E> FirstReadError for WsChannelError<E> {
    fn no_first_message(&self) -> NoFirstMessage {
        match self {
            Self::Transport(_) | Self::Channel(ChannelError::MessageTooLarge) => {
                NoFirstMessage::Unreadable
            }
            Self::Channel(
                ChannelError::KeyDerivation
                | ChannelError::InvalidPublicKey
                | ChannelError::Handshake
                | ChannelError::Decrypt
                | ChannelError::Encrypt
                | ChannelError::Malformed
                | ChannelError::NonceExhausted,
            )
            | Self::Unencrypted
            | Self::InvalidUtf8
            | Self::Closed => NoFirstMessage::Unexpected,
        }
    }
}

/// The fake sockets tests drive a connection with fail as a socket does.
#[cfg(test)]
impl FirstReadError for std::io::Error {
    fn no_first_message(&self) -> NoFirstMessage {
        NoFirstMessage::Unreadable
    }
}

pub(super) async fn read_first_message<St, E>(
    ws_stream: &mut St,
) -> Result<FirstMessage, NoFirstMessage>
where
    St: Stream<Item = Result<Message, E>> + Unpin,
    E: FirstReadError,
{
    match ws_stream.next().await {
        Some(Ok(Message::Text(text))) => match serde_json::from_str::<AgentToServer>(text.as_str())
        {
            Ok(AgentToServer::Hello {
                hostname,
                token,
                agent_version,
                agent_git_sha,
                agent_build_time,
                agent_commit_count,
                supports_restart,
                restart_unavailable_reason,
                instance_id,
                snapshot_tools,
                vss_snapshots,
                borg,
                running_backups,
            }) => Ok(FirstMessage::Hello(Box::new(HelloFields {
                hostname,
                token,
                agent_version,
                agent_git_sha,
                agent_build_time,
                agent_commit_count,
                supports_restart,
                restart_unavailable_reason,
                instance_id,
                snapshot_tools: snapshot_tools
                    .into_iter()
                    .chain(vss_snapshots.then_some(FsSnapshotKind::Vss))
                    .collect(),
                borg,
                running_backups,
            }))),
            Ok(AgentToServer::Enroll {
                hostname,
                domain,
                enrollment_token,
            }) => Ok(FirstMessage::Enroll(super::enroll::EnrollRequest {
                hostname,
                domain,
                enrollment_token,
            })),
            Ok(_) | Err(_) => Err(NoFirstMessage::Unexpected),
        },
        Some(Ok(Message::Close(_) | Message::Binary(_) | Message::Ping(_) | Message::Pong(_)))
        | None => Err(NoFirstMessage::Unexpected),
        Some(Err(e)) => Err(e.no_first_message()),
    }
}

/// Waits up to [`HELLO_TIMEOUT`] for the connection's first message and
/// returns its `Hello`. Serves an enrollment instead, or closes the
/// connection with the reason, and returns `None`.
pub(super) async fn receive_hello<Si, St, E>(
    ws_sink: &mut Si,
    ws_stream: &mut St,
    state: &AppState,
) -> Option<HelloFields>
where
    Si: Sink<Message> + Unpin,
    Si::Error: std::fmt::Display,
    St: Stream<Item = Result<Message, E>> + Unpin,
    E: FirstReadError,
{
    let first = tokio::time::timeout(HELLO_TIMEOUT, read_first_message(ws_stream)).await;
    match first {
        Ok(Ok(FirstMessage::Hello(hello))) => Some(*hello),
        Ok(Ok(FirstMessage::Enroll(request))) => {
            super::enroll::handle_enroll(ws_sink, state, request).await;
            None
        }
        Ok(Err(NoFirstMessage::Unexpected)) => {
            send_close(ws_sink, "expected Hello message").await;
            None
        }
        Ok(Err(NoFirstMessage::Unreadable)) => {
            tracing::warn!("agent's first message could not be read");
            send_retry_later(ws_sink, UNREADABLE_HELLO_REASON).await;
            None
        }
        Err(_elapsed) => {
            tracing::warn!("agent did not send its Hello in time");
            send_retry_later(ws_sink, HELLO_TIMEOUT_REASON).await;
            None
        }
    }
}

#[cfg(test)]
mod tests;
