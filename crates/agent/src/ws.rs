// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use std::time::Duration;

use futures_util::{Sink, SinkExt, Stream, StreamExt};
use shared::{
    agent_channel::ws::{
        DecryptedStream, EncryptedSink, TungsteniteCodec, WsChannelError, initiate,
    },
    borg::{BorgStatus, log_json::truncate_chars},
    protocol::{AgentToServer, MAX_HELLO_DETAIL_CHARS, ServerToAgent},
    snapshot::FsSnapshotKind,
};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::{self, Message, protocol::frame::coding::CloseCode};
use tracing::{error, info, warn};

use self::{
    inbound::{Inbound, UnrecognisedMessage},
    outbox::Outbox,
};
use crate::{
    ServerEndpoint,
    executor::{
        ExecutorCommand, LiveFileRequest, RestoreDatabaseRequest, ScanDatabasesRequest,
        UpdateAgentRequest,
    },
    host_policy::HostLimits,
    link::{LinkReporter, LinkState},
    running::RunningBackups,
    systemd::RestartCapability,
};

mod inbound;
mod outbox;
#[cfg(test)]
mod session_tests;

const BACKOFF_BASE: Duration = Duration::from_secs(1);
const BACKOFF_CAP: Duration = Duration::from_mins(1);
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(30);
/// How long the agent waits to hear from the server before it gives the
/// connection up and reconnects. The server pings every 30 seconds, so this
/// is three missed pings: a link that died without a close (a half-open TCP
/// connection) is noticed in minutes, not when TCP gives up retransmitting.
const SERVER_SILENCE_LIMIT: Duration = Duration::from_secs(90);
/// How long one frame may take to go out before the connection is given up
/// as stalled.
const WRITE_TIMEOUT: Duration = Duration::from_secs(30);
const CLOSE_CODE_AUTH_FAILED: u16 = 4001;

/// The error the encrypted channel's sink and stream report.
pub type ChannelFailure = WsChannelError<tungstenite::Error>;

pub async fn run_ws_client(
    args: &ServerEndpoint,
    exec_cmd_tx: mpsc::Sender<ExecutorCommand>,
    outbound_rx: mpsc::Receiver<AgentToServer>,
    restart_capability: &RestartCapability,
    link: &LinkReporter,
    limits: &HostLimits,
    running_backups: RunningBackups,
) -> Result<(), WsError> {
    let mut backoff = BACKOFF_BASE;
    // Outlives each connection: a message whose send failed is sent first on
    // the next one.
    let mut outbox = Outbox::new(outbound_rx);
    // Identifies this process to the server across reconnects, so it can
    // tell a reconnect, after which answers to operations it handed over
    // still arrive (they wait in `outbound_rx`), from a restart, which lost
    // them.
    let instance_id = uuid::Uuid::new_v4().to_string();

    loop {
        let ended = connect_and_run(
            args,
            &exec_cmd_tx,
            &mut outbox,
            restart_capability,
            limits,
            ThisProcess {
                instance_id: &instance_id,
                running_backups: &running_backups,
            },
            link,
        )
        .await;
        // A connection that was up starts the backoff over: only failures
        // in a row should push the next attempt further out.
        if matches!(link.state(), LinkState::Up) {
            backoff = BACKOFF_BASE;
        }
        link.report(LinkState::Down);
        match ended {
            Ok(()) => {
                info!("WebSocket connection closed gracefully");
            }
            Err(WsError::AuthRejected(reason)) => {
                error!("Authentication rejected by server: {reason}");
                return Err(WsError::AuthRejected(reason));
            }
            Err(WsError::RestartRequested) => return Err(WsError::RestartRequested),
            Err(WsError::ServerShutdown) => {
                // The server is restarting: be back as soon as it is, since
                // a backup that needs its SSH relay waits for the agent to
                // reconnect.
                info!("Server is restarting, reconnecting in {BACKOFF_BASE:?}");
                tokio::time::sleep(BACKOFF_BASE).await;
                backoff = BACKOFF_BASE.saturating_mul(2);
                continue;
            }
            Err(e) => {
                error!("WebSocket connection error: {e}");
            }
        }

        info!("Reconnecting in {backoff:?}");
        tokio::time::sleep(backoff).await;
        backoff = backoff.saturating_mul(2).min(BACKOFF_CAP);
    }
}

/// What the server is told about this agent process when it connects.
#[derive(Clone, Copy)]
struct ThisProcess<'a> {
    /// Tells a reconnect of this process from a restart.
    instance_id: &'a str,
    /// The backups this process is running, or whose result it has yet to
    /// send.
    running_backups: &'a RunningBackups,
}

/// What an agent that connects says about its borg 2: nothing if there is
/// none, as most hosts need none.
fn borg_2_report(status: shared::borg::BorgStatus) -> Option<AgentToServer> {
    match status {
        shared::borg::BorgStatus::Missing { .. } => None,
        shared::borg::BorgStatus::Available { .. } | shared::borg::BorgStatus::Broken { .. } => {
            Some(AgentToServer::Borg2Status { status })
        }
    }
}

async fn connect_and_run(
    args: &ServerEndpoint,
    exec_cmd_tx: &mpsc::Sender<ExecutorCommand>,
    outbox: &mut Outbox,
    restart_capability: &RestartCapability,
    limits: &HostLimits,
    process: ThisProcess<'_>,
    link: &LinkReporter,
) -> Result<(), WsError> {
    let ThisProcess {
        instance_id,
        running_backups,
    } = process;
    let url = format!("{}/ws/agent", args.url.trim_end_matches('/'));
    let (ws_stream, _response) = tokio_tungstenite::connect_async(&url)
        .await
        .map_err(|e| WsError::Connect(Box::new(e)))?;

    info!("Connected to {url}");

    let (mut sink, mut stream) = ws_stream.split();
    let (sealer, opener) = initiate::<TungsteniteCodec, _, _, _>(&mut sink, &mut stream, &args.key)
        .await
        .map_err(|e| WsError::Handshake(Box::new(e)))?;
    let server_key = args.key.fingerprint();
    info!(server_key = %server_key, "Encrypted channel established");
    let mut sink = EncryptedSink::<TungsteniteCodec, _>::new(sink, sealer);
    let mut stream = DecryptedStream::<TungsteniteCodec, _>::new(stream, opener);

    let (borg, borg_2) = tokio::join!(crate::borg::probe(), crate::borg::probe_borg_2());
    let hello = hello_message(
        &args.token,
        &BuildInfo::CURRENT,
        restart_capability,
        instance_id,
        crate::snapshot::Tools::from_env().available().await,
        borg,
        running_backups.snapshot(),
    );
    let hello_json = serde_json::to_string(&hello).map_err(WsError::Serialize)?;
    send_text(&mut sink, hello_json).await?;

    info!("Sent Hello message");
    link.report(LinkState::Up);

    // Looked at again on every connection: the admin may have added a hook
    // script or installed the updater since.
    let report = AgentToServer::HostPolicy {
        report: limits.report().await,
    };
    let report_json = serde_json::to_string(&report).map_err(WsError::Serialize)?;
    send_text(&mut sink, report_json).await?;
    if let Some(borg_2) = borg_2_report(borg_2) {
        let borg_2_json = serde_json::to_string(&borg_2).map_err(WsError::Serialize)?;
        send_text(&mut sink, borg_2_json).await?;
    }

    run_session(&mut sink, &mut stream, outbox, exec_cmd_tx, running_backups).await
}

/// Whether an update this agent reports as done is installed already, and
/// only waits for a restart. Elsewhere the host's updater installs it and
/// restarts the agent.
const INSTALLS_ITSELF: bool = cfg!(windows);

/// Ends the connection for a restart once the server knows, from `sent`,
/// that this agent has installed an update.
fn restart_if_updated(sent: &AgentToServer, installs_itself: bool) -> Result<(), WsError> {
    if installs_itself && matches!(sent, AgentToServer::UpdateStaged { .. }) {
        info!("restarting to run the build just installed");
        return Err(WsError::RestartRequested);
    }
    Ok(())
}

/// Writes `json` as a text frame, giving up after [`WRITE_TIMEOUT`].
async fn send_text<S>(sink: &mut S, json: String) -> Result<(), WsError>
where
    S: Sink<Message, Error = ChannelFailure> + Unpin,
{
    send_frame(sink, Message::Text(json.into())).await
}

/// Writes `frame`, giving up after [`WRITE_TIMEOUT`].
async fn send_frame<S>(sink: &mut S, frame: Message) -> Result<(), WsError>
where
    S: Sink<Message, Error = ChannelFailure> + Unpin,
{
    tokio::time::timeout(WRITE_TIMEOUT, sink.send(frame))
        .await
        .map_err(|_elapsed| WsError::WriteTimedOut)?
        .map_err(|e| WsError::Send(Box::new(e)))
}

/// The connection after its Hello: sends the outbox and heartbeats, and
/// handles what the server sends, until either side ends it or the server
/// stays silent for [`SERVER_SILENCE_LIMIT`].
async fn run_session<Si, St>(
    sink: &mut Si,
    stream: &mut St,
    outbox: &mut Outbox,
    exec_cmd_tx: &mpsc::Sender<ExecutorCommand>,
    running_backups: &RunningBackups,
) -> Result<(), WsError>
where
    Si: Sink<Message, Error = ChannelFailure> + Unpin,
    St: Stream<Item = Result<Message, ChannelFailure>> + Unpin,
{
    let mut heartbeat = tokio::time::interval(HEARTBEAT_INTERVAL);
    heartbeat.tick().await; // consume the immediate first tick
    let silence = tokio::time::sleep(SERVER_SILENCE_LIMIT);
    tokio::pin!(silence);

    loop {
        tokio::select! {
            () = &mut silence => return Err(WsError::ServerSilent),
            _ = heartbeat.tick() => {
                let pong = serde_json::to_string(&AgentToServer::Pong).map_err(WsError::Serialize)?;
                send_text(sink, pong).await?;
            }
            Some(msg) = outbox.next() => {
                let json = serde_json::to_string(msg);
                let json = json.map_err(|e| outbox.unserializable(e))?;
                // A failed send keeps the message for the next connection.
                send_text(sink, json).await?;
                if let Some(msg) = outbox.sent() {
                    running_backups.sent(&msg);
                    restart_if_updated(&msg, INSTALLS_ITSELF)?;
                }
            }
            inbound = stream.next() => {
                let Some(msg_result) = inbound else {
                    return Ok(());
                };
                let msg = msg_result.map_err(|e| WsError::Receive(Box::new(e)))?;
                let heard = tokio::time::Instant::now();
                if let Some(deadline) = heard.checked_add(SERVER_SILENCE_LIMIT) {
                    silence.as_mut().reset(deadline);
                }
                match msg {
                    Message::Text(text) => {
                        handle_text_message(&text, exec_cmd_tx, sink).await?;
                    }
                    Message::Close(frame) => {
                        if let Some(ref f) = frame
                            && f.code == CloseCode::from(CLOSE_CODE_AUTH_FAILED)
                        {
                            return Err(WsError::AuthRejected(f.reason.to_string()));
                        }
                        if frame.as_ref().is_some_and(|f| server_is_restarting(f.code)) {
                            info!("The server closed the connection to restart");
                            return Err(WsError::ServerShutdown);
                        }
                        info!("Received close frame");
                        return Ok(());
                    }
                    Message::Ping(data) => {
                        send_frame(sink, Message::Pong(data)).await?;
                    }
                    Message::Pong(_) | Message::Binary(_) | Message::Frame(_) => {}
                }
            }
        }
    }
}

/// Whether a close with `code` means the server is going away to come back:
/// it shuts down or restarts.
fn server_is_restarting(code: CloseCode) -> bool {
    matches!(code, CloseCode::Restart | CloseCode::Away)
}

/// What the agent was built from, as its `Hello` reports it. Empty values
/// mean the build did not record them.
struct BuildInfo {
    version: &'static str,
    git_sha: &'static str,
    build_timestamp: &'static str,
    commit_count: &'static str,
}

impl BuildInfo {
    /// The values this binary was built with.
    const CURRENT: Self = Self {
        version: env!("APP_VERSION"),
        git_sha: env!("GIT_SHA"),
        build_timestamp: env!("BUILD_TIMESTAMP"),
        commit_count: env!("GIT_COMMIT_COUNT"),
    };
}

fn non_empty(value: &str) -> Option<String> {
    (!value.is_empty()).then(|| value.to_owned())
}

/// The `Hello` the agent opens every connection with, inside the encrypted
/// channel.
/// This host's name as the server knows the agent: `BORG_HOSTNAME`, else the
/// machine's own.
pub(crate) fn local_hostname() -> String {
    std::env::var("BORG_HOSTNAME")
        .unwrap_or_else(|_| gethostname::gethostname().to_string_lossy().into_owned())
}

fn hello_message(
    token: &str,
    build: &BuildInfo,
    restart_capability: &RestartCapability,
    instance_id: &str,
    snapshot_tools: Vec<FsSnapshotKind>,
    borg: BorgStatus,
    running_backups: Vec<String>,
) -> AgentToServer {
    let hostname = local_hostname();
    let (vss, snapshot_tools): (Vec<_>, Vec<_>) = snapshot_tools
        .into_iter()
        .partition(|&kind| kind == FsSnapshotKind::Vss);

    let agent_git_sha = non_empty(build.git_sha);
    let agent_version = agent_git_sha.as_ref().map_or_else(
        || build.version.to_owned(),
        |sha| format!("{}+{sha}", build.version),
    );

    AgentToServer::Hello {
        hostname,
        token: token.to_owned(),
        agent_version,
        agent_git_sha,
        agent_build_time: non_empty(build.build_timestamp),
        agent_commit_count: build.commit_count.parse::<u32>().ok().filter(|&n| n > 0),
        supports_restart: restart_capability.supported,
        restart_unavailable_reason: restart_capability
            .unavailable_reason
            .clone()
            .map(|reason| truncate_chars(reason, MAX_HELLO_DETAIL_CHARS)),
        instance_id: Some(instance_id.to_owned()),
        snapshot_tools,
        vss_snapshots: !vss.is_empty(),
        borg: Some(borg),
        running_backups: shared::protocol::running_backups_for_hello(running_backups),
    }
}

#[allow(
    clippy::too_many_lines,
    reason = "message dispatch match; split tracked in #116"
)]
async fn handle_text_message<S>(
    text: &str,
    exec_cmd_tx: &mpsc::Sender<ExecutorCommand>,
    sink: &mut S,
) -> Result<(), WsError>
where
    S: Sink<Message, Error = ChannelFailure> + Unpin,
{
    let server_msg = match inbound::decode(text) {
        Ok(Inbound::Known(msg)) => msg,
        Ok(Inbound::Unrecognised(msg)) => return reject_unrecognised(msg, sink).await,
        Err(_) => {
            // The serde error can quote the payload, which may carry secrets.
            warn!("Ignoring a server message that is not a tagged JSON envelope");
            return Ok(());
        }
    };
    crate::audit::record(&server_msg);

    match server_msg {
        ServerToAgent::ConfigUpdate(update) => {
            info!("Received config update");
            let shared::types::ConfigUpdate {
                config,
                dump_stall_timeout_secs,
            } = *update;
            for command in [
                ExecutorCommand::SetDumpStallTimeout(dump_stall_timeout_secs),
                ExecutorCommand::UpdateConfig(Box::new(config)),
            ] {
                if exec_cmd_tx.send(command).await.is_err() {
                    warn!("Executor command channel closed");
                }
            }
        }
        ServerToAgent::RunBackupNow {
            repo_id,
            schedule_id,
            run_id,
            ..
        } => {
            info!("Received RunBackupNow for repo {repo_id:?}");
            if exec_cmd_tx
                .send(ExecutorCommand::RunNow {
                    repo_id,
                    schedule_id,
                    run_id,
                })
                .await
                .is_err()
            {
                warn!("Executor command channel closed");
            }
        }
        ServerToAgent::ScanDatabases {
            request_id,
            runtimes,
        } => {
            info!("Received ScanDatabases");
            if exec_cmd_tx
                .send(ExecutorCommand::ScanDatabases(ScanDatabasesRequest {
                    request_id,
                    runtimes,
                }))
                .await
                .is_err()
            {
                warn!("Executor command channel closed");
            }
        }
        ServerToAgent::ScanVms { request_id } => {
            info!("Received ScanVms");
            if exec_cmd_tx
                .send(ExecutorCommand::ScanVms { request_id })
                .await
                .is_err()
            {
                warn!("Executor command channel closed");
            }
        }
        ServerToAgent::BuildVm {
            request_id,
            request,
        } => {
            info!("Received BuildVm for {}", request.name);
            if exec_cmd_tx
                .send(ExecutorCommand::BuildVm {
                    request_id,
                    request,
                })
                .await
                .is_err()
            {
                warn!("Executor command channel closed");
            }
        }
        ServerToAgent::StageVm { request_id, domain } => {
            info!("Received StageVm for {domain}");
            if exec_cmd_tx
                .send(ExecutorCommand::StageVm { request_id, domain })
                .await
                .is_err()
            {
                warn!("Executor command channel closed");
            }
        }
        ServerToAgent::RunCheckNow { repo_id, .. } => {
            info!("Received RunCheckNow for repo {repo_id:?}");
            if exec_cmd_tx
                .send(ExecutorCommand::RunCheckNow { repo_id })
                .await
                .is_err()
            {
                warn!("Executor command channel closed");
            }
        }
        ServerToAgent::RunVerifyNow { repo_id, .. } => {
            info!("Received RunVerifyNow for repo {repo_id:?}");
            if exec_cmd_tx
                .send(ExecutorCommand::RunVerifyNow { repo_id })
                .await
                .is_err()
            {
                warn!("Executor command channel closed");
            }
        }
        ServerToAgent::InitRepo {
            repo_path,
            ssh_user,
            ssh_host,
            ssh_port,
            passphrase,
            encryption,
            ..
        } => {
            info!("Received InitRepo for {repo_path}");
            if exec_cmd_tx
                .send(ExecutorCommand::InitRepo {
                    repo_path,
                    ssh_user,
                    ssh_host,
                    ssh_port,
                    passphrase,
                    encryption,
                })
                .await
                .is_err()
            {
                warn!("Executor command channel closed");
            }
        }
        ServerToAgent::ReadLiveFile { request_id, path } => {
            info!("Received ReadLiveFile");
            if exec_cmd_tx
                .send(ExecutorCommand::ReadLiveFile(LiveFileRequest {
                    request_id,
                    path,
                }))
                .await
                .is_err()
            {
                warn!("Executor command channel closed");
            }
        }
        ServerToAgent::Ping => {
            let pong = serde_json::to_string(&AgentToServer::Pong).map_err(WsError::Serialize)?;
            send_text(sink, pong).await?;
        }
        ServerToAgent::CheckBorg => {
            if exec_cmd_tx.send(ExecutorCommand::CheckBorg).await.is_err() {
                warn!("Executor command channel closed");
            }
        }
        ServerToAgent::ShuttingDown => {
            info!("Server shutting down, disconnecting");
            return Err(WsError::ServerShutdown);
        }
        ServerToAgent::Enrolled { .. } | ServerToAgent::EnrollRefused { .. } => {
            warn!("Ignoring an enrollment answer: this agent did not ask to enroll");
        }
        ServerToAgent::RestartAgent => {
            info!("Received RestartAgent command, shutting down to be restarted");
            return Err(WsError::RestartRequested);
        }
        ServerToAgent::SearchArchive { .. } => {
            warn!("SearchArchive not yet implemented in agent");
        }
        ServerToAgent::RestoreFiles {
            request_id,
            repo_id,
            archive_name,
            paths,
            target_path,
        } => {
            info!("Received RestoreFiles for repo {repo_id:?} archive {archive_name}");
            if exec_cmd_tx
                .send(ExecutorCommand::RestoreFiles {
                    repo_id,
                    archive_name,
                    paths,
                    target_path,
                    request_id,
                })
                .await
                .is_err()
            {
                warn!("Executor command channel closed");
            }
        }
        ServerToAgent::MountArchive(request) => {
            hand_over(exec_cmd_tx, ExecutorCommand::MountArchive(request)).await;
        }
        ServerToAgent::RestoreTest(request) => {
            info!("Received RestoreTest");
            hand_over(exec_cmd_tx, ExecutorCommand::RestoreTest(request)).await;
        }
        ServerToAgent::UnmountArchive { request_id } => {
            hand_over(exec_cmd_tx, ExecutorCommand::UnmountArchive(request_id)).await;
        }
        ServerToAgent::RestoreDatabase {
            request_id,
            repo_id,
            archive_name,
            restore,
        } => {
            info!(
                "Received RestoreDatabase for repo {repo_id:?} archive {archive_name} source {}",
                restore.source
            );
            let request = RestoreDatabaseRequest {
                request_id,
                repo_id,
                archive_name,
                restore,
            };
            if exec_cmd_tx
                .send(ExecutorCommand::RestoreDatabase(request))
                .await
                .is_err()
            {
                warn!("Executor command channel closed");
            }
        }
        ServerToAgent::DryRun {
            request_id,
            repo_id,
            schedule_id,
        } => {
            info!("Received DryRun for repo {repo_id:?} schedule {schedule_id}");
            if exec_cmd_tx
                .send(ExecutorCommand::DryRun {
                    repo_id,
                    schedule_id,
                    request_id,
                })
                .await
                .is_err()
            {
                warn!("Executor command channel closed");
            }
        }
        ServerToAgent::ExportArchive { .. } => {
            warn!("ExportArchive not yet implemented in agent");
        }
        ServerToAgent::KeyExport { .. } => {
            warn!("KeyExport not yet implemented in agent");
        }
        ServerToAgent::KeyImport { .. } => {
            warn!("KeyImport not yet implemented in agent");
        }
        ServerToAgent::ChangePassphrase { .. } => {
            warn!("ChangePassphrase not yet implemented in agent");
        }
        ServerToAgent::DeleteArchives {
            request_id,
            repo_id,
            archive_names,
        } => {
            if exec_cmd_tx
                .send(ExecutorCommand::DeleteArchives {
                    repo_id,
                    archive_names,
                    request_id,
                })
                .await
                .is_err()
            {
                warn!("Executor command channel closed");
            }
        }
        ServerToAgent::UpdateAgent {
            request_id,
            version,
        } => {
            info!("Received UpdateAgent to version {version}");
            if exec_cmd_tx
                .send(ExecutorCommand::UpdateAgent(UpdateAgentRequest {
                    request_id,
                    version,
                }))
                .await
                .is_err()
            {
                warn!("Executor command channel closed");
            }
        }
        ServerToAgent::CancelBackup { repo_id } => {
            info!("Received CancelBackup for repo {repo_id:?}");
            if exec_cmd_tx
                .send(ExecutorCommand::CancelBackup { repo_id })
                .await
                .is_err()
            {
                warn!("Executor command channel closed");
            }
        }
    }

    Ok(())
}

/// Passes `command` on to the executor, which answers it itself.
async fn hand_over(exec_cmd_tx: &mpsc::Sender<ExecutorCommand>, command: ExecutorCommand) {
    if exec_cmd_tx.send(command).await.is_err() {
        warn!("Executor command channel closed");
    }
}

/// Logs a message this agent cannot handle and keeps the connection open, so
/// a newer server does not make an older agent reconnect in a loop. When the
/// message carries a request id the server is told, so the request fails
/// right away instead of timing out.
async fn reject_unrecognised<S>(msg: UnrecognisedMessage, sink: &mut S) -> Result<(), WsError>
where
    S: Sink<Message, Error = ChannelFailure> + Unpin,
{
    warn!(
        message_type = %msg.message_type,
        "Ignoring a server message this agent cannot handle; update the agent"
    );
    let Some(request_id) = msg.request_id else {
        return Ok(());
    };
    let reply = AgentToServer::UnsupportedMessage {
        request_id,
        message_type: msg.message_type,
    };
    let json = serde_json::to_string(&reply).map_err(WsError::Serialize)?;
    send_text(sink, json).await
}

#[derive(Debug, thiserror::Error)]
pub enum WsError {
    #[error("connection failed: {0}")]
    Connect(Box<tokio_tungstenite::tungstenite::Error>),
    /// The server did not complete the encrypted channel handshake: it does
    /// not hold the key this agent pins, or predates the encrypted channel.
    #[error(
        "encrypted channel handshake failed: {0}; check that BORG_SERVER_KEY matches the agent \
         channel key shown in the server's settings, and that the server is not older than this \
         agent"
    )]
    Handshake(Box<ChannelFailure>),
    #[error("send failed: {0}")]
    Send(Box<ChannelFailure>),
    #[error("receive failed: {0}")]
    Receive(Box<ChannelFailure>),
    #[error("serialization failed: {0}")]
    Serialize(serde_json::Error),
    #[error("deserialization failed: {0}")]
    Deserialize(serde_json::Error),
    #[error("authentication rejected: {0}")]
    AuthRejected(String),
    #[error("server is shutting down")]
    ServerShutdown,
    /// Nothing came from the server for [`SERVER_SILENCE_LIMIT`], though it
    /// pings every 30 seconds: the link is dead without having closed.
    #[error("the server sent nothing for {SERVER_SILENCE_LIMIT:?}")]
    ServerSilent,
    /// A frame did not go out within [`WRITE_TIMEOUT`].
    #[error("a frame did not go out within {WRITE_TIMEOUT:?}")]
    WriteTimedOut,
    /// The server asked the agent to restart, or it installed an update: it
    /// shuts down like on a stop request, then exits for its service manager
    /// to start it again.
    #[error("the agent has to restart")]
    RestartRequested,
}

/// Returns `true` for errors that should terminate the agent process rather
/// than trigger a reconnect. Authentication rejection is fatal because retrying
/// with the same credentials would loop indefinitely.
pub(crate) fn is_fatal(err: &WsError) -> bool {
    matches!(err, WsError::AuthRejected(_))
}

#[cfg(test)]
pub(crate) mod tests {
    use std::{
        pin::Pin,
        task::{Context, Poll},
    };

    use super::*;

    /// One [`connect_and_run`] with no link watcher, default limits and no
    /// running backups, for the tests that only drive the handshake.
    async fn connect_once(
        args: &ServerEndpoint,
        exec_cmd_tx: &mpsc::Sender<ExecutorCommand>,
        outbound_rx: mpsc::Receiver<AgentToServer>,
        capability: &RestartCapability,
    ) -> Result<(), WsError> {
        let (link, _) = crate::link::channel();
        let running = RunningBackups::default();
        connect_and_run(
            args,
            exec_cmd_tx,
            &mut Outbox::new(outbound_rx),
            capability,
            &HostLimits::default(),
            ThisProcess {
                instance_id: "instance",
                running_backups: &running,
            },
            &link,
        )
        .await
    }

    /// Keeps every frame sent to it, so a test can see what the agent replied.
    #[derive(Default)]
    struct RecordingSink(Vec<Message>);

    impl Sink<Message> for RecordingSink {
        type Error = ChannelFailure;

        fn poll_ready(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
            Poll::Ready(Ok(()))
        }

        fn start_send(self: Pin<&mut Self>, item: Message) -> Result<(), Self::Error> {
            self.get_mut().0.push(item);
            Ok(())
        }

        // Nothing is ever buffered, so flushing and closing are always as
        // ready as sending.
        fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
            self.poll_ready(cx)
        }

        fn poll_close(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
            self.poll_ready(cx)
        }
    }

    /// Hands `request` to `handle_text_message` once the executor has gone,
    /// and checks the loop carries on and says why the request went nowhere.
    async fn assert_a_closed_executor_is_logged(
        request: &str,
        exec_cmd_tx: mpsc::Sender<ExecutorCommand>,
        exec_cmd_rx: mpsc::Receiver<ExecutorCommand>,
        sink: &mut RecordingSink,
    ) {
        drop(exec_cmd_rx);
        let (result, logs) =
            crate::tests::logs::logs_while(handle_text_message(request, &exec_cmd_tx, sink)).await;
        assert!(result.is_ok());
        assert!(logs.contains("Executor command channel closed"), "{logs}");
    }

    /// Feeds `text` to `handle_text_message` and returns its result together
    /// with every frame it sent back.
    async fn handle(text: &str) -> (Result<(), WsError>, Vec<Message>) {
        let (exec_cmd_tx, _exec_cmd_rx) = mpsc::channel(1);
        let mut sink = RecordingSink::default();
        let result = handle_text_message(text, &exec_cmd_tx, &mut sink).await;
        sink.close().await.unwrap();
        (result, sink.0)
    }

    fn text_frame(msg: &AgentToServer) -> Message {
        Message::Text(serde_json::to_string(msg).unwrap().into())
    }

    #[tokio::test]
    async fn a_database_scan_request_reaches_the_executor() {
        let (exec_cmd_tx, mut exec_cmd_rx) = mpsc::channel(1);
        let mut sink = RecordingSink::default();
        let request = serde_json::to_string(&ServerToAgent::ScanDatabases {
            request_id: "req-db".to_owned(),
            runtimes: Some(Box::new(shared::database::DatabaseRuntimes {
                kubernetes: true,
                kubeconfig_path: Some("/etc/assimilate/kubeconfig".to_owned()),
                ..shared::database::DatabaseRuntimes::default()
            })),
        })
        .unwrap();

        let result = handle_text_message(&request, &exec_cmd_tx, &mut sink).await;

        assert!(result.is_ok());
        let request = crate::tests::messages::scan_databases_request(exec_cmd_rx.recv().await);
        assert_eq!(request.request_id, "req-db");
        let runtimes = request.runtimes.unwrap();
        assert!(runtimes.kubernetes);
        assert_eq!(
            runtimes.kubeconfig_path.as_deref(),
            Some("/etc/assimilate/kubeconfig")
        );
        assert_eq!(sink.0.len(), 0, "the executor answers, not the socket loop");
    }

    #[tokio::test]
    async fn a_config_update_brings_the_executor_the_dump_limit_first() {
        let (exec_cmd_tx, mut exec_cmd_rx) = mpsc::channel(2);
        let mut sink = RecordingSink::default();
        let update = shared::types::ConfigUpdate {
            config: shared::types::AgentConfig {
                agent_hostname: "web-01".to_owned(),
                vm_snapshot: shared::vm::VmSnapshotConfig::default(),
                database_backup: shared::database::DatabaseBackupConfig::default(),
                skip_targets: Vec::new(),
                repos: Vec::new(),
            },
            dump_stall_timeout_secs: Some(7200),
        };
        let request =
            serde_json::to_string(&ServerToAgent::ConfigUpdate(Box::new(update))).unwrap();

        let result = handle_text_message(&request, &exec_cmd_tx, &mut sink).await;

        assert!(result.is_ok());
        assert!(matches!(
            exec_cmd_rx.recv().await,
            Some(ExecutorCommand::SetDumpStallTimeout(Some(7200)))
        ));
        assert!(matches!(
            exec_cmd_rx.recv().await,
            Some(ExecutorCommand::UpdateConfig(config)) if config.agent_hostname == "web-01"
        ));

        assert_a_closed_executor_is_logged(&request, exec_cmd_tx, exec_cmd_rx, &mut sink).await;
    }

    #[tokio::test]
    async fn a_database_restore_request_reaches_the_executor() {
        let (exec_cmd_tx, mut exec_cmd_rx) = mpsc::channel(1);
        let mut sink = RecordingSink::default();
        let restore = crate::tests::messages::orders_restore();
        let request = serde_json::to_string(&ServerToAgent::RestoreDatabase {
            request_id: "req-restore".to_owned(),
            repo_id: shared::types::RepoId(3),
            archive_name: "host-2026-10-16".to_owned(),
            restore: restore.clone(),
        })
        .unwrap();

        let result = handle_text_message(&request, &exec_cmd_tx, &mut sink).await;

        assert!(result.is_ok());
        assert!(matches!(
            exec_cmd_rx.recv().await,
            Some(ExecutorCommand::RestoreDatabase(request))
                if request.request_id == "req-restore"
                    && request.repo_id == shared::types::RepoId(3)
                    && request.archive_name == "host-2026-10-16"
                    && request.restore == restore
        ));
        assert_eq!(sink.0.len(), 0, "the executor answers, not the socket loop");

        assert_a_closed_executor_is_logged(&request, exec_cmd_tx, exec_cmd_rx, &mut sink).await;
    }

    #[tokio::test]
    async fn a_restore_test_reaches_the_executor() {
        let (exec_cmd_tx, mut exec_cmd_rx) = mpsc::channel(1);
        let mut sink = RecordingSink::default();
        let asked = shared::restore_test::RestoreTestRequest {
            request_id: "req-test".to_owned(),
            repo_id: shared::types::RepoId(3),
            archive_name: "web-01-2026-12-01".to_owned(),
            files: Vec::new(),
        };
        let request = serde_json::to_string(&ServerToAgent::RestoreTest(asked.clone())).unwrap();

        let result = handle_text_message(&request, &exec_cmd_tx, &mut sink).await;

        assert!(result.is_ok());
        assert!(matches!(
            exec_cmd_rx.recv().await,
            Some(ExecutorCommand::RestoreTest(request)) if request == asked
        ));
    }

    #[tokio::test]
    async fn mounting_and_unmounting_reach_the_executor() {
        let (exec_cmd_tx, mut exec_cmd_rx) = mpsc::channel(2);
        let mut sink = RecordingSink::default();
        let asked = shared::mounts::MountRequest {
            request_id: "req-mount".to_owned(),
            repo_id: shared::types::RepoId(3),
            archive_name: Some("web-01-2026-12-01".to_owned()),
            mount_point: None,
            idle_timeout_minutes: 30,
        };
        let mount = serde_json::to_string(&ServerToAgent::MountArchive(asked.clone())).unwrap();
        let unmount = serde_json::to_string(&ServerToAgent::UnmountArchive {
            request_id: "req-mount".to_owned(),
        })
        .unwrap();
        for request in [&mount, &unmount] {
            let result = handle_text_message(request, &exec_cmd_tx, &mut sink).await;
            assert!(result.is_ok());
        }

        assert!(matches!(
            exec_cmd_rx.recv().await,
            Some(ExecutorCommand::MountArchive(request)) if request == asked
        ));
        assert!(matches!(
            exec_cmd_rx.recv().await,
            Some(ExecutorCommand::UnmountArchive(id)) if id == "req-mount"
        ));

        assert_a_closed_executor_is_logged(&mount, exec_cmd_tx, exec_cmd_rx, &mut sink).await;
    }

    #[tokio::test]
    async fn a_live_file_request_reaches_the_executor() {
        let (exec_cmd_tx, mut exec_cmd_rx) = mpsc::channel(1);
        let mut sink = RecordingSink::default();
        let request = serde_json::to_string(&ServerToAgent::ReadLiveFile {
            request_id: "req-live".to_owned(),
            path: "etc/nginx/nginx.conf".to_owned(),
        })
        .unwrap();

        let result = handle_text_message(&request, &exec_cmd_tx, &mut sink).await;

        assert!(result.is_ok());
        assert!(matches!(
            exec_cmd_rx.recv().await,
            Some(ExecutorCommand::ReadLiveFile(LiveFileRequest { request_id, path }))
                if request_id == "req-live" && path == "etc/nginx/nginx.conf"
        ));
        assert_eq!(sink.0.len(), 0, "the executor answers, not the socket loop");

        assert_a_closed_executor_is_logged(&request, exec_cmd_tx, exec_cmd_rx, &mut sink).await;
    }

    fn hello_with(build: &BuildInfo) -> AgentToServer {
        let capability = RestartCapability {
            supported: true,
            unavailable_reason: None,
        };
        hello_message(
            "token",
            build,
            &capability,
            "instance-1",
            Vec::new(),
            BorgStatus::Available {
                version: "1.4.1".to_owned(),
            },
            vec!["run-1".to_owned()],
        )
    }

    /// However long the reason the agent cannot restart itself, its
    /// `Hello` carries only the start of it.
    #[test]
    fn a_long_restart_reason_is_cut_in_the_hello() {
        let capability = RestartCapability {
            supported: false,
            unavailable_reason: Some("r".repeat(MAX_HELLO_DETAIL_CHARS.saturating_mul(50))),
        };
        let hello = hello_message(
            "token",
            &BuildInfo::CURRENT,
            &capability,
            "instance-1",
            Vec::new(),
            BorgStatus::missing("borg".to_owned()),
            Vec::new(),
        );
        let expected = format!("{}...", "r".repeat(MAX_HELLO_DETAIL_CHARS));
        assert!(
            matches!(
                &hello,
                AgentToServer::Hello {
                    restart_unavailable_reason: Some(reason),
                    ..
                } if *reason == expected
            ),
            "{hello:?}"
        );
    }

    /// The server fails a `started` run the reconnecting process does not
    /// name, so the Hello names every run it still holds.
    #[test]
    fn the_hello_names_the_runs_the_process_holds() {
        let hello = hello_with(&BuildInfo::CURRENT);

        assert!(
            matches!(
                &hello,
                AgentToServer::Hello {
                    running_backups: Some(runs),
                    ..
                } if runs == &["run-1"]
            ),
            "{hello:?}"
        );
    }

    /// A server that does not know the kind would refuse the `Hello`.
    #[test]
    fn the_hello_names_shadow_copies_apart_from_the_snapshot_tools() {
        let capability = RestartCapability {
            supported: true,
            unavailable_reason: None,
        };
        for (kinds, expected) in [
            (vec![FsSnapshotKind::Vss], (Vec::new(), true)),
            (
                vec![FsSnapshotKind::Zfs],
                (vec![FsSnapshotKind::Zfs], false),
            ),
        ] {
            let hello = hello_message(
                "token",
                &BuildInfo::CURRENT,
                &capability,
                "instance-1",
                kinds,
                BorgStatus::missing("borg".to_owned()),
                Vec::new(),
            );
            assert!(
                matches!(
                    &hello,
                    AgentToServer::Hello {
                        snapshot_tools,
                        vss_snapshots,
                        ..
                    } if (snapshot_tools, *vss_snapshots) == (&expected.0, expected.1)
                ),
                "{hello:?}"
            );
        }
    }

    #[test]
    fn the_hello_reports_the_build_it_was_made_from() {
        let hello = hello_with(&BuildInfo {
            version: "1.2.3",
            git_sha: "abc1234",
            build_timestamp: "2026-10-22T12:00:00Z",
            commit_count: "42",
        });
        assert!(
            matches!(
                &hello,
                AgentToServer::Hello {
                    agent_version,
                    agent_git_sha: Some(sha),
                    agent_build_time: Some(built),
                    agent_commit_count: Some(42),
                    instance_id: Some(instance),
                    ..
                } if agent_version == "1.2.3+abc1234"
                    && sha == "abc1234"
                    && built == "2026-10-22T12:00:00Z"
                    && instance == "instance-1"
            ),
            "{hello:?}"
        );
    }

    #[test]
    fn a_build_without_git_details_reports_only_its_version() {
        let hello = hello_with(&BuildInfo {
            version: "1.2.3",
            git_sha: "",
            build_timestamp: "",
            commit_count: "0",
        });
        assert!(
            matches!(
                &hello,
                AgentToServer::Hello {
                    agent_version,
                    agent_git_sha: None,
                    agent_build_time: None,
                    agent_commit_count: None,
                    ..
                } if agent_version == "1.2.3"
            ),
            "{hello:?}"
        );
    }

    #[tokio::test]
    async fn an_update_request_reaches_the_executor() {
        let (exec_cmd_tx, mut exec_cmd_rx) = mpsc::channel(1);
        let mut sink = RecordingSink::default();
        let request = serde_json::to_string(&ServerToAgent::UpdateAgent {
            request_id: "req-update".to_owned(),
            version: "0.9.4".to_owned(),
        })
        .unwrap();

        let result = handle_text_message(&request, &exec_cmd_tx, &mut sink).await;

        assert!(result.is_ok());
        assert!(matches!(
            exec_cmd_rx.recv().await,
            Some(ExecutorCommand::UpdateAgent(request))
                if request.request_id == "req-update" && request.version == "0.9.4"
        ));
        assert_eq!(sink.0.len(), 0, "the executor answers, not the socket loop");

        assert_a_closed_executor_is_logged(&request, exec_cmd_tx, exec_cmd_rx, &mut sink).await;
    }

    #[tokio::test]
    async fn a_database_scan_request_without_an_executor_is_logged() {
        let (exec_cmd_tx, exec_cmd_rx) = mpsc::channel(1);
        drop(exec_cmd_rx);
        let mut sink = RecordingSink::default();
        let request = serde_json::to_string(&ServerToAgent::ScanDatabases {
            request_id: "req-db".to_owned(),
            runtimes: None,
        })
        .unwrap();

        let (result, logs) =
            crate::tests::logs::logs_while(handle_text_message(&request, &exec_cmd_tx, &mut sink))
                .await;

        assert!(result.is_ok());
        assert!(logs.contains("Executor command channel closed"), "{logs}");
    }

    #[tokio::test]
    async fn an_enrollment_answer_nobody_asked_for_is_ignored() {
        let (exec_cmd_tx, _exec_cmd_rx) = mpsc::channel(1);
        let mut sink = RecordingSink::default();
        let answer = serde_json::to_string(&ServerToAgent::Enrolled {
            token: "unasked".to_owned(),
        })
        .unwrap();

        let (result, logs) =
            crate::tests::logs::logs_while(handle_text_message(&answer, &exec_cmd_tx, &mut sink))
                .await;

        assert!(result.is_ok());
        assert!(logs.contains("did not ask to enroll"), "{logs}");
        assert_eq!(sink.0.len(), 0);
    }

    #[tokio::test]
    async fn a_restart_request_ends_the_connection_to_restart() {
        let (result, sent) = handle(r#"{"type":"RestartAgent"}"#).await;
        assert!(matches!(result, Err(WsError::RestartRequested)));
        assert!(!is_fatal(&WsError::RestartRequested));
        assert_eq!(sent, Vec::<Message>::new());
    }

    #[test]
    fn an_agent_that_installed_an_update_restarts_once_it_said_so() {
        let updated = AgentToServer::UpdateStaged {
            request_id: "req-1".to_owned(),
            version: "0.9.4".to_owned(),
        };

        assert!(matches!(
            restart_if_updated(&updated, true),
            Err(WsError::RestartRequested)
        ));
        assert!(restart_if_updated(&updated, false).is_ok());
        assert!(restart_if_updated(&AgentToServer::Pong, true).is_ok());
    }

    #[tokio::test]
    async fn a_borg_check_with_the_executor_gone_is_logged() {
        let (exec_cmd_tx, exec_cmd_rx) = mpsc::channel(1);
        drop(exec_cmd_rx);
        let mut sink = RecordingSink::default();

        let (result, logs) = crate::tests::logs::logs_while(handle_text_message(
            r#"{"type":"CheckBorg"}"#,
            &exec_cmd_tx,
            &mut sink,
        ))
        .await;

        assert!(result.is_ok());
        assert!(logs.contains("Executor command channel closed"), "{logs}");
    }

    #[tokio::test]
    async fn a_borg_check_is_handed_to_the_executor_not_run_on_the_connection() {
        let (exec_cmd_tx, mut exec_cmd_rx) = mpsc::channel(4);
        let mut sink = RecordingSink::default();

        let result = handle_text_message(r#"{"type":"CheckBorg"}"#, &exec_cmd_tx, &mut sink).await;

        assert!(result.is_ok());
        assert!(matches!(
            exec_cmd_rx.recv().await,
            Some(ExecutorCommand::CheckBorg)
        ));
        assert_eq!(sink.0, Vec::<Message>::new());
    }

    #[tokio::test]
    async fn ping_is_answered_with_pong() {
        let (result, sent) = handle(r#"{"type":"Ping"}"#).await;
        assert!(result.is_ok());
        assert_eq!(sent, vec![text_frame(&AgentToServer::Pong)]);
    }

    #[tokio::test]
    async fn unknown_request_is_answered_unsupported_and_keeps_the_connection() {
        let (result, sent) = handle(
            r#"{"type":"SomeFutureRequest","payload":{"request_id":"req-1","passphrase":"x"}}"#,
        )
        .await;
        assert!(result.is_ok());
        assert_eq!(
            sent,
            vec![text_frame(&AgentToServer::UnsupportedMessage {
                request_id: "req-1".into(),
                message_type: "SomeFutureRequest".into(),
            })]
        );
    }

    #[tokio::test]
    async fn unknown_notice_without_request_id_is_ignored() {
        let (result, sent) = handle(r#"{"type":"SomeFutureNotice"}"#).await;
        assert!(result.is_ok());
        assert_eq!(sent, Vec::new());
    }

    #[tokio::test]
    async fn text_that_is_not_an_envelope_is_ignored() {
        let (result, sent) = handle("not json").await;
        assert!(result.is_ok());
        assert_eq!(sent, Vec::new());
    }

    #[test]
    fn auth_rejected_is_fatal() {
        assert!(is_fatal(&WsError::AuthRejected("invalid token".into())));
    }

    #[test]
    fn serialization_errors_are_not_fatal() {
        let serde_err = serde_json::from_str::<AgentToServer>("not json").unwrap_err();
        assert!(!is_fatal(&WsError::Deserialize(serde_err)));
    }

    #[test]
    fn protocol_errors_are_not_fatal() {
        let proto_err = tokio_tungstenite::tungstenite::Error::ConnectionClosed;
        assert!(!is_fatal(&WsError::Send(Box::new(
            WsChannelError::Transport(proto_err)
        ))));
    }

    /// A server holding another key may be a misconfiguration that gets
    /// fixed, so the agent keeps retrying rather than exiting.
    #[test]
    fn a_failed_handshake_is_not_fatal_and_names_the_setting() {
        let err = WsError::Handshake(Box::new(WsChannelError::Channel(
            shared::agent_channel::ChannelError::Handshake,
        )));
        assert!(!is_fatal(&err));
        assert!(err.to_string().contains("BORG_SERVER_KEY"), "{err}");
    }

    #[test]
    fn auth_rejected_display_includes_reason() {
        let err = WsError::AuthRejected("token expired".into());
        assert_eq!(err.to_string(), "authentication rejected: token expired");
    }

    #[test]
    fn auth_rejected_debug_includes_variant() {
        let err = WsError::AuthRejected("nope".into());
        assert!(format!("{err:?}").contains("AuthRejected"));
    }

    #[test]
    fn server_shutdown_is_not_fatal() {
        assert!(!is_fatal(&WsError::ServerShutdown));
    }

    #[test]
    fn server_shutdown_display() {
        let err = WsError::ServerShutdown;
        assert_eq!(err.to_string(), "server is shutting down");
    }

    /// The server tells a reconnect from a restart by the instance id in the
    /// agent's Hello, so it must stay the same for as long as the process
    /// runs.
    /// Accepts one connection on `listener`, completes the server side of
    /// the encrypted handshake, and returns the decrypted channel halves.
    pub(crate) async fn accept_encrypted(
        listener: &tokio::net::TcpListener,
    ) -> EncryptedServerSide {
        let (tcp, _) = listener.accept().await.unwrap();
        accept_encrypted_on(tcp).await
    }

    /// The server's side of an encrypted channel: what [`accept_encrypted`]
    /// returns.
    pub(crate) type EncryptedServerSide = (
        EncryptedSink<
            TungsteniteCodec,
            futures_util::stream::SplitSink<
                tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>,
                Message,
            >,
        >,
        DecryptedStream<
            TungsteniteCodec,
            futures_util::stream::SplitStream<
                tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>,
            >,
        >,
    );

    /// Completes the server side of the encrypted handshake on `tcp`, a
    /// connection already accepted.
    pub(crate) async fn accept_encrypted_on(tcp: tokio::net::TcpStream) -> EncryptedServerSide {
        let ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
        let (mut sink, mut stream) = ws.split();
        let key = crate::endpoint::test_support::server_key();
        let (sealer, opener) = shared::agent_channel::ws::accept::<TungsteniteCodec, _, _, _>(
            &mut sink,
            &mut stream,
            &key,
        )
        .await
        .unwrap();
        (
            EncryptedSink::new(sink, sealer),
            DecryptedStream::new(stream, opener),
        )
    }

    /// A server socket for one agent's client, and what the client is run
    /// with: its endpoint, its channels and a capability without restarts.
    struct Client {
        listener: tokio::net::TcpListener,
        args: ServerEndpoint,
        exec_cmd_tx: mpsc::Sender<ExecutorCommand>,
        exec_cmd_rx: mpsc::Receiver<ExecutorCommand>,
        outbound_tx: mpsc::Sender<AgentToServer>,
        outbound_rx: mpsc::Receiver<AgentToServer>,
        capability: RestartCapability,
    }

    async fn client() -> Client {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let args = crate::endpoint::test_support::endpoint(&format!(
            "ws://{}",
            listener.local_addr().unwrap()
        ));
        let (exec_cmd_tx, exec_cmd_rx) = mpsc::channel(1);
        let (outbound_tx, outbound_rx) = mpsc::channel(1);
        Client {
            listener,
            args,
            exec_cmd_tx,
            exec_cmd_rx,
            outbound_tx,
            outbound_rx,
            capability: RestartCapability {
                supported: false,
                unavailable_reason: None,
            },
        }
    }

    /// Accepts one plain WebSocket on `listener` and reads its first frame.
    async fn accept_first_frame(
        listener: &tokio::net::TcpListener,
    ) -> (
        tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>,
        Message,
    ) {
        let (tcp, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
        let first = ws.next().await.unwrap().unwrap();
        (ws, first)
    }

    /// The server tells a reconnect from a restart by the instance id in the
    /// agent's Hello, so it must stay the same for as long as the process
    /// runs.
    #[tokio::test]
    async fn a_reconnect_names_the_same_instance_in_its_hello() {
        let Client {
            listener,
            args,
            exec_cmd_tx,
            exec_cmd_rx: _exec_cmd_rx,
            outbound_tx: _outbound_tx,
            outbound_rx,
            capability,
        } = client().await;

        // Takes each connection's Hello, then drops the connection, so the
        // agent reconnects.
        let server = async {
            let mut instance_ids = [None, None];
            for slot in &mut instance_ids {
                let (_sink, mut stream) = accept_encrypted(&listener).await;
                let text = stream
                    .next()
                    .await
                    .expect("a Hello")
                    .unwrap()
                    .into_text()
                    .unwrap();
                let hello: serde_json::Value = serde_json::from_str(&text).unwrap();
                assert_eq!(hello.pointer("/type"), Some(&serde_json::json!("Hello")));
                assert_eq!(
                    hello.pointer("/payload/token"),
                    Some(&serde_json::json!("token"))
                );
                *slot = hello
                    .pointer("/payload/instance_id")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned);
            }
            instance_ids
        };

        let (link, _) = crate::link::channel();
        let limits = HostLimits::default();
        let client = run_ws_client(
            &args,
            exec_cmd_tx,
            outbound_rx,
            &capability,
            &link,
            &limits,
            RunningBackups::default(),
        );
        let ids = tokio::select! { ids = server => Some(ids), _ = client => None };
        let [first, second] = ids.expect("the agent stopped before it reconnected");

        assert!(first.is_some());
        assert_eq!(first, second);
    }

    /// How long the agent took to come back after the server, on its first
    /// connection, ended it with `end`.
    async fn reconnect_delay_after(end: Message) -> Duration {
        let Client {
            listener,
            args,
            exec_cmd_tx,
            exec_cmd_rx: _exec_cmd_rx,
            outbound_tx: _outbound_tx,
            outbound_rx,
            capability,
        } = client().await;
        let (link, server_link) = crate::link::channel();

        let server = async {
            let (mut sink, mut stream) = accept_encrypted(&listener).await;
            let _hello = stream.next().await.unwrap().unwrap();
            assert!(server_link.wait_up(Duration::from_secs(5)).await);
            sink.send(end).await.unwrap();
            let ended = tokio::time::Instant::now();
            let (_sink, _stream) = accept_encrypted(&listener).await;
            ended.elapsed()
        };

        let limits = HostLimits::default();
        let client = run_ws_client(
            &args,
            exec_cmd_tx,
            outbound_rx,
            &capability,
            &link,
            &limits,
            RunningBackups::default(),
        );
        let delay = Box::pin(tokio::time::timeout(Duration::from_secs(30), async {
            tokio::select! { delay = server => Some(delay), _ = client => None }
        }))
        .await
        .expect("the agent comes back within seconds");
        delay.expect("the agent stopped instead of reconnecting")
    }

    /// The server going away to restart, whether it says so or closes the
    /// connection for it, brings the agent back as soon as it can: a backup
    /// waiting for the SSH relay waits on that reconnect.
    #[tokio::test]
    async fn a_restarting_server_is_reconnected_to_at_once() {
        let shutting_down = Message::Text(
            serde_json::to_string(&ServerToAgent::ShuttingDown)
                .unwrap()
                .into(),
        );
        let restart_close = Message::Close(Some(tungstenite::protocol::CloseFrame {
            code: CloseCode::Restart,
            reason: "server restarting".into(),
        }));

        for end in [shutting_down, restart_close] {
            let delay = Box::pin(reconnect_delay_after(end)).await;
            assert!(delay < Duration::from_secs(5), "{delay:?}");
        }
    }

    #[test]
    fn closes_for_a_restart_or_shutdown_mean_the_server_comes_back() {
        assert!(server_is_restarting(CloseCode::Restart));
        assert!(server_is_restarting(CloseCode::Away));
        assert!(!server_is_restarting(CloseCode::Normal));
        assert!(!server_is_restarting(CloseCode::from(
            CLOSE_CODE_AUTH_FAILED
        )));
    }

    /// A plain close says nothing about a restart: the connection ends
    /// without an error, and the agent reconnects on its usual backoff.
    #[tokio::test]
    async fn a_plain_close_ends_the_connection_without_an_error() {
        // Nothing is queued for the server, and no command reaches the
        // executor: the rest of the client is not needed.
        let Client {
            listener,
            args,
            exec_cmd_tx,
            outbound_rx,
            capability,
            ..
        } = client().await;

        let server = async {
            let (mut sink, mut stream) = accept_encrypted(&listener).await;
            let _hello = stream.next().await.unwrap().unwrap();
            sink.send(Message::Close(Some(tungstenite::protocol::CloseFrame {
                code: CloseCode::Normal,
                reason: "bye".into(),
            })))
            .await
            .unwrap();
            // Held until the agent has read the close.
            (sink, stream)
        };

        let client = connect_once(&args, &exec_cmd_tx, outbound_rx, &capability);
        let (result, _server) = Box::pin(tokio::time::timeout(Duration::from_secs(10), async {
            tokio::join!(client, server)
        }))
        .await
        .expect("the agent reads the close");

        assert!(result.is_ok(), "{result:?}");
    }

    /// Work waiting for the server sees the connection go down with the
    /// socket, and come up again once the agent has said Hello.
    #[tokio::test]
    async fn the_link_follows_the_connection() {
        let Client {
            listener,
            args,
            exec_cmd_tx,
            exec_cmd_rx: _exec_cmd_rx,
            outbound_tx: _outbound_tx,
            outbound_rx,
            capability,
        } = client().await;
        let (link, server_link) = crate::link::channel();

        let server = async {
            let (sink, mut stream) = accept_encrypted(&listener).await;
            let _hello = stream.next().await.unwrap().unwrap();
            assert!(server_link.wait_up(Duration::from_secs(5)).await);
            drop((sink, stream));
            // Down until the next Hello: the reconnect waits on the backoff.
            tokio::time::sleep(Duration::from_millis(200)).await;
            let down = !server_link.wait_up(Duration::ZERO).await;
            let (_sink, mut stream) = accept_encrypted(&listener).await;
            let _hello = stream.next().await.unwrap().unwrap();
            let up_again = server_link.wait_up(Duration::from_secs(5)).await;
            (down, up_again)
        };

        let limits = HostLimits::default();
        let client = run_ws_client(
            &args,
            exec_cmd_tx,
            outbound_rx,
            &capability,
            &link,
            &limits,
            RunningBackups::default(),
        );
        let states = tokio::select! { states = server => Some(states), _ = client => None };

        assert_eq!(states, Some((true, true)));
    }

    /// Messages in both directions go through the encrypted channel: the
    /// server's Ping arrives and the agent's Pong comes back.
    #[tokio::test]
    async fn the_agent_answers_over_the_encrypted_channel() {
        let Client {
            listener,
            args,
            exec_cmd_tx,
            exec_cmd_rx: _exec_cmd_rx,
            outbound_tx: _outbound_tx,
            outbound_rx,
            capability,
        } = client().await;

        let server = async {
            let (mut sink, mut stream) = accept_encrypted(&listener).await;
            let _hello = stream.next().await.unwrap().unwrap();
            let policy = stream.next().await.unwrap().unwrap().into_text().unwrap();
            let policy: AgentToServer = serde_json::from_str(&policy).unwrap();
            assert!(
                matches!(&policy, AgentToServer::HostPolicy { report } if report.policy
                    == shared::host_policy::HostPolicy::default()),
                "the host's policy follows the Hello: {policy:?}"
            );
            let ping = serde_json::to_string(&ServerToAgent::Ping).unwrap();
            sink.send(Message::Text(ping.into())).await.unwrap();
            stream.next().await.unwrap().unwrap()
        };

        let (link, _) = crate::link::channel();
        let limits = HostLimits::default();
        let client = run_ws_client(
            &args,
            exec_cmd_tx,
            outbound_rx,
            &capability,
            &link,
            &limits,
            RunningBackups::default(),
        );
        let reply = tokio::select! { reply = server => Some(reply), _ = client => None };

        assert_eq!(reply, Some(text_frame(&AgentToServer::Pong)));
    }

    #[test]
    fn a_host_without_borg_2_says_nothing_about_it() {
        let missing = shared::borg::BorgStatus::Missing {
            binary: "borg2".into(),
        };
        assert!(borg_2_report(missing).is_none());
        for found in [
            shared::borg::BorgStatus::available("2.0.0b25".to_owned()),
            shared::borg::BorgStatus::broken("borg2".to_owned(), "it does not start".to_owned()),
        ] {
            assert!(matches!(
                borg_2_report(found.clone()),
                Some(AgentToServer::Borg2Status { status }) if status == found
            ));
        }
    }

    /// An agent pinned to one key never sends its token to a server that
    /// cannot prove it holds that key.
    #[tokio::test]
    async fn a_server_with_another_key_never_sees_the_hello() {
        let Client {
            listener,
            mut args,
            exec_cmd_tx,
            exec_cmd_rx: _exec_cmd_rx,
            outbound_tx: _outbound_tx,
            outbound_rx,
            capability,
        } = client().await;
        args.key = shared::agent_channel::ChannelPrivateKey::derive(b"some other server")
            .unwrap()
            .public_key()
            .unwrap();

        let server = async {
            let (mut ws, first) = accept_first_frame(&listener).await;
            let key = crate::endpoint::test_support::server_key();
            let refused = shared::agent_channel::respond(&key, &first.into_data()).is_err();
            // It answers with a handshake of its own making instead.
            let (_, own_first) =
                shared::agent_channel::Initiator::start(&key.public_key().unwrap()).unwrap();
            let (_, reply) = shared::agent_channel::respond(&key, &own_first).unwrap();
            ws.send(Message::Binary(reply.into())).await.unwrap();
            // Whatever else arrives before the agent gives up, none of it
            // may be a message.
            let rest: Vec<Message> = ws.filter_map(|m| async { m.ok() }).collect().await;
            (refused, rest)
        };

        let client = connect_once(&args, &exec_cmd_tx, outbound_rx, &capability);
        let (result, (refused, rest)) = tokio::join!(client, server);

        assert!(refused);
        assert!(matches!(result, Err(WsError::Handshake(_))), "{result:?}");
        assert!(
            rest.iter()
                .all(|m| !matches!(m, Message::Text(_) | Message::Binary(_))),
            "{rest:?}"
        );
    }

    /// A server from before the encrypted channel reads the handshake as a
    /// malformed Hello and closes; the agent reports that as a failed
    /// handshake and sends nothing more.
    #[tokio::test]
    async fn a_server_without_the_encrypted_channel_fails_the_handshake() {
        let Client {
            listener,
            args,
            exec_cmd_tx,
            exec_cmd_rx: _exec_cmd_rx,
            outbound_tx: _outbound_tx,
            outbound_rx,
            capability,
        } = client().await;

        let server = async {
            let (mut ws, first) = accept_first_frame(&listener).await;
            ws.close(Some(tungstenite::protocol::CloseFrame {
                code: CloseCode::Policy,
                reason: "expected Hello message".into(),
            }))
            .await
            .unwrap();
            first.is_binary()
        };

        let client = connect_once(&args, &exec_cmd_tx, outbound_rx, &capability);
        let (result, first_was_binary) = tokio::join!(client, server);

        assert!(first_was_binary);
        assert!(
            matches!(&result, Err(WsError::Handshake(e)) if matches!(**e, WsChannelError::Closed)),
            "{result:?}"
        );
    }
}
