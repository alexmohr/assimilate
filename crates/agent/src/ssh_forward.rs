// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! SSH agent forwarding for borg's `ssh`: a local endpoint `SSH_AUTH_SOCK`
//! points at, whose connections are relayed to the server over a WebSocket
//! encrypted like the agent's main connection.
//! On Unix that is a socket in a private temporary directory; on Windows,
//! where OpenSSH reads `SSH_AUTH_SOCK` as a named pipe, a pipe with a random
//! name that only the agent's own user (and administrators) can open.

use std::{
    path::PathBuf,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

use futures_util::{SinkExt, StreamExt};
use shared::{
    agent_channel::{
        ChannelPublicKey,
        ws::{DecryptedStream, EncryptedSink, TungsteniteCodec, initiate},
    },
    ssh::{RelayFrame, drain_frames_to_writer},
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    task::AbortHandle,
};
use tokio_tungstenite::tungstenite::Message;
use tracing::{error, warn};

use crate::ServerEndpoint;

pub struct SshForwardSocket {
    pub socket_path: PathBuf,
    #[cfg(unix)]
    _socket_dir: tempfile::TempDir,
    /// The pipe's first instance, created up front so the name is claimed
    /// before anyone is told about it; [`run_ssh_forward`] starts serving it.
    #[cfg(windows)]
    first_instance: std::sync::Mutex<Option<tokio::net::windows::named_pipe::NamedPipeServer>>,
    /// The task accepting connections, stopped with the socket so a finished
    /// operation leaves no endpoint behind.
    accept_task: OnceLock<AbortHandle>,
    /// The relay connections this socket's clients lost while they still
    /// needed them.
    losses: RelayLosses,
}

/// How many relay connections went away while ssh still needed them: the
/// relay could not be reached, or closed before ssh was done with it.
///
/// ssh then cannot borrow the server's key, so its login fails with
/// `Permission denied (publickey)`: a count that went up while a borg
/// command ran tells that failure apart from a key the repository host
/// really refused.
#[derive(Debug, Clone, Default)]
pub struct RelayLosses(Arc<AtomicU64>);

impl RelayLosses {
    /// How many relay connections were lost so far.
    #[must_use]
    pub fn count(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }

    fn record(&self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

impl Drop for SshForwardSocket {
    fn drop(&mut self) {
        if let Some(task) = self.accept_task.get() {
            task.abort();
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SshForwardError {
    #[cfg(unix)]
    #[error("failed to create socket directory: {0}")]
    TempDir(std::io::Error),
    #[error("failed to bind the forwarding socket: {0}")]
    Bind(std::io::Error),
    #[error("failed to build relay url: {0}")]
    Url(String),
}

impl SshForwardSocket {
    #[cfg(unix)]
    pub fn create() -> Result<Self, SshForwardError> {
        let socket_dir = tempfile::TempDir::new().map_err(SshForwardError::TempDir)?;
        let socket_path = socket_dir.path().join("agent.sock");
        Ok(Self {
            socket_path,
            _socket_dir: socket_dir,
            accept_task: OnceLock::new(),
            losses: RelayLosses::default(),
        })
    }

    #[cfg(windows)]
    pub fn create() -> Result<Self, SshForwardError> {
        let name = format!(
            r"\\.\pipe\assimilate-ssh-agent-{}",
            uuid::Uuid::new_v4().simple()
        );
        let first = pipe_instance(&name, true).map_err(SshForwardError::Bind)?;
        Ok(Self {
            socket_path: PathBuf::from(name),
            first_instance: std::sync::Mutex::new(Some(first)),
            accept_task: OnceLock::new(),
            losses: RelayLosses::default(),
        })
    }

    /// The relay connections this socket's clients lost, counted as they go.
    #[must_use]
    pub fn losses(&self) -> RelayLosses {
        self.losses.clone()
    }
}

/// Where each forwarded connection is relayed to, and how to secure it.
#[derive(Clone)]
struct Relay {
    url: String,
    token: String,
    key: ChannelPublicKey,
    losses: RelayLosses,
}

pub async fn run_ssh_forward(
    socket: &SshForwardSocket,
    server: &ServerEndpoint,
    hostname: &str,
) -> Result<(), SshForwardError> {
    let relay = Relay {
        url: build_relay_url(&server.url, hostname)?,
        token: server.token.clone(),
        key: server.key,
        losses: socket.losses(),
    };
    let task = listen(socket, relay)?;
    // `create` hands out a fresh socket each time, so this is its only task.
    let _ = socket.accept_task.set(task.abort_handle());
    Ok(())
}

#[cfg(unix)]
fn listen(
    socket: &SshForwardSocket,
    relay: Relay,
) -> Result<tokio::task::JoinHandle<()>, SshForwardError> {
    let listener =
        tokio::net::UnixListener::bind(&socket.socket_path).map_err(SshForwardError::Bind)?;
    Ok(tokio::spawn(accept_loop(listener, relay)))
}

#[cfg(windows)]
fn listen(
    socket: &SshForwardSocket,
    relay: Relay,
) -> Result<tokio::task::JoinHandle<()>, SshForwardError> {
    let name = socket.socket_path.to_string_lossy().into_owned();
    let first = socket
        .first_instance
        .lock()
        .ok()
        .and_then(|mut first| first.take())
        .ok_or_else(|| {
            SshForwardError::Bind(std::io::Error::other("the pipe is already being served"))
        })?;
    Ok(tokio::spawn(accept_pipe_loop(first, name, relay)))
}

/// One instance of the forwarding pipe. The first claims the name, so an
/// existing pipe of that name makes setup fail instead of being joined.
#[cfg(windows)]
fn pipe_instance(
    name: &str,
    first: bool,
) -> std::io::Result<tokio::net::windows::named_pipe::NamedPipeServer> {
    let mut options = tokio::net::windows::named_pipe::ServerOptions::new();
    options
        .first_pipe_instance(first)
        .reject_remote_clients(true);
    shared::windows_acl::create_private_pipe(
        &options,
        name,
        shared::windows_acl::Access::SystemAdministratorsAndOwner,
    )
}

pub fn build_relay_url(server_url: &str, hostname: &str) -> Result<String, SshForwardError> {
    let base = server_url
        .trim_end_matches('/')
        .trim_end_matches("/ws/agent");
    if base.is_empty() {
        return Err(SshForwardError::Url(format!(
            "cannot derive relay url from '{server_url}'"
        )));
    }
    Ok(format!("{base}/ws/ssh-agent/{hostname}"))
}

#[cfg(unix)]
async fn accept_loop(listener: tokio::net::UnixListener, relay: Relay) {
    loop {
        match listener.accept().await {
            Ok((stream, _)) => {
                tokio::spawn(relay_connection(stream, relay.clone()));
            }
            Err(e) => {
                warn!(error = %e, "ssh forward: unix accept error");
                break;
            }
        }
    }
}

/// How often, and how far apart, creating the next pipe instance is tried
/// in one round: a shortage of handles can pass in a moment.
#[cfg(windows)]
const NEXT_PIPE_ATTEMPTS: u32 = 5;
#[cfg(windows)]
const NEXT_PIPE_DELAY: std::time::Duration = std::time::Duration::from_millis(200);
/// How long to wait before another round of [`NEXT_PIPE_ATTEMPTS`] once one
/// has failed.
#[cfg(windows)]
const NEXT_PIPE_BACKOFF: std::time::Duration = std::time::Duration::from_secs(5);

/// Runs `attempt` up to `attempts` times, `delay` apart, until it succeeds,
/// returning its last error if it never does.
#[cfg(any(windows, test))]
async fn retrying<T>(
    attempts: u32,
    delay: std::time::Duration,
    mut attempt: impl FnMut() -> std::io::Result<T>,
) -> std::io::Result<T> {
    let mut left = attempts.max(1);
    loop {
        match attempt() {
            Ok(value) => return Ok(value),
            Err(e) if left <= 1 => return Err(e),
            Err(e) => {
                warn!(error = %e, "ssh forward: retrying");
                left = left.saturating_sub(1);
                tokio::time::sleep(delay).await;
            }
        }
    }
}

/// A pipe instance serves one client, so a fresh one is created as soon as
/// a client connects, before its connection is handed off. While no fresh
/// one can be created, the connected client is served anyway and creating
/// the next keeps being retried, for the later borg runs of the same job;
/// the task ends with the forward, which aborts it.
#[cfg(windows)]
async fn accept_pipe_loop(
    mut server: tokio::net::windows::named_pipe::NamedPipeServer,
    name: String,
    relay: Relay,
) {
    loop {
        if let Err(e) = server.connect().await {
            warn!(error = %e, "ssh forward: pipe accept error");
            break;
        }
        let mut connected = Some(server);
        server = loop {
            match retrying(NEXT_PIPE_ATTEMPTS, NEXT_PIPE_DELAY, || {
                pipe_instance(&name, false)
            })
            .await
            {
                Ok(next) => break next,
                Err(e) => {
                    warn!(error = %e, "ssh forward: failed to create the next pipe instance");
                    if let Some(connected) = connected.take() {
                        tokio::spawn(relay_connection(connected, relay.clone()));
                    }
                    tokio::time::sleep(NEXT_PIPE_BACKOFF).await;
                }
            }
        };
        if let Some(connected) = connected {
            tokio::spawn(relay_connection(connected, relay.clone()));
        }
    }
}

/// How a relayed connection ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RelayEnd {
    /// ssh hung up first: it had what it needed from the key.
    Finished,
    /// The relay went away, or could not be reached, while ssh still
    /// needed it.
    Lost,
}

async fn relay_connection<S>(local_stream: S, relay: Relay)
where
    S: AsyncRead + AsyncWrite + Send + 'static,
{
    if open_and_relay(local_stream, &relay).await == RelayEnd::Lost {
        relay.losses.record();
    }
}

async fn open_and_relay<S>(local_stream: S, relay: &Relay) -> RelayEnd
where
    S: AsyncRead + AsyncWrite + Send + 'static,
{
    let ws_stream = match tokio_tungstenite::connect_async(&relay.url).await {
        Ok((ws, _)) => ws,
        Err(e) => {
            error!(error = %e, "ssh forward: failed to connect to relay");
            return RelayEnd::Lost;
        }
    };

    let (mut ws_sink, mut ws_stream) = ws_stream.split();
    let (sealer, opener) = match initiate::<TungsteniteCodec, _, _, _>(
        &mut ws_sink,
        &mut ws_stream,
        &relay.key,
    )
    .await
    {
        Ok(channel) => channel,
        Err(e) => {
            error!(error = %e, "ssh forward: encrypted channel handshake with the relay failed");
            return RelayEnd::Lost;
        }
    };
    relay_over(
        EncryptedSink::<TungsteniteCodec, _>::new(ws_sink, sealer),
        DecryptedStream::<TungsteniteCodec, _>::new(ws_stream, opener),
        local_stream,
        relay.token.clone(),
    )
    .await
}

/// Relays between `local_stream` and a relay connection already open and
/// encrypted, as `ws_sink` and `ws_stream`, after sending `token` as its
/// first message.
///
/// Once ssh hangs up the relay is closed too, so the server ends its side
/// instead of keeping it open until a restart cuts it. Once the relay goes
/// away the local side is shut down, so ssh reads the end at once instead
/// of waiting for a reply that cannot come.
async fn relay_over<S, W, R, E>(
    mut ws_sink: W,
    ws_stream: R,
    local_stream: S,
    token: String,
) -> RelayEnd
where
    S: AsyncRead + AsyncWrite + Send + 'static,
    W: futures_util::Sink<Message> + Unpin,
    R: futures_util::Stream<Item = Result<Message, E>> + Unpin,
    E: std::fmt::Display,
{
    let (mut local_read, mut local_write) = tokio::io::split(local_stream);

    if ws_sink.send(Message::Text(token.into())).await.is_err() {
        error!("ssh forward: failed to send auth token");
        return RelayEnd::Lost;
    }

    let local_closed = AtomicBool::new(false);

    let local_to_ws = async {
        let mut buf = vec![0u8; 4096];
        loop {
            let n = match local_read.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            // `read` never reports more than the buffer holds.
            let data = buf.get(..n).unwrap_or_default();
            if ws_sink
                .send(Message::Binary(data.to_vec().into()))
                .await
                .is_err()
            {
                return RelayEnd::Lost;
            }
        }
        local_closed.store(true, Ordering::SeqCst);
        let _ = ws_sink.close().await;
        RelayEnd::Finished
    };

    let ws_to_local = async {
        drain_frames_to_writer(
            ws_stream.map(|msg| match msg {
                Ok(Message::Binary(data)) => RelayFrame::Data(data),
                Ok(Message::Close(_)) => RelayFrame::Stop,
                Ok(Message::Text(_) | Message::Ping(_) | Message::Pong(_) | Message::Frame(_)) => {
                    RelayFrame::Skip
                }
                Err(e) => {
                    warn!(error = %e, "ssh forward: ws read error");
                    RelayFrame::Stop
                }
            }),
            &mut local_write,
        )
        .await;
        let end = if local_closed.load(Ordering::SeqCst) {
            RelayEnd::Finished
        } else {
            warn!("ssh forward: the relay closed while ssh still needed it");
            RelayEnd::Lost
        };
        // Dropping one half of the split stream leaves it open.
        let _ = local_write.shutdown().await;
        end
    };

    match tokio::join!(local_to_ws, ws_to_local) {
        (RelayEnd::Finished, RelayEnd::Finished) => RelayEnd::Finished,
        (RelayEnd::Lost, _) | (_, RelayEnd::Lost) => RelayEnd::Lost,
    }
}

#[cfg(test)]
#[allow(
    clippy::disallowed_methods,
    reason = "tests use std::fs for simple synchronous setup/assertions"
)]
mod tests {
    use super::*;

    fn relay(url: String) -> Relay {
        Relay {
            url,
            token: "secret".to_owned(),
            key: crate::endpoint::test_support::server_key()
                .public_key()
                .unwrap(),
            losses: RelayLosses::default(),
        }
    }

    /// A relay server that takes one connection: it completes the encrypted
    /// handshake, reads the token and a frame, sends a text message the
    /// agent must skip, echoes the frame and closes. Returns its URL and,
    /// once done, the token and frame it got.
    async fn echo_relay() -> (String, tokio::task::JoinHandle<(Message, Message)>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (mut sink, mut stream) = crate::ws::tests::accept_encrypted(&listener).await;
            let token = stream.next().await.unwrap().unwrap();
            let frame = stream.next().await.unwrap().unwrap();
            sink.send(Message::Text("ignored".into())).await.unwrap();
            sink.send(frame.clone()).await.unwrap();
            sink.close().await.unwrap();
            (token, frame)
        });
        (url, server)
    }

    #[tokio::test]
    async fn a_connection_is_relayed_to_the_server_and_back() {
        let (url, server) = echo_relay().await;
        let (local, mut agent) = tokio::io::duplex(64);
        let relay = tokio::spawn(relay_connection(local, relay(url)));

        agent.write_all(b"ping").await.unwrap();
        let mut reply = [0; 4];
        agent.read_exact(&mut reply).await.unwrap();
        drop(agent);
        tokio::time::timeout(std::time::Duration::from_secs(10), relay)
            .await
            .expect("the relay ends once both sides are done")
            .unwrap();

        assert_eq!(&reply, b"ping");
        let (token, frame) = server.await.unwrap();
        assert_eq!(token, Message::Text("secret".into()));
        assert_eq!(frame, Message::Binary(b"ping".to_vec().into()));
    }

    /// A relay that cannot complete the handshake for the pinned key never
    /// receives the token, and the local connection is closed.
    #[tokio::test]
    async fn a_relay_holding_another_key_never_gets_the_token() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
            let first = ws.next().await.unwrap().unwrap();
            let impostor =
                shared::agent_channel::ChannelPrivateKey::derive(b"impostor relay").unwrap();
            // The impostor answers with a handshake of its own making.
            let (_, own_first) =
                shared::agent_channel::Initiator::start(&impostor.public_key().unwrap()).unwrap();
            let (_, reply) = shared::agent_channel::respond(&impostor, &own_first).unwrap();
            ws.send(Message::Binary(reply.into())).await.unwrap();
            let rest: Vec<Message> = ws.filter_map(|m| async { m.ok() }).collect().await;
            (first.is_binary(), rest)
        });
        relay_gives_up_without_reply(url).await;
        let (first_was_binary, after) = server.await.unwrap();
        assert!(first_was_binary);
        assert!(
            after
                .iter()
                .all(|m| !matches!(m, Message::Text(_) | Message::Binary(_))),
            "{after:?}"
        );
    }

    /// Relays one local connection to `url`, expecting the relay to give up
    /// and close the local side without having written anything to it.
    async fn relay_gives_up_without_reply(url: String) {
        let (local, mut agent) = tokio::io::duplex(64);

        tokio::time::timeout(
            std::time::Duration::from_secs(10),
            relay_connection(local, relay(url)),
        )
        .await
        .expect("the relay gives up");

        let mut rest = Vec::new();
        agent.read_to_end(&mut rest).await.unwrap();
        assert_eq!(rest, b"");
    }

    #[tokio::test]
    async fn a_relay_that_cannot_be_reached_ends_the_connection() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/", listener.local_addr().unwrap());
        drop(listener);
        relay_gives_up_without_reply(url).await;
    }

    /// A relay connection whose sending side takes `accepted` frames and
    /// then fails, and whose receiving side has nothing to say.
    fn failing_relay(
        accepted: usize,
    ) -> (
        impl futures_util::Sink<Message, Error = std::io::Error> + Unpin,
        futures_util::stream::Empty<Result<Message, tokio_tungstenite::tungstenite::Error>>,
    ) {
        let sink = Box::pin(futures_util::sink::unfold(
            0,
            move |sent, _: Message| async move {
                if sent < accepted {
                    Ok(sent.saturating_add(1))
                } else {
                    Err(std::io::Error::other("relay closed"))
                }
            },
        ));
        (sink, futures_util::stream::empty())
    }

    #[tokio::test]
    async fn a_token_that_cannot_be_sent_ends_the_connection() {
        let (sink, stream) = failing_relay(0);
        let (local, mut agent) = tokio::io::duplex(64);

        tokio::time::timeout(
            std::time::Duration::from_secs(10),
            relay_over(sink, stream, local, "secret".to_owned()),
        )
        .await
        .expect("the relay gives up");

        let mut rest = Vec::new();
        agent.read_to_end(&mut rest).await.unwrap();
        assert_eq!(rest, b"");
    }

    #[tokio::test]
    async fn a_frame_that_cannot_be_sent_ends_the_connection() {
        let (sink, stream) = failing_relay(1);
        let (local, mut agent) = tokio::io::duplex(64);
        let relay = tokio::spawn(relay_over(sink, stream, local, "secret".to_owned()));

        agent.write_all(b"ping").await.unwrap();

        tokio::time::timeout(std::time::Duration::from_secs(10), relay)
            .await
            .expect("the relay stops once a frame can't be sent")
            .unwrap();
    }

    /// The relay goes away while ssh waits for the answer to its request,
    /// as when the server or its reverse proxy restarts mid-login: ssh reads
    /// the end of its connection at once instead of waiting forever, and the
    /// connection counts as lost.
    #[tokio::test]
    async fn a_relay_that_drops_mid_request_ends_the_connection_and_counts_a_loss() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (sink, mut stream) = crate::ws::tests::accept_encrypted(&listener).await;
            let _token = stream.next().await.unwrap().unwrap();
            let _request = stream.next().await.unwrap().unwrap();
            drop((sink, stream));
        });
        let relay = relay(url);
        let losses = relay.losses.clone();
        let (local, mut agent) = tokio::io::duplex(64);
        let task = tokio::spawn(relay_connection(local, relay));

        agent.write_all(b"sign this").await.unwrap();
        let mut rest = Vec::new();
        tokio::time::timeout(
            std::time::Duration::from_secs(10),
            agent.read_to_end(&mut rest),
        )
        .await
        .expect("ssh is not left waiting for a reply")
        .unwrap();
        drop(agent);
        tokio::time::timeout(std::time::Duration::from_secs(10), task)
            .await
            .expect("the relay ends")
            .unwrap();
        server.await.unwrap();

        assert_eq!(rest, b"");
        assert_eq!(losses.count(), 1);
    }

    /// ssh hanging up once it has its answer closes the relay, so the server
    /// ends its side, and that is no loss.
    #[tokio::test]
    async fn ssh_hanging_up_closes_the_relay_without_counting_a_loss() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (mut sink, mut stream) = crate::ws::tests::accept_encrypted(&listener).await;
            let _token = stream.next().await.unwrap().unwrap();
            let request = stream.next().await.unwrap().unwrap();
            sink.send(request).await.unwrap();
            // What the agent sends once ssh has hung up.
            let after = stream.next().await;
            let _ = sink.close().await;
            after
        });
        let relay = relay(url);
        let losses = relay.losses.clone();
        let (local, mut agent) = tokio::io::duplex(64);
        let task = tokio::spawn(relay_connection(local, relay));

        agent.write_all(b"list").await.unwrap();
        let mut reply = [0; 4];
        agent.read_exact(&mut reply).await.unwrap();
        drop(agent);
        let after = tokio::time::timeout(std::time::Duration::from_secs(10), server)
            .await
            .expect("the agent closes the relay")
            .unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(10), task)
            .await
            .expect("the relay ends")
            .unwrap();

        assert!(
            matches!(after, None | Some(Ok(Message::Close(_)))),
            "{after:?}"
        );
        assert_eq!(losses.count(), 0);
    }

    #[tokio::test]
    async fn a_relay_that_cannot_be_reached_counts_a_loss() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/", listener.local_addr().unwrap());
        drop(listener);
        let relay = relay(url);
        let losses = relay.losses.clone();
        let (local, _agent) = tokio::io::duplex(64);

        relay_connection(local, relay).await;

        assert_eq!(losses.count(), 1);
    }

    #[tokio::test]
    async fn a_failing_step_is_retried_until_it_succeeds_or_runs_out() {
        let delay = std::time::Duration::from_millis(1);
        let mut calls = 0;
        let result = retrying(5, delay, || {
            calls += 1;
            if calls < 3 {
                Err(std::io::Error::other("busy"))
            } else {
                Ok(calls)
            }
        })
        .await;
        assert_eq!(result.unwrap(), 3);

        let mut calls = 0;
        let result: std::io::Result<()> = retrying(2, delay, || {
            calls += 1;
            Err(std::io::Error::other("still busy"))
        })
        .await;
        assert_eq!(result.unwrap_err().to_string(), "still busy");
        assert_eq!(calls, 2);
    }

    #[test]
    fn relay_url_strips_ws_agent_path() {
        let url = build_relay_url("ws://server:8080/ws/agent", "myhost").unwrap();
        assert_eq!(url, "ws://server:8080/ws/ssh-agent/myhost");
    }

    #[test]
    fn relay_url_strips_trailing_slash() {
        let url = build_relay_url("ws://server:8080/ws/agent/", "myhost").unwrap();
        assert_eq!(url, "ws://server:8080/ws/ssh-agent/myhost");
    }

    #[test]
    fn relay_url_rejects_empty_base() {
        let err = build_relay_url("/ws/agent", "myhost").unwrap_err();
        assert!(matches!(err, SshForwardError::Url(_)));
    }

    #[test]
    fn relay_url_bare_host() {
        let url = build_relay_url("ws://server:8080", "myhost").unwrap();
        assert_eq!(url, "ws://server:8080/ws/ssh-agent/myhost");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn forward_socket_creates_temp_path() {
        let socket = SshForwardSocket::create().unwrap();
        assert!(socket.socket_path.to_str().unwrap().ends_with("agent.sock"));
        assert!(socket.socket_path.parent().unwrap().exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn forward_socket_dropped_cleans_up() {
        let dir_path = {
            let socket = SshForwardSocket::create().unwrap();
            socket.socket_path.parent().unwrap().to_path_buf()
        };
        assert!(!dir_path.exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn run_ssh_forward_binds_socket() {
        let socket = SshForwardSocket::create().unwrap();
        run_ssh_forward(
            &socket,
            &crate::endpoint::test_support::endpoint("ws://127.0.0.1:9999/ws/agent"),
            "host",
        )
        .await
        .unwrap();
        assert!(socket.socket_path.exists());
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn forward_pipe_names_are_unique_pipes() {
        let first = SshForwardSocket::create().unwrap();
        let second = SshForwardSocket::create().unwrap();
        let name = first.socket_path.to_str().unwrap();
        assert!(
            name.starts_with(r"\\.\pipe\assimilate-ssh-agent-"),
            "{name}"
        );
        assert_ne!(first.socket_path, second.socket_path);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn run_ssh_forward_serves_the_pipe_until_dropped() {
        use tokio::net::windows::named_pipe::ClientOptions;

        let socket = SshForwardSocket::create().unwrap();
        let name = socket.socket_path.clone();
        run_ssh_forward(
            &socket,
            &crate::endpoint::test_support::endpoint("ws://127.0.0.1:9999/ws/agent"),
            "host",
        )
        .await
        .unwrap();
        // Two clients in a row: each connection gets its own pipe instance.
        ClientOptions::new().open(&name).unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        ClientOptions::new().open(&name).unwrap();

        drop(socket);
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert!(ClientOptions::new().open(&name).is_err());
    }
}
