// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Ending an agent connection with a close code that tells the agent whether
//! to stop or to reconnect.

use axum::extract::ws::{CloseFrame, Message};
use futures_util::Sink;

use super::session::write_frame;

/// The close codes an agent connection ends with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CloseCode {
    /// Agents treat it as fatal and stop: retrying cannot help.
    Refused,
    /// RFC 6455's "Try Again Later": agents reconnect as after any other
    /// lost connection.
    TryAgainLater,
    /// RFC 6455's "Service Restart": the server is going down to come back,
    /// so agents reconnect at once instead of backing off.
    ServiceRestart,
}

impl CloseCode {
    const fn code(self) -> u16 {
        match self {
            Self::Refused => 4001,
            Self::TryAgainLater => 1013,
            Self::ServiceRestart => 1012,
        }
    }
}

/// Ends the connection with a reason the agent stops on.
pub(super) async fn send_close<Si>(ws_sink: &mut Si, reason: &'static str)
where
    Si: Sink<Message> + Unpin,
    Si::Error: std::fmt::Display,
{
    close_with(ws_sink, CloseCode::Refused, reason).await;
}

/// Ends the connection with a reason the agent retries after.
pub(super) async fn send_retry_later<Si>(ws_sink: &mut Si, reason: &'static str)
where
    Si: Sink<Message> + Unpin,
    Si::Error: std::fmt::Display,
{
    close_with(ws_sink, CloseCode::TryAgainLater, reason).await;
}

/// Ends the connection because the server is shutting down: the agent
/// reconnects as soon as the server is back, rather than finding out from a
/// connection that just stops.
pub(super) async fn send_restarting<Si>(ws_sink: &mut Si)
where
    Si: Sink<Message> + Unpin,
    Si::Error: std::fmt::Display,
{
    close_with(ws_sink, CloseCode::ServiceRestart, "server restarting").await;
}

async fn close_with<Si>(ws_sink: &mut Si, code: CloseCode, reason: &'static str)
where
    Si: Sink<Message> + Unpin,
    Si::Error: std::fmt::Display,
{
    let close = Message::Close(Some(CloseFrame {
        code: code.code(),
        reason: reason.into(),
    }));
    if let Err(e) = write_frame(ws_sink, close).await {
        tracing::debug!(error = %e, "ws send failed");
    }
}
