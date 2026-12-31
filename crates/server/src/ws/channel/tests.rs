// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use futures_util::StreamExt as _;
use shared::agent_channel::ws::initiate;
use tokio::sync::mpsc;

use super::*;
use crate::test_support::test_channel_key;

type Pipe = (
    std::pin::Pin<Box<dyn Sink<Message, Error = std::io::Error> + Send>>,
    std::pin::Pin<Box<dyn Stream<Item = Result<Message, std::io::Error>> + Send>>,
);

/// Two connected in-memory socket ends: what one sends, the other receives.
fn socket_pair() -> (Pipe, Pipe) {
    fn end(tx: mpsc::UnboundedSender<Message>, rx: mpsc::UnboundedReceiver<Message>) -> Pipe {
        let sink = futures_util::sink::unfold(tx, |tx, message: Message| async move {
            tx.send(message)
                .map_err(|_| std::io::Error::other("peer gone"))?;
            Ok::<_, std::io::Error>(tx)
        });
        let stream = futures_util::stream::unfold(rx, |mut rx| async move {
            rx.recv().await.map(|message| (Ok(message), rx))
        });
        (Box::pin(sink), Box::pin(stream))
    }
    let (a_tx, a_rx) = mpsc::unbounded_channel();
    let (b_tx, b_rx) = mpsc::unbounded_channel();
    (end(a_tx, b_rx), end(b_tx, a_rx))
}

fn close_of(message: Option<Result<Message, std::io::Error>>) -> Option<(u16, String)> {
    match message {
        Some(Ok(Message::Close(Some(frame)))) => Some((frame.code, frame.reason.to_string())),
        _ => None,
    }
}

#[tokio::test]
async fn an_agent_with_the_servers_key_gets_an_encrypted_channel() {
    let ((server_sink, server_stream), (mut agent_sink, mut agent_stream)) = socket_pair();
    let key = test_channel_key();
    let public = key.public_key().unwrap();

    let agent = async {
        let (sealer, opener) =
            initiate::<AxumCodec, _, _, _>(&mut agent_sink, &mut agent_stream, &public)
                .await
                .unwrap();
        let mut sink = EncryptedSink::<AxumCodec, _>::new(agent_sink, sealer);
        let mut stream = DecryptedStream::<AxumCodec, _>::new(agent_stream, opener);
        sink.send(Message::Text("hello".into())).await.unwrap();
        stream.next().await.unwrap().unwrap()
    };
    let server = async {
        let (mut sink, mut stream) = establish(server_sink, server_stream, &key.into(), "test")
            .await
            .unwrap();
        let hello = stream.next().await.unwrap().unwrap();
        sink.send(Message::Text("welcome".into())).await.unwrap();
        hello
    };

    let (reply, hello) = tokio::join!(agent, server);
    assert_eq!(hello, Message::Text("hello".into()));
    assert_eq!(reply, Message::Text("welcome".into()));
}

#[tokio::test]
async fn an_agent_from_before_the_encrypted_channel_is_told_to_update() {
    let ((server_sink, server_stream), (mut agent_sink, mut agent_stream)) = socket_pair();
    agent_sink
        .send(Message::Text(r#"{"type":"Hello","payload":{}}"#.into()))
        .await
        .unwrap();

    let (channel, logs) = crate::test_support::formatted_logs_while(establish(
        server_sink,
        server_stream,
        &test_channel_key().into(),
        "old-agent",
    ))
    .await;

    assert!(channel.is_none());
    assert_eq!(
        close_of(agent_stream.next().await),
        Some((CLOSE_CODE_REFUSED, UNENCRYPTED_REASON.to_owned()))
    );
    assert!(logs.contains("needs updating"), "{logs}");
}

#[tokio::test]
async fn a_refusal_to_an_agent_already_gone_is_only_logged() {
    let ((server_sink, server_stream), (mut agent_sink, agent_stream)) = socket_pair();
    agent_sink
        .send(Message::Text(r#"{"type":"Hello","payload":{}}"#.into()))
        .await
        .unwrap();
    drop(agent_stream);

    let (channel, logs) = crate::test_support::formatted_logs_while(establish(
        server_sink,
        server_stream,
        &test_channel_key().into(),
        "gone-agent",
    ))
    .await;

    assert!(channel.is_none());
    assert!(logs.contains("ws send failed"), "{logs}");
}

#[tokio::test]
async fn an_agent_pinned_to_another_key_is_refused() {
    let ((server_sink, server_stream), (mut agent_sink, mut agent_stream)) = socket_pair();
    let other = shared::agent_channel::ChannelPrivateKey::derive(b"another server")
        .unwrap()
        .public_key()
        .unwrap();
    let (start, first) = shared::agent_channel::Initiator::start(&other).unwrap();
    agent_sink
        .send(Message::Binary(first.into()))
        .await
        .unwrap();

    let channel = establish(
        server_sink,
        server_stream,
        &test_channel_key().into(),
        "test",
    )
    .await;

    assert!(channel.is_none());
    assert_eq!(
        close_of(agent_stream.next().await),
        Some((
            CLOSE_CODE_REFUSED,
            "encrypted channel handshake failed".to_owned()
        ))
    );
    drop(start);
}

#[tokio::test(start_paused = true)]
async fn an_agent_that_never_starts_the_handshake_is_closed() {
    let ((server_sink, server_stream), (_agent_sink, mut agent_stream)) = socket_pair();

    let channel = establish(
        server_sink,
        server_stream,
        &test_channel_key().into(),
        "test",
    )
    .await;

    assert!(channel.is_none());
    assert_eq!(
        close_of(agent_stream.next().await),
        Some((
            CLOSE_CODE_REFUSED,
            "encrypted channel handshake timed out".to_owned()
        ))
    );
}

#[test]
fn control_messages_pass_through_the_codec() {
    assert!(matches!(
        AxumCodec::classify(Message::Ping(vec![1].into())),
        Frame::Control(Message::Ping(_))
    ));
    assert!(matches!(
        AxumCodec::classify(Message::Pong(vec![1].into())),
        Frame::Control(Message::Pong(_))
    ));
    assert!(matches!(
        AxumCodec::classify(Message::Close(None)),
        Frame::Close(Message::Close(None))
    ));
}

#[tokio::test]
async fn an_agent_pinned_to_the_previous_key_connects_during_a_rotation() {
    let ((server_sink, server_stream), (mut agent_sink, mut agent_stream)) = socket_pair();
    let previous = shared::agent_channel::ChannelPrivateKey::derive(b"previous server").unwrap();
    let pinned = previous.public_key().unwrap();
    let keys = shared::agent_channel::ChannelKeys::with_previous(test_channel_key(), previous);

    let agent = async {
        let (sealer, opener) =
            initiate::<AxumCodec, _, _, _>(&mut agent_sink, &mut agent_stream, &pinned)
                .await
                .unwrap();
        let mut sink = EncryptedSink::<AxumCodec, _>::new(agent_sink, sealer);
        sink.send(Message::Text("hello".into())).await.unwrap();
        DecryptedStream::<AxumCodec, _>::new(agent_stream, opener)
    };
    let server = crate::test_support::formatted_logs_while(async {
        let (_sink, mut stream) = establish(server_sink, server_stream, &keys, "rotating-agent")
            .await
            .unwrap();
        stream.next().await.unwrap().unwrap()
    });

    let (_agent_stream, (hello, logs)) = tokio::join!(agent, server);
    assert_eq!(hello, Message::Text("hello".into()));
    assert!(logs.contains("ASSIMILATE_PREVIOUS_SECRET_KEY"), "{logs}");
    assert!(logs.contains("rotating-agent"), "{logs}");
}

#[tokio::test]
async fn an_agent_on_the_current_key_is_not_warned_about_during_a_rotation() {
    let ((server_sink, server_stream), (mut agent_sink, mut agent_stream)) = socket_pair();
    let keys = shared::agent_channel::ChannelKeys::with_previous(
        test_channel_key(),
        shared::agent_channel::ChannelPrivateKey::derive(b"previous server").unwrap(),
    );
    let pinned = test_channel_key().public_key().unwrap();

    let agent = initiate::<AxumCodec, _, _, _>(&mut agent_sink, &mut agent_stream, &pinned);
    let server = crate::test_support::formatted_logs_while(establish(
        server_sink,
        server_stream,
        &keys,
        "current-agent",
    ));

    let (agent, (channel, logs)) = tokio::join!(agent, server);
    assert!(agent.is_ok());
    assert!(channel.is_some());
    assert!(!logs.contains("ASSIMILATE_PREVIOUS_SECRET_KEY"), "{logs}");
}

/// Both ends of a channel `establish` set up: the agent's sending half and
/// the server's receiving half.
async fn established() -> (
    EncryptedSink<AxumCodec, impl Sink<Message, Error = std::io::Error> + Unpin>,
    DecryptedStream<AxumCodec, impl Stream<Item = Result<Message, std::io::Error>> + Unpin>,
) {
    let ((server_sink, server_stream), (mut agent_sink, mut agent_stream)) = socket_pair();
    let key = test_channel_key();
    let public = key.public_key().unwrap();
    let keys = key.into();
    let (agent, server) = tokio::join!(
        initiate::<AxumCodec, _, _, _>(&mut agent_sink, &mut agent_stream, &public),
        establish(server_sink, server_stream, &keys, "test"),
    );
    let (sealer, _) = agent.unwrap();
    let (_, server_stream) = server.unwrap();
    (EncryptedSink::new(agent_sink, sealer), server_stream)
}

/// An unauthenticated peer's first message cannot be larger than a small
/// one: the channel ends instead of buffering it.
#[tokio::test]
async fn a_first_message_over_the_pre_auth_limit_ends_the_channel() {
    let (mut agent, mut server) = established().await;
    let oversized = "x".repeat(PRE_AUTH_MESSAGE_LIMIT.get().saturating_add(1));

    agent.send(Message::Text(oversized.into())).await.unwrap();

    assert!(matches!(
        server.next().await,
        Some(Err(WsChannelError::Channel(
            shared::agent_channel::ChannelError::MessageTooLarge
        )))
    ));
    assert!(server.next().await.is_none());
}

/// Only the first message is held to the pre-auth limit.
#[tokio::test]
async fn messages_after_the_first_may_be_larger() {
    let (mut agent, mut server) = established().await;
    let small = "x".repeat(PRE_AUTH_MESSAGE_LIMIT.get());
    let large = "y".repeat(PRE_AUTH_MESSAGE_LIMIT.get().saturating_mul(4));

    agent
        .send(Message::Text(small.clone().into()))
        .await
        .unwrap();
    agent
        .send(Message::Text(large.clone().into()))
        .await
        .unwrap();

    assert_eq!(
        server.next().await.unwrap().unwrap(),
        Message::Text(small.into())
    );
    assert_eq!(
        server.next().await.unwrap().unwrap(),
        Message::Text(large.into())
    );
}

/// Sends one message larger than the channel's largest to the WebSocket at
/// `url` and checks that the server ends the connection without having read
/// it: had it, a plain text message would have been told to update the agent.
pub(crate) async fn assert_frames_are_limited(url: &str) {
    use futures_util::{SinkExt as _, StreamExt as _};
    use tokio_tungstenite::tungstenite::Message as WsMessage;

    let (mut ws, _) = tokio_tungstenite::connect_async(url)
        .await
        .expect("connect");
    ws.send(WsMessage::Text("x".repeat(MAX_FRAME_LEN + 1).into()))
        .await
        .expect("send");
    let frames: Vec<WsMessage> = tokio::time::timeout(
        Duration::from_secs(10),
        ws.filter_map(|m| async { m.ok() }).collect(),
    )
    .await
    .expect("the server ends the connection");

    assert!(
        !frames.iter().any(|frame| matches!(
            frame,
            WsMessage::Close(Some(close)) if close.reason.as_str() == UNENCRYPTED_REASON
        )),
        "{frames:?}"
    );
}
