// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The message loop of an authenticated agent's session, and the limits that
//! keep one unresponsive agent from holding its connection open forever.
//!
//! A peer that keeps its TCP connection open but stops reading (a zero
//! receive window) blocks every write to it. Each frame therefore gets
//! [`WRITE_TIMEOUT`] to go out, and an agent that has not been heard from for
//! [`LIVENESS_TIMEOUT`] - it answers every ping - is disconnected.

use std::{pin::Pin, time::Duration};

use axum::extract::ws::{Message, Utf8Bytes};
use futures_util::{Sink, SinkExt, Stream, StreamExt};
use shared::protocol::ServerToAgent;
use tokio::{sync::mpsc, time::Sleep};
use tokio_util::sync::CancellationToken;

use super::{
    close::{send_close, send_restarting},
    connection::REVOKED_REASON,
};

/// How long one frame may take to reach the agent before its connection is
/// given up as stalled.
pub(super) const WRITE_TIMEOUT: Duration = Duration::from_secs(30);

/// How long an agent may stay silent before its connection is given up: it
/// answers every ping, so this is three missed pings (see
/// [`PING_INTERVAL`](super::connection::PING_INTERVAL)).
pub(super) const LIVENESS_TIMEOUT: Duration = Duration::from_secs(90);

/// A frame that did not reach the agent.
#[derive(Debug, thiserror::Error)]
pub(super) enum WriteError<E> {
    /// The socket refused it.
    #[error("{0}")]
    Failed(E),
    /// The agent did not take it within [`WRITE_TIMEOUT`].
    #[error("the agent did not take the frame within {WRITE_TIMEOUT:?}")]
    TimedOut,
}

/// Writes `frame` to the agent, giving up after [`WRITE_TIMEOUT`].
pub(super) async fn write_frame<Si>(
    ws_sink: &mut Si,
    frame: Message,
) -> Result<(), WriteError<Si::Error>>
where
    Si: Sink<Message> + Unpin,
{
    tokio::time::timeout(WRITE_TIMEOUT, ws_sink.send(frame))
        .await
        .map_err(|_elapsed| WriteError::TimedOut)?
        .map_err(WriteError::Failed)
}

/// What ends a session's loop besides the agent's messages.
pub(super) struct SessionSignals<'a> {
    /// The server is shutting down.
    pub(super) shutdown: &'a CancellationToken,
    /// The agent's token was revoked.
    pub(super) revoked: &'a CancellationToken,
    /// The registry gave up on the agent: it stopped taking messages.
    pub(super) stalled: &'a CancellationToken,
}

/// Why a session's loop ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SessionEnd {
    /// The agent closed the connection, or every sender to it is gone.
    Closed,
    /// The socket failed on a read or a write.
    Broken,
    /// A frame to the agent did not go out within [`WRITE_TIMEOUT`].
    WriteTimedOut,
    /// Nothing came from the agent for [`LIVENESS_TIMEOUT`].
    Silent,
    /// The registry gave up on the agent.
    Stalled,
    /// The server is shutting down.
    Shutdown,
    /// The agent's token was revoked.
    Revoked,
}

/// What a session's loop hands its caller.
#[derive(Debug)]
pub(super) enum Step {
    /// A text frame from the agent, to be handled before the next step.
    Text(Utf8Bytes),
    /// The session is over.
    End(SessionEnd),
}

/// An authenticated agent's session: relays its outbound channel to the
/// socket and hands back each text frame the agent sends, until either side
/// ends it.
pub(super) struct Session<'a, Si, St> {
    ws_sink: &'a mut Si,
    ws_stream: &'a mut St,
    outbound: &'a mut mpsc::Receiver<ServerToAgent>,
    signals: SessionSignals<'a>,
    hostname: &'a str,
    silence: Pin<Box<Sleep>>,
}

impl<'a, Si, St, E> Session<'a, Si, St>
where
    Si: Sink<Message> + Unpin,
    Si::Error: std::fmt::Display,
    St: Stream<Item = Result<Message, E>> + Unpin,
    E: std::fmt::Display,
{
    pub(super) fn new(
        ws_sink: &'a mut Si,
        ws_stream: &'a mut St,
        outbound: &'a mut mpsc::Receiver<ServerToAgent>,
        signals: SessionSignals<'a>,
        hostname: &'a str,
    ) -> Self {
        Self {
            ws_sink,
            ws_stream,
            outbound,
            signals,
            hostname,
            silence: Box::pin(tokio::time::sleep(LIVENESS_TIMEOUT)),
        }
    }

    /// Runs the session until the agent sends a text frame or the session
    /// ends.
    pub(super) async fn next(&mut self) -> Step {
        let hostname = self.hostname;
        loop {
            tokio::select! {
                // Polled in order, not at random: an ending signal wins over
                // traffic, and a message already queued for the agent goes
                // out before the agent's next frame is read.
                biased;
                () = self.signals.revoked.cancelled() => {
                    tracing::info!(hostname = %hostname, "agent token revoked, closing connection");
                    send_close(self.ws_sink, REVOKED_REASON).await;
                    return Step::End(SessionEnd::Revoked);
                }
                () = self.signals.shutdown.cancelled() => {
                    tracing::debug!(hostname = %hostname, "shutdown, closing agent connection");
                    send_restarting(self.ws_sink).await;
                    return Step::End(SessionEnd::Shutdown);
                }
                () = self.signals.stalled.cancelled() => {
                    tracing::warn!(
                        hostname = %hostname,
                        "agent stopped taking messages, closing its connection"
                    );
                    return Step::End(SessionEnd::Stalled);
                }
                msg = self.outbound.recv() => {
                    let Some(msg) = msg else { return Step::End(SessionEnd::Closed) };
                    let Ok(json) = serde_json::to_string(&msg) else { continue };
                    match write_frame(self.ws_sink, Message::Text(json.into())).await {
                        Ok(()) => {}
                        Err(WriteError::Failed(e)) => {
                            tracing::debug!(hostname = %hostname, error = %e, "ws write error");
                            return Step::End(SessionEnd::Broken);
                        }
                        Err(WriteError::TimedOut) => {
                            tracing::warn!(
                                hostname = %hostname,
                                "agent stopped reading its connection, closing it"
                            );
                            return Step::End(SessionEnd::WriteTimedOut);
                        }
                    }
                }
                inbound = self.ws_stream.next() => {
                    self.silence.set(tokio::time::sleep(LIVENESS_TIMEOUT));
                    match inbound {
                        Some(Ok(Message::Text(text))) => return Step::Text(text),
                        Some(Ok(Message::Close(_))) | None => return Step::End(SessionEnd::Closed),
                        Some(Err(e)) => {
                            tracing::warn!(hostname = %hostname, error = %e, "ws read error");
                            return Step::End(SessionEnd::Broken);
                        }
                        Some(Ok(Message::Ping(_) | Message::Pong(_) | Message::Binary(_))) => {}
                    }
                }
                () = self.silence.as_mut() => {
                    tracing::warn!(
                        hostname = %hostname,
                        "agent did not answer its pings, closing its connection"
                    );
                    return Step::End(SessionEnd::Silent);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use axum::extract::ws::Message;
    use futures_util::{Sink, Stream};
    use shared::protocol::ServerToAgent;
    use tokio::sync::mpsc;
    use tokio_util::sync::CancellationToken;

    use super::{
        super::connection::PING_INTERVAL, LIVENESS_TIMEOUT, Session, SessionEnd, SessionSignals,
        Step, WRITE_TIMEOUT, WriteError, write_frame,
    };

    /// The sending half of a socket whose peer stopped reading: no frame is
    /// ever taken.
    fn stuck_sink() -> impl Sink<Message, Error = std::io::Error> + Unpin {
        Box::pin(futures_util::sink::unfold((), |(), _frame: Message| {
            std::future::pending::<Result<(), std::io::Error>>()
        }))
    }

    type Taken = Arc<Mutex<Vec<Message>>>;

    /// The sending half of a healthy socket, keeping what it was sent.
    fn taking_sink() -> (impl Sink<Message, Error = std::io::Error> + Unpin, Taken) {
        let taken = Taken::default();
        let sink = Box::pin(futures_util::sink::unfold(
            Arc::clone(&taken),
            |taken: Taken, frame: Message| async move {
                taken.lock().unwrap().push(frame);
                Ok::<_, std::io::Error>(taken)
            },
        ));
        (sink, taken)
    }

    /// The receiving half of a socket that sends `frames` and then nothing.
    fn then_silent(
        frames: Vec<Message>,
    ) -> impl Stream<Item = Result<Message, std::io::Error>> + Unpin {
        futures_util::StreamExt::chain(
            futures_util::stream::iter(frames.into_iter().map(Ok)),
            futures_util::stream::pending(),
        )
    }

    struct Tokens {
        shutdown: CancellationToken,
        revoked: CancellationToken,
        stalled: CancellationToken,
    }

    impl Tokens {
        fn new() -> Self {
            Self {
                shutdown: CancellationToken::new(),
                revoked: CancellationToken::new(),
                stalled: CancellationToken::new(),
            }
        }

        fn signals(&self) -> SessionSignals<'_> {
            SessionSignals {
                shutdown: &self.shutdown,
                revoked: &self.revoked,
                stalled: &self.stalled,
            }
        }
    }

    /// Runs a session over `sink` and `stream` and returns how it ended, what
    /// the agent sent, and how long that took.
    async fn session<Si>(
        mut sink: Si,
        stream: Vec<Message>,
        outbound: &mut mpsc::Receiver<ServerToAgent>,
        tokens: &Tokens,
    ) -> (SessionEnd, Vec<String>, std::time::Duration)
    where
        Si: Sink<Message, Error = std::io::Error> + Unpin,
    {
        let mut stream = then_silent(stream);
        let mut received = Vec::new();
        let started = tokio::time::Instant::now();
        let mut session = Session::new(
            &mut sink,
            &mut stream,
            outbound,
            tokens.signals(),
            "test-host",
        );
        let end = loop {
            match session.next().await {
                Step::Text(text) => received.push(text.to_string()),
                Step::End(end) => break end,
            }
        };
        (end, received, started.elapsed())
    }

    #[test]
    fn an_agent_is_given_three_pings_to_answer() {
        assert_eq!(LIVENESS_TIMEOUT, PING_INTERVAL.saturating_mul(3));
    }

    #[tokio::test(start_paused = true)]
    async fn a_frame_the_agent_never_takes_times_out() {
        let sent = write_frame(&mut stuck_sink(), Message::Text("ping".into())).await;

        assert!(matches!(sent, Err(WriteError::TimedOut)));
    }

    /// A peer with a zero receive window: the server's next message to it
    /// cannot go out, and the session ends once the write times out.
    #[tokio::test(start_paused = true)]
    async fn a_session_whose_agent_stops_reading_ends_after_the_write_timeout() {
        let (tx, mut rx) = mpsc::channel(4);
        tx.send(ServerToAgent::Ping).await.unwrap();
        let tokens = Tokens::new();

        let (end, _, took) = session(stuck_sink(), Vec::new(), &mut rx, &tokens).await;

        assert_eq!(end, SessionEnd::WriteTimedOut);
        assert_eq!(took, WRITE_TIMEOUT);
    }

    /// An agent that stays connected but never answers is disconnected after
    /// the liveness timeout; every frame it sends restarts that clock.
    #[tokio::test(start_paused = true)]
    async fn a_session_whose_agent_goes_silent_ends_after_the_liveness_timeout() {
        let (_tx, mut rx) = mpsc::channel(4);
        let tokens = Tokens::new();
        let (sink, _) = taking_sink();

        let (end, received, took) = session(
            sink,
            vec![
                Message::Text("pong".into()),
                Message::Pong(Vec::new().into()),
            ],
            &mut rx,
            &tokens,
        )
        .await;

        assert_eq!(end, SessionEnd::Silent);
        assert_eq!(received, ["pong"]);
        assert_eq!(took, LIVENESS_TIMEOUT);
    }

    /// A healthy agent's messages go out as they come, and the session runs
    /// until the agent closes it.
    #[tokio::test(start_paused = true)]
    async fn a_healthy_session_relays_messages_until_the_agent_closes_it() {
        let (tx, mut rx) = mpsc::channel(4);
        tx.send(ServerToAgent::Ping).await.unwrap();
        let tokens = Tokens::new();
        let (sink, taken) = taking_sink();

        let (end, received, _) = session(
            sink,
            vec![Message::Text("pong".into()), Message::Close(None)],
            &mut rx,
            &tokens,
        )
        .await;

        assert_eq!(end, SessionEnd::Closed);
        assert_eq!(received, ["pong"]);
        assert_eq!(
            *taken.lock().unwrap(),
            [Message::Text(
                serde_json::to_string(&ServerToAgent::Ping).unwrap().into()
            )]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_session_ends_once_its_agent_is_given_up_as_stalled() {
        let (_tx, mut rx) = mpsc::channel(4);
        let tokens = Tokens::new();
        tokens.stalled.cancel();
        let (sink, _) = taking_sink();

        let (end, _, took) = session(sink, Vec::new(), &mut rx, &tokens).await;

        assert_eq!(end, SessionEnd::Stalled);
        assert_eq!(took, std::time::Duration::ZERO);
    }

    /// Shutting down closes the agent's connection with a close frame that
    /// says the server restarts, so the agent reconnects at once instead of
    /// finding a connection that just stopped.
    #[tokio::test]
    async fn a_shutdown_closes_the_connection_for_a_restart() {
        let (_tx, mut rx) = mpsc::channel::<ServerToAgent>(4);
        let tokens = Tokens::new();
        tokens.shutdown.cancel();
        let (sink, taken) = taking_sink();

        let (end, _, _) = session(sink, Vec::new(), &mut rx, &tokens).await;

        assert_eq!(end, SessionEnd::Shutdown);
        let taken = taken.lock().unwrap();
        assert!(
            matches!(taken.as_slice(), [Message::Close(Some(frame))] if frame.code == 1012),
            "expected one close frame for a restart, got {taken:?}"
        );
    }

    /// A session nobody can send to any more has nothing left to do.
    #[tokio::test(start_paused = true)]
    async fn a_session_ends_once_every_sender_is_gone() {
        let (tx, mut rx) = mpsc::channel::<ServerToAgent>(4);
        drop(tx);
        let tokens = Tokens::new();
        let (sink, _) = taking_sink();

        let (end, _, _) = session(sink, Vec::new(), &mut rx, &tokens).await;

        assert_eq!(end, SessionEnd::Closed);
    }
}
