// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use axum::extract::ws::Message;
use shared::{
    agent_channel::{ChannelError, ws::WsChannelError},
    snapshot::FsSnapshotKind,
};
use sqlx::PgPool;

use super::{FirstMessage, HELLO_TIMEOUT_REASON, UNREADABLE_HELLO_REASON, read_first_message};
use crate::{
    api::audit_trail::ClientIp,
    ws::handler::{
        connection::serve_agent,
        tests::{TRY_AGAIN_LATER, build_test_state, close_code, close_reason, recording_sink},
    },
};

/// The close code agents stop on.
const REFUSED: u16 = 4001;

/// The close reason and code a connection whose first read fails with
/// `error` ends with.
async fn close_after(error: WsChannelError<std::io::Error>) -> (Option<String>, Option<u16>) {
    let pool = PgPool::connect_lazy("postgres://localhost/never-connected").unwrap();
    let (sink, sent) = recording_sink();

    Box::pin(serve_agent(
        ClientIp::default(),
        sink,
        futures_util::stream::iter([Err::<Message, _>(error)]),
        build_test_state(pool),
    ))
    .await;

    (close_reason(&sent), close_code(&sent))
}

/// A connection that opens the channel and then says nothing is closed
/// once [`HELLO_TIMEOUT`](crate::ws::pre_auth::HELLO_TIMEOUT) has passed,
/// with a code the agent retries after, instead of being held open.
#[tokio::test(start_paused = true)]
async fn a_connection_that_sends_no_hello_in_time_is_closed() {
    let pool = PgPool::connect_lazy("postgres://localhost/never-connected").unwrap();
    let state = build_test_state(pool);
    let (sink, sent) = recording_sink();
    let started = tokio::time::Instant::now();

    Box::pin(serve_agent(
        ClientIp::default(),
        sink,
        futures_util::stream::pending::<Result<Message, std::io::Error>>(),
        state,
    ))
    .await;

    assert_eq!(started.elapsed(), crate::ws::pre_auth::HELLO_TIMEOUT);
    assert_eq!(close_reason(&sent).as_deref(), Some(HELLO_TIMEOUT_REASON));
    assert_eq!(close_code(&sent), Some(TRY_AGAIN_LATER));
}

/// A first message the channel cannot read, such as one over the
/// pre-auth size limit, closes the connection with a code the agent
/// retries after, not the refusal it stops on.
#[tokio::test]
async fn an_unreadable_first_message_is_closed_for_a_retry() {
    let pool = PgPool::connect_lazy("postgres://localhost/never-connected").unwrap();
    let (sink, sent) = recording_sink();

    Box::pin(serve_agent(
        ClientIp::default(),
        sink,
        futures_util::stream::iter([Err(std::io::Error::other("message too large"))]),
        build_test_state(pool),
    ))
    .await;

    assert_eq!(
        close_reason(&sent).as_deref(),
        Some(UNREADABLE_HELLO_REASON)
    );
    assert_eq!(close_code(&sent), Some(TRY_AGAIN_LATER));
}

/// Over the encrypted channel, a first message over the pre-auth size
/// limit, or a socket that fails under it, is worth another try: the
/// agent is told to reconnect later.
#[tokio::test]
async fn an_oversized_first_message_or_a_failing_socket_is_closed_for_a_retry() {
    for error in [
        WsChannelError::Channel(ChannelError::MessageTooLarge),
        WsChannelError::Transport(std::io::Error::other("connection reset by peer")),
    ] {
        let (reason, code) = close_after(error).await;

        assert_eq!(reason.as_deref(), Some(UNREADABLE_HELLO_REASON));
        assert_eq!(code, Some(TRY_AGAIN_LATER));
    }
}

/// A first frame that fails the channel's checks - altered, replayed or
/// reordered so it does not decrypt, malformed, not UTF-8, or sent in the
/// clear - is no bad luck a retry gets past, so it is refused with the code
/// agents stop on, as any other first message that is not a `Hello`.
#[tokio::test]
async fn a_first_frame_that_fails_the_channels_checks_is_refused() {
    for error in [
        WsChannelError::Channel(ChannelError::Decrypt),
        WsChannelError::Channel(ChannelError::Malformed),
        WsChannelError::Channel(ChannelError::NonceExhausted),
        WsChannelError::Channel(ChannelError::Handshake),
        WsChannelError::Channel(ChannelError::Encrypt),
        WsChannelError::Channel(ChannelError::KeyDerivation),
        WsChannelError::Channel(ChannelError::InvalidPublicKey),
        WsChannelError::InvalidUtf8,
        WsChannelError::Unencrypted,
        WsChannelError::Closed,
    ] {
        let (reason, code) = close_after(error).await;

        assert_eq!(reason.as_deref(), Some("expected Hello message"));
        assert_eq!(code, Some(REFUSED));
    }
}

/// An agent says apart from the kinds in `snapshot_tools` that it can take
/// volume shadow copies, so that an older server can still read its `Hello`.
#[tokio::test]
async fn shadow_copies_join_the_snapshot_tools_of_a_hello() {
    for (vss, expected) in [
        (true, vec![FsSnapshotKind::Vss]),
        (false, Vec::<FsSnapshotKind>::new()),
    ] {
        let hello = format!(
            r#"{{"type":"Hello","payload":{{"hostname":"h","token":"t","agent_version":"1",
                "vss_snapshots":{vss}}}}}"#
        );
        let mut stream =
            futures_util::stream::iter([Ok::<_, std::io::Error>(Message::Text(hello.into()))]);
        let Ok(FirstMessage::Hello(hello)) = read_first_message(&mut stream).await else {
            panic!("not read as a Hello");
        };
        assert_eq!(hello.snapshot_tools, expected);
    }
}
