// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The connection after its Hello, driven over fake sockets on a paused
//! clock: what happens to a message whose send fails, and how a dead link is
//! noticed.

use std::time::Duration;

use futures_util::{Sink, Stream, sink, stream};
use shared::{
    agent_channel::ws::WsChannelError, protocol::AgentToServer, time::Timestamp, types::RepoId,
};
use tokio::{sync::mpsc, time::Instant};
use tokio_tungstenite::tungstenite::Message;

use super::{
    ChannelFailure, SERVER_SILENCE_LIMIT, WRITE_TIMEOUT, WsError, is_fatal, outbox::Outbox,
    run_session,
};
use crate::{executor::make_failed_report, running::RunningBackups};

/// A socket that takes every frame and hands it to `frames`.
fn delivering(
    frames: mpsc::UnboundedSender<Message>,
) -> impl Sink<Message, Error = ChannelFailure> + Unpin {
    Box::pin(sink::unfold(frames, |frames, frame| async move {
        frames.send(frame).expect("the test reads the frames");
        Ok::<_, ChannelFailure>(frames)
    }))
}

/// A socket whose every write fails, as on a connection that just dropped.
fn failing() -> impl Sink<Message, Error = ChannelFailure> + Unpin {
    Box::pin(sink::unfold((), |(), _frame| async {
        Err::<(), ChannelFailure>(WsChannelError::Closed)
    }))
}

/// A socket whose writes never complete, as when the server stops reading.
fn stalled() -> impl Sink<Message, Error = ChannelFailure> + Unpin {
    Box::pin(sink::unfold((), |(), _frame| {
        std::future::pending::<Result<(), ChannelFailure>>()
    }))
}

/// What the server sends, fed in by the test through the returned sender.
fn inbound() -> (
    mpsc::UnboundedSender<Result<Message, ChannelFailure>>,
    impl Stream<Item = Result<Message, ChannelFailure>> + Unpin,
) {
    let (tx, mut rx) = mpsc::unbounded_channel();
    (tx, stream::poll_fn(move |cx| rx.poll_recv(cx)))
}

fn completed(run_id: &str) -> AgentToServer {
    AgentToServer::BackupCompleted {
        report: make_failed_report(
            RepoId(1),
            None,
            Timestamp::now(),
            "failed".to_owned(),
            Some(run_id.to_owned()),
            None,
        ),
        warning_kind: shared::types::BackupWarningKind::General,
    }
}

fn server_ping() -> Message {
    Message::Text(
        serde_json::to_string(&shared::protocol::ServerToAgent::Ping)
            .unwrap()
            .into(),
    )
}

/// The `type` of an agent frame, and the run id of a completion.
fn described(frame: &Message) -> (String, Option<String>) {
    let value: serde_json::Value = serde_json::from_str(frame.to_text().unwrap()).unwrap();
    let kind = value.pointer("/type").and_then(serde_json::Value::as_str);
    let run_id = value
        .pointer("/payload/report/run_id")
        .and_then(serde_json::Value::as_str);
    (kind.unwrap().to_owned(), run_id.map(str::to_owned))
}

/// A backup that finished as the connection dropped: its result is not lost
/// with the failed send but goes out first on the next connection, ahead of
/// what was queued after it, and the run stays named in the Hello until
/// then.
#[tokio::test(start_paused = true)]
async fn a_result_whose_send_failed_is_sent_first_on_the_next_connection() {
    let (exec_cmd_tx, _exec_cmd_rx) = mpsc::channel(1);
    let running = RunningBackups::default();
    running.hold("run-a".to_owned()).await_delivery();
    let (outbound_tx, outbound_rx) = mpsc::channel(2);
    let mut outbox = Outbox::new(outbound_rx);
    outbound_tx.send(completed("run-a")).await.unwrap();
    outbound_tx
        .send(AgentToServer::BackupCancelled { repo_id: RepoId(2) })
        .await
        .unwrap();

    let (_server, mut stream) = inbound();
    let ended = run_session(
        &mut failing(),
        &mut stream,
        &mut outbox,
        &exec_cmd_tx,
        &running,
    )
    .await;
    assert!(matches!(ended, Err(WsError::Send(_))), "{ended:?}");
    assert_eq!(running.snapshot(), ["run-a"]);

    let (frames_tx, mut frames) = mpsc::unbounded_channel();
    let (server, mut stream) = inbound();
    let mut socket = delivering(frames_tx);
    let session = run_session(
        &mut socket,
        &mut stream,
        &mut outbox,
        &exec_cmd_tx,
        &running,
    );
    let server = async {
        let first = frames.recv().await.unwrap();
        let second = frames.recv().await.unwrap();
        drop(server);
        [described(&first), described(&second)]
    };
    let (ended, sent) = tokio::join!(session, server);

    assert!(ended.is_ok(), "{ended:?}");
    assert_eq!(
        sent,
        [
            ("BackupCompleted".to_owned(), Some("run-a".to_owned())),
            ("BackupCancelled".to_owned(), None),
        ]
    );
    assert_eq!(running.snapshot(), Vec::<String>::new());
}

/// The server pings every 30 seconds. While it does the connection stays
/// up; once it falls silent, a link that died without closing is given up
/// three missed pings later, and the agent reconnects.
#[tokio::test(start_paused = true)]
async fn a_silent_server_is_given_up_after_three_missed_pings() {
    let (exec_cmd_tx, _exec_cmd_rx) = mpsc::channel(1);
    let (_outbound_tx, outbound_rx) = mpsc::channel(1);
    let mut outbox = Outbox::new(outbound_rx);
    let (frames_tx, _frames) = mpsc::unbounded_channel();
    let (server, mut stream) = inbound();

    let mut socket = delivering(frames_tx);
    let running = RunningBackups::default();
    let started = Instant::now();
    let session = run_session(
        &mut socket,
        &mut stream,
        &mut outbox,
        &exec_cmd_tx,
        &running,
    );
    let pings = async {
        for _ in 0..5 {
            tokio::time::sleep(Duration::from_secs(30)).await;
            server.send(Ok(server_ping())).unwrap();
        }
    };
    let (ended, ()) = tokio::join!(session, pings);

    assert!(matches!(ended, Err(WsError::ServerSilent)), "{ended:?}");
    let last_ping = Duration::from_secs(150);
    assert_eq!(
        started.elapsed().checked_sub(last_ping),
        Some(SERVER_SILENCE_LIMIT)
    );
    let err = ended.unwrap_err();
    assert!(!is_fatal(&err));
    assert_eq!(err.to_string(), "the server sent nothing for 90s");
}

/// A server that stops reading blocks the agent's writes: the frame is given
/// up after the write timeout, the connection with it, and the message stays
/// for the next connection.
#[tokio::test(start_paused = true)]
async fn a_frame_that_does_not_go_out_ends_the_connection_and_is_kept() {
    let (exec_cmd_tx, _exec_cmd_rx) = mpsc::channel(1);
    let (outbound_tx, outbound_rx) = mpsc::channel(1);
    let mut outbox = Outbox::new(outbound_rx);
    outbound_tx.send(completed("run-b")).await.unwrap();
    let (_server, mut stream) = inbound();

    let started = Instant::now();
    let ended = run_session(
        &mut stalled(),
        &mut stream,
        &mut outbox,
        &exec_cmd_tx,
        &RunningBackups::default(),
    )
    .await;

    assert!(matches!(ended, Err(WsError::WriteTimedOut)), "{ended:?}");
    assert_eq!(started.elapsed(), WRITE_TIMEOUT);
    let err = ended.unwrap_err();
    assert!(!is_fatal(&err));
    assert_eq!(err.to_string(), "a frame did not go out within 30s");
    let kept = outbox.next().await.map(|msg| {
        let frame = Message::Text(serde_json::to_string(msg).unwrap().into());
        described(&frame)
    });
    assert_eq!(
        kept,
        Some(("BackupCompleted".to_owned(), Some("run-b".to_owned())))
    );
}

/// A reply to something the server sent is given up after the write timeout
/// too: while it waits, nothing checks whether the server went silent.
#[tokio::test(start_paused = true)]
async fn a_reply_that_does_not_go_out_ends_the_connection() {
    for asked in [
        r#"{"type":"Ping"}"#,
        r#"{"type":"SomeFutureRequest","payload":{"request_id":"req-1"}}"#,
    ] {
        let (exec_cmd_tx, _exec_cmd_rx) = mpsc::channel(1);
        let (_outbound_tx, outbound_rx) = mpsc::channel(1);
        let (server, mut stream) = inbound();
        server.send(Ok(Message::Text(asked.into()))).unwrap();

        let started = Instant::now();
        let ended = run_session(
            &mut stalled(),
            &mut stream,
            &mut Outbox::new(outbound_rx),
            &exec_cmd_tx,
            &RunningBackups::default(),
        )
        .await;

        assert!(matches!(ended, Err(WsError::WriteTimedOut)), "{asked}");
        assert_eq!(started.elapsed(), WRITE_TIMEOUT, "{asked}");
    }
}

/// A WebSocket ping is answered with a pong carrying the same payload.
#[tokio::test(start_paused = true)]
async fn a_websocket_ping_is_answered_with_its_payload() {
    let (exec_cmd_tx, _exec_cmd_rx) = mpsc::channel(1);
    let (_outbound_tx, outbound_rx) = mpsc::channel(1);
    let (frames_tx, mut frames) = mpsc::unbounded_channel();
    let (server, mut stream) = inbound();
    server
        .send(Ok(Message::Ping(b"still there".to_vec().into())))
        .unwrap();
    drop(server);

    let ended = run_session(
        &mut delivering(frames_tx),
        &mut stream,
        &mut Outbox::new(outbound_rx),
        &exec_cmd_tx,
        &RunningBackups::default(),
    )
    .await;

    assert!(ended.is_ok(), "{ended:?}");
    assert_eq!(
        frames.try_recv().ok(),
        Some(Message::Pong(b"still there".to_vec().into()))
    );
}
