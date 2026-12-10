// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Agent connection lifecycle: the `Hello` handshake and authentication, the
//! socket loop, reconnect catch-up and the keepalive ping.

use std::time::Duration;

use axum::extract::ws::{CloseFrame, Message, WebSocket};
use futures_util::{Sink, SinkExt, Stream, StreamExt};
use shared::{
    protocol::{AgentToServer, ServerToAgent, ServerToUi},
    time::Timestamp,
    types::SystemEventType,
};
use sqlx::PgPool;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::handle_agent_message;
use crate::{
    AppState, catch_up, config_assembler, db,
    restore_runs::{self},
    ws::{
        registry::{Registration, RevocationEpoch, Revoked},
        stopped_backup,
    },
};

const PING_INTERVAL: Duration = Duration::from_secs(30);

const CHANNEL_BUFFER: usize = 32;

/// The close reason an agent's connection ends with once its token is
/// regenerated or the agent deleted.
pub(super) const REVOKED_REASON: &str = "agent token revoked";

#[derive(sqlx::FromRow)]
#[allow(
    clippy::struct_field_names,
    reason = "these are distinct foreign-key/identifier columns from the backup_reports table, \
              not a repeated affix to strip"
)]
struct PendingBackupRow {
    repo_id: i64,
    schedule_id: Option<i64>,
    run_id: Option<String>,
}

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
    pub(super) snapshot_tools: Vec<shared::snapshot::FsSnapshotKind>,
    pub(super) borg: Option<shared::borg::BorgStatus>,
}

/// What an agent opens a connection with.
pub(super) enum FirstMessage {
    /// An agent with a token.
    Hello(HelloFields),
    /// A host trading an enrollment token for one.
    Enroll(super::enroll::EnrollRequest),
}

pub(super) async fn read_first_message<St, E>(ws_stream: &mut St) -> Option<FirstMessage>
where
    St: Stream<Item = Result<Message, E>> + Unpin,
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
                borg,
            }) => Some(FirstMessage::Hello(HelloFields {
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
                borg,
            })),
            Ok(AgentToServer::Enroll {
                hostname,
                domain,
                enrollment_token,
            }) => Some(FirstMessage::Enroll(super::enroll::EnrollRequest {
                hostname,
                domain,
                enrollment_token,
            })),
            Ok(_) | Err(_) => None,
        },
        Some(
            Ok(Message::Close(_) | Message::Binary(_) | Message::Ping(_) | Message::Pong(_))
            | Err(_),
        )
        | None => None,
    }
}

pub(super) async fn send_close<Si>(ws_sink: &mut Si, reason: &'static str)
where
    Si: Sink<Message> + Unpin,
    Si::Error: std::fmt::Display,
{
    let close = Message::Close(Some(CloseFrame {
        code: 4001,
        reason: reason.into(),
    }));
    if let Err(e) = ws_sink.send(close).await {
        tracing::debug!(error = %e, "ws send failed");
    }
}

/// The agent a presented token belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AuthenticatedAgent {
    pub(crate) id: i64,
    /// The hostname the agent is registered under. It can differ in case from
    /// the one the agent reported, and is the one the rest of the server
    /// knows the agent by.
    pub(crate) hostname: String,
}

/// Verifies `token` against every agent registered under `hostname`, compared
/// case-insensitively, and returns the one it matches, if any.
///
/// More than one agent can share a hostname (agents in different domains),
/// and a connecting agent only ever reports its OS hostname -- never which
/// domain it belongs to -- so the presented token, not the hostname alone,
/// is what identifies which specific agent this connection is for.
///
/// A token a deploy left pending is accepted beside the agent's current one,
/// and the first connection that presents it makes it the agent's only token.
pub(crate) async fn verify_agent_token(
    pool: &PgPool,
    hostname: &str,
    token: &str,
) -> Option<AuthenticatedAgent> {
    let candidates = db::get_agent_token_hashes(pool, hostname).await.ok()?;
    for candidate in candidates {
        let agent = AuthenticatedAgent {
            id: candidate.id,
            hostname: candidate.hostname,
        };
        if token_matches(token, candidate.agent_token_hash).await {
            return Some(agent);
        }
        let Some(pending) = candidate.pending_token_hash else {
            continue;
        };
        if token_matches(token, pending.clone()).await {
            if let Err(e) = db::promote_pending_agent_token(pool, agent.id, &pending).await {
                tracing::warn!(hostname = %agent.hostname, error = %e, "failed to retire the agent's previous token");
            }
            return Some(agent);
        }
    }
    None
}

/// Whether `token` hashes to `hash`, checked off the async executor.
async fn token_matches(token: &str, hash: String) -> bool {
    let token = token.to_owned();
    tokio::task::spawn_blocking(move || bcrypt::verify(&token, &hash))
        .await
        .unwrap_or(Ok(false))
        .unwrap_or(false)
}

/// Looks up the agent's token hash and verifies the presented token.
/// Sends a close frame and logs a system event on any failure. Returns the
/// agent on success.
pub(super) async fn authenticate_agent<Si>(
    pool: &PgPool,
    ws_sink: &mut Si,
    hostname: &str,
    token: &str,
) -> Option<AuthenticatedAgent>
where
    Si: Sink<Message> + Unpin,
    Si::Error: std::fmt::Display,
{
    let Some(agent) = verify_agent_token(pool, hostname, token).await else {
        tracing::warn!(hostname = %hostname, "invalid agent token or unknown agent");
        if let Err(e) = db::insert_system_event(
            pool,
            SystemEventType::AuthFailed,
            Some(hostname),
            &format!("Invalid token for agent '{hostname}'"),
        )
        .await
        {
            tracing::error!(error = %e, "failed to insert system event");
        }
        send_close(ws_sink, "authentication failed").await;
        return None;
    };

    Some(agent)
}

/// Records that the agent just connected, and the build it runs.
pub(super) async fn record_agent_seen(pool: &PgPool, agent_id: i64, hello: &HelloFields) {
    if let Err(e) = db::update_last_seen_and_version(
        pool,
        agent_id,
        &hello.agent_version,
        hello.agent_git_sha.as_deref(),
        hello.agent_build_time.as_deref(),
        hello
            .agent_commit_count
            .map(|n| i32::try_from(n).unwrap_or(i32::MAX)),
    )
    .await
    {
        tracing::error!(hostname = %hello.hostname, error = %e, "failed to update last_seen_at");
    }
}

pub(super) async fn handle_socket(socket: WebSocket, state: AppState) {
    let (ws_sink, ws_stream) = socket.split();
    let Some((ws_sink, ws_stream)) =
        crate::ws::channel::establish(ws_sink, ws_stream, &state.channel_keys, "agent").await
    else {
        return;
    };
    Box::pin(serve_agent(ws_sink, ws_stream, state)).await;
}

/// The agent connection behind [`handle_socket`]: the Hello handshake, then
/// the message loop until either side ends it. Generic over the socket's two
/// halves so tests can drive it without a network.
pub(super) async fn serve_agent<Si, St, E>(mut ws_sink: Si, mut ws_stream: St, state: AppState)
where
    Si: Sink<Message> + Unpin,
    Si::Error: std::fmt::Display,
    St: Stream<Item = Result<Message, E>> + Unpin,
    E: std::fmt::Display,
{
    let hello = match read_first_message(&mut ws_stream).await {
        Some(FirstMessage::Hello(hello)) => hello,
        Some(FirstMessage::Enroll(request)) => {
            super::enroll::handle_enroll(&mut ws_sink, &state, request).await;
            return;
        }
        None => {
            send_close(&mut ws_sink, "expected Hello message").await;
            return;
        }
    };
    tracing::info!(
        hostname = %hello.hostname,
        agent_version = %hello.agent_version,
        "agent attempting connection"
    );

    // Taken before the token is checked: a token rotated while it is being
    // checked must not open a session.
    let since = state.registry.revocation_epoch().await;
    let Some(AuthenticatedAgent {
        id: agent_id,
        hostname,
    }) = authenticate_agent(&state.pool, &mut ws_sink, &hello.hostname, &hello.token).await
    else {
        return;
    };

    record_agent_seen(&state.pool, agent_id, &hello).await;
    let instance_id = hello.instance_id.clone();

    let (outbound_tx, mut outbound_rx) = mpsc::channel::<ServerToAgent>(CHANNEL_BUFFER);
    let ping_tx = outbound_tx.clone();
    let connection_tx = outbound_tx.clone();
    let Ok(Registration {
        replaced: replaced_connection,
        revoked,
    }) = register_connection(&state, agent_id, since, outbound_tx, hello).await
    else {
        tracing::warn!(hostname = %hostname, "agent token was revoked while it was being checked");
        send_close(&mut ws_sink, REVOKED_REASON).await;
        return;
    };

    tracing::info!(hostname = %hostname, "agent connected");

    reenable_system_disabled_schedules_on_reconnect(&state, agent_id, &hostname).await;

    // After the re-enable pass, never before it: a schedule this host's outage
    // auto-disabled is only eligible for its pending catch-up once it is enabled
    // again.
    catch_up::run_catch_ups_on_reconnect(&state, agent_id, &hostname).await;

    let restarted = state
        .registry
        .record_instance(agent_id, instance_id.as_deref())
        .await;
    if replaced_connection {
        abandon_stale_operations_on_reconnect(&state, agent_id, &hostname).await;
    } else if restarted {
        abandon_backups_of_previous_instance(&state, agent_id, &hostname).await;
    }

    state.ui_broadcast.send(ServerToUi::AgentConnected {
        hostname: hostname.clone(),
        agent_id,
    });

    send_reconnect_catchup(&state, &mut ws_sink, &hostname, agent_id, instance_id).await;

    tokio::spawn(ping_loop(ping_tx, state.shutdown_token.clone()));

    loop {
        tokio::select! {
            outbound = outbound_rx.recv() => {
                let Some(msg) = outbound else { break };
                let Ok(json) = serde_json::to_string(&msg) else { continue };
                if ws_sink.send(Message::Text(json.into())).await.is_err() {
                    break;
                }
            }
            inbound = ws_stream.next() => {
                match inbound {
                    Some(Ok(Message::Text(text))) => {
                        handle_agent_message(text.as_str(), &hostname, agent_id, &state).await;
                    }
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Err(e)) => {
                        tracing::warn!(hostname = %hostname, error = %e, "ws read error");
                        break;
                    }
                    Some(Ok(Message::Ping(_) | Message::Pong(_) | Message::Binary(_))) => {}
                }
            }
            () = state.shutdown_token.cancelled() => {
                tracing::debug!(hostname = %hostname, "shutdown, closing agent connection");
                break;
            }
            () = revoked.cancelled() => {
                tracing::info!(hostname = %hostname, "agent token revoked, closing connection");
                send_close(&mut ws_sink, REVOKED_REASON).await;
                break;
            }
        }
    }

    end_session(&state, agent_id, &hostname, &connection_tx, &revoked).await;
}

/// Registers the connection an agent opened with `hello`, unless its token
/// was revoked after `since`, and records what the Hello says its host can
/// do.
async fn register_connection(
    state: &AppState,
    agent_id: i64,
    since: RevocationEpoch,
    sender: mpsc::Sender<ServerToAgent>,
    hello: HelloFields,
) -> Result<Registration, Revoked> {
    let registration = state
        .registry
        .register_authenticated(
            agent_id,
            since,
            sender,
            hello.supports_restart,
            hello.restart_unavailable_reason,
            hello.instance_id,
        )
        .await?;
    state
        .registry
        .set_snapshot_tools(agent_id, hello.snapshot_tools)
        .await;
    state.registry.set_borg(agent_id, hello.borg).await;
    Ok(registration)
}

/// Tears down an agent's registration once its session ends, unless the agent
/// has already reconnected: a session left over from before the agent's host
/// rebooted ends long after its replacement registered, and must not report
/// the live agent as disconnected. A revoked session already left the
/// registry when it was revoked, so it reports the agent disconnected unless
/// a new session took its place.
async fn end_session(
    state: &AppState,
    agent_id: i64,
    hostname: &str,
    connection_tx: &mpsc::Sender<ServerToAgent>,
    revoked: &CancellationToken,
) {
    let ended = if revoked.is_cancelled() {
        !state.registry.is_connected(agent_id).await
    } else {
        state
            .registry
            .unregister_if_current(agent_id, connection_tx)
            .await
    };
    if !ended {
        tracing::info!(
            hostname = %hostname,
            "stale agent connection closed after the agent reconnected"
        );
        return;
    }
    let cleared = state.repo_op_tracker.clear_for_agent(agent_id).await;
    for repo_id in cleared {
        state.ui_broadcast.send(ServerToUi::RepoOpChanged {
            repo_id,
            op: state.repo_op_tracker.get(repo_id).await,
        });
    }
    state.ui_broadcast.send(ServerToUi::AgentDisconnected {
        hostname: hostname.to_owned(),
        agent_id,
    });
    tracing::info!(hostname = %hostname, "agent disconnected");
}

/// Called right after [`AgentRegistry::register`] reports that this
/// connection replaced an already-registered one for the same hostname. The
/// previous session is gone for good, so any backup it had in flight (on any
/// repo, not just whatever this new connection does next) is abandoned:
///
/// - Marks the stale `backup_reports` rows `failed` (already visible on the
///   dashboard's Needs Attention panel via the existing `backup_failed`
///   finding, and in the activity log - no separate alerting needed).
/// - Publishes a failure to the completion bus for each affected repo, so a
///   scheduler task still parked in `wait_for_completion` for the old
///   session wakes up immediately instead of waiting forever. Without this,
///   `AgentRegistry::is_connected` can't tell the new session apart from the
///   old one (same hostname key), so the connectivity poll in
///   `wait_for_completion` never notices anything is wrong - the task keeps
///   holding its `RepoLock` guard indefinitely, which can wedge the entire
///   scheduler (`tick()` awaits each due schedule's dispatch in turn) even
///   for repos this agent has nothing to do with.
async fn abandon_stale_operations_on_reconnect(state: &AppState, agent_id: i64, hostname: &str) {
    match db::fail_started_backups_for_agent_reconnect(&state.pool, agent_id, hostname).await {
        Ok(repo_ids) => {
            for repo_id in repo_ids {
                tracing::warn!(
                    hostname = %hostname,
                    repo_id,
                    "agent reconnected while a backup for this repo was still in flight; \
                     abandoning it"
                );
                stopped_backup::announce_stopped(state, agent_id, repo_id, None).await;
            }
        }
        Err(e) => {
            tracing::error!(
                hostname = %hostname,
                error = %e,
                "failed to abandon stale in-flight backups on agent reconnect"
            );
        }
    }
}

/// Called when an agent connects as a different process than it last did,
/// after its previous connection had already closed (the agent was stopped
/// or restarted). A backup that process was running died with it and will
/// never report back, so it is marked failed and its end announced - without
/// this it stays "in progress" forever, and a cancel finds nothing to stop.
/// Runs that had not started yet are left for the reconnect catch-up to hand
/// to the new process.
async fn abandon_backups_of_previous_instance(state: &AppState, agent_id: i64, hostname: &str) {
    match db::fail_started_backups_for_agent_restart(&state.pool, agent_id, hostname).await {
        Ok(abandoned) => {
            for backup in abandoned {
                tracing::warn!(
                    hostname = %hostname,
                    repo_id = backup.repo_id,
                    "agent restarted while a backup for this repo was running; abandoning it"
                );
                stopped_backup::announce_stopped(
                    state,
                    agent_id,
                    backup.repo_id,
                    backup.schedule_id,
                )
                .await;
            }
        }
        Err(e) => {
            tracing::error!(
                hostname = %hostname,
                error = %e,
                "failed to abandon the previous agent process's backups"
            );
        }
    }
}

/// Called on every successful agent connection. If the scheduler had auto-disabled
/// any schedule this agent targets after repeated unreachable-agent failures (see
/// `scheduler::record_schedule_failure_once`), re-enables it and makes it due again
/// immediately, so backups resume on their own instead of staying off until a human
/// notices and flips the switch back on. Never touches a schedule a human or quota
/// enforcement disabled for an unrelated reason.
///
/// Considers a candidate schedule on *any* of its targets reconnecting, not just the
/// one `auto_disabled_by_agent_id` happens to name (see
/// [`db::list_auto_disabled_schedule_ids_for_agent`]'s doc comment for why), but only
/// actually re-enables it once every one of its targets is currently connected -
/// `auto_disabled_by_agent_id` alone isn't enough to know that, since it only names
/// whichever target happened to be first-recorded on the disabling tick, not every
/// target that contributed to the (schedule-wide) failure streak.
pub(super) async fn reenable_system_disabled_schedules_on_reconnect(
    state: &AppState,
    agent_id: i64,
    hostname: &str,
) {
    let candidates =
        match db::list_auto_disabled_schedule_ids_for_agent(&state.pool, agent_id).await {
            Ok(ids) => ids,
            Err(e) => {
                tracing::error!(
                    hostname = %hostname,
                    error = %e,
                    "failed to list auto-disabled schedules on agent reconnect"
                );
                return;
            }
        };
    if candidates.is_empty() {
        return;
    }

    // A multi-target schedule's auto_disabled_by_agent_id only ever names whichever
    // target happened to be first-recorded on the disabling tick, not every target
    // that contributed to the (schedule-wide) failure streak. Re-enabling here
    // unconditionally could resume a schedule whose *other* target is still fully
    // unreachable, reproducing the same unbounded-retry problem for that target - so
    // only actually re-enable a candidate once every one of its targets is currently
    // connected, not just this reconnecting one.
    let targets_by_schedule =
        match db::get_schedule_target_agent_ids_by_schedule(&state.pool, &candidates).await {
            Ok(m) => m,
            Err(e) => {
                tracing::error!(
                    hostname = %hostname,
                    error = %e,
                    "failed to look up target agents for auto-disabled schedules"
                );
                return;
            }
        };
    let mut safe_to_reenable = Vec::with_capacity(candidates.len());
    for schedule_id in candidates {
        let targets = targets_by_schedule
            .get(&schedule_id)
            .map_or(&[][..], |v| v.as_slice());
        let mut all_connected = true;
        for target_agent_id in targets {
            if !state.registry.is_connected(*target_agent_id).await {
                all_connected = false;
                break;
            }
        }
        if all_connected {
            safe_to_reenable.push(schedule_id);
        } else {
            tracing::info!(
                hostname = %hostname,
                schedule_id,
                "not re-enabling on reconnect - at least one other target of this schedule is \
                 still unreachable"
            );
        }
    }
    if safe_to_reenable.is_empty() {
        return;
    }

    match db::reenable_specific_schedules(&state.pool, &safe_to_reenable, Timestamp::now()).await {
        Ok(schedule_ids) if !schedule_ids.is_empty() => {
            tracing::info!(
                hostname = %hostname,
                ?schedule_ids,
                "agent reconnected; re-enabling schedules that were auto-disabled while it was \
                 unreachable"
            );
            let msg = format!(
                "{} schedule(s) re-enabled now that agent '{hostname}' reconnected: {:?}",
                schedule_ids.len(),
                schedule_ids
            );
            if let Err(e) = db::insert_system_event(
                &state.pool,
                SystemEventType::ScheduleReenabled,
                Some(hostname),
                &msg,
            )
            .await
            {
                tracing::error!(
                    hostname = %hostname,
                    error = %e,
                    "failed to record schedule-reenabled system event"
                );
            }
            state.ui_broadcast.send(ServerToUi::DataChanged);
        }
        Ok(_) => {}
        Err(e) => {
            tracing::error!(
                hostname = %hostname,
                error = %e,
                "failed to re-enable auto-disabled schedules on agent reconnect"
            );
        }
    }
}

pub(super) async fn send_ws_message<Si, M>(ws_sink: &mut Si, msg: &M) -> bool
where
    Si: Sink<Message> + Unpin,
    M: serde::Serialize,
{
    let Ok(json) = serde_json::to_string(msg) else {
        return false;
    };
    ws_sink.send(Message::Text(json.into())).await.is_ok()
}

/// Catches the agent up on state it may have missed while offline: pushes a
/// fresh config, notifies it of any backups the user cancelled while it was
/// disconnected, re-triggers any backup runs that were queued (e.g. via
/// "Run Now") but never dispatched, and settles and hands over its restores.
pub(super) async fn send_reconnect_catchup<Si>(
    state: &AppState,
    ws_sink: &mut Si,
    hostname: &str,
    agent_id: i64,
    instance_id: Option<String>,
) where
    Si: Sink<Message> + Unpin,
{
    match config_assembler::assemble_config(&state.pool, &state.encryption_key, agent_id).await {
        Ok(config) => {
            if !send_ws_message(ws_sink, &ServerToAgent::ConfigUpdate(Box::new(config))).await {
                tracing::debug!(hostname = %hostname, "ws send failed");
            }
        }
        Err(e) => {
            tracing::error!(
                hostname = %hostname,
                error = %e,
                "failed to assemble config on connect"
            );
        }
    }

    // If the user cancelled a backup while this agent was offline, notify the
    // agent now so it can kill the corresponding borg process.
    if let Ok(rows) = sqlx::query_scalar!(
        "SELECT DISTINCT repo_id FROM backup_reports WHERE agent_id = $1 AND status = 'cancelled' \
         AND NOT cancellation_acknowledged",
        agent_id,
    )
    .fetch_all(&state.pool)
    .await
    {
        for repo_id in rows {
            let msg = ServerToAgent::CancelBackup {
                repo_id: shared::types::RepoId(repo_id),
            };
            if !send_ws_message(ws_sink, &msg).await {
                tracing::warn!(
                    hostname = %hostname,
                    repo_id,
                    "failed to notify agent of cancelled backup on reconnect"
                );
            }
        }
    }

    // Execute any pending backup runs that were triggered (e.g. "Run Now") while
    // this agent was offline. The backup_report is already in the DB as 'pending'
    // and will be updated to 'started' when the agent reports BackupStarted.
    if let Ok(rows) = sqlx::query_as!(
        PendingBackupRow,
        "SELECT repo_id, schedule_id, run_id FROM backup_reports WHERE agent_id = $1 AND status = \
         'pending' ORDER BY started_at ASC",
        agent_id,
    )
    .fetch_all(&state.pool)
    .await
    {
        for row in rows {
            let PendingBackupRow {
                repo_id,
                schedule_id,
                run_id,
            } = row;
            let msg = ServerToAgent::RunBackupNow {
                repo_id: shared::types::RepoId(repo_id),
                schedule_id,
                request_id: None,
                run_id,
            };
            if send_ws_message(ws_sink, &msg).await {
                tracing::info!(
                    hostname = %hostname,
                    repo_id,
                    schedule_id,
                    "sent pending RunBackupNow on reconnect"
                );
            } else {
                tracing::warn!(
                    hostname = %hostname,
                    repo_id,
                    "failed to send pending RunBackupNow on reconnect"
                );
            }
        }
    }

    // After the config push above: the agent needs the repo's config to run
    // a restore handed to it.
    spawn_restore_catchup(state, agent_id, hostname, instance_id);
}

/// Catches a newly connected agent up on its restores, in the background:
/// the restores go out through the connection's outbound channel, which
/// only the connection's own loop drains.
pub(super) fn spawn_restore_catchup(
    state: &AppState,
    agent_id: i64,
    hostname: &str,
    instance_id: Option<String>,
) {
    let task_state = state.clone();
    let hostname = hostname.to_owned();
    state.background_task_tracker.spawn_tracked(async move {
        if let Err(e) = restore_runs::on_agent_connected(
            &task_state,
            agent_id,
            &hostname,
            instance_id.as_deref(),
        )
        .await
        {
            tracing::error!(
                hostname = %hostname,
                error = %e,
                "failed to catch the agent up on restores"
            );
        }
    });
}

pub(super) async fn ping_loop(
    sender: mpsc::Sender<ServerToAgent>,
    shutdown_token: CancellationToken,
) {
    let mut interval = tokio::time::interval(PING_INTERVAL);
    loop {
        tokio::select! {
            biased;
            () = shutdown_token.cancelled() => return,
            _ = interval.tick() => {}
        }
        if sender.send(ServerToAgent::Ping).await.is_err() {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use sqlx::PgPool;

    use super::verify_agent_token;
    use crate::db;

    const CURRENT: &str = "the-running-agents-token";
    const STAGED: &str = "the-token-a-deploy-installs";

    async fn agent_with_a_staged_token(pool: &PgPool) -> i64 {
        let current = bcrypt::hash(CURRENT, 4).expect("hash");
        let agent = db::insert_agent(pool, "staged-host", None, &current, None, None)
            .await
            .expect("insert agent");
        let staged = bcrypt::hash(STAGED, 4).expect("hash");
        db::set_pending_agent_token(pool, agent.id, &staged)
            .await
            .expect("stage token");
        agent.id
    }

    /// While a deploy is under way the running agent keeps connecting with the
    /// token it has, and the staged token is not yet the only one.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn the_current_token_works_while_a_staged_one_waits(pool: PgPool) {
        let id = agent_with_a_staged_token(&pool).await;

        let agent = verify_agent_token(&pool, "staged-host", CURRENT).await;

        assert_eq!(agent.map(|a| a.id), Some(id));
        let candidates = db::get_agent_token_hashes(&pool, "staged-host")
            .await
            .expect("candidates");
        assert!(
            candidates
                .first()
                .is_some_and(|c| c.pending_token_hash.is_some()),
            "the staged token still waits for the deployed agent"
        );
        assert!(
            verify_agent_token(&pool, "staged-host", "a-guess")
                .await
                .is_none()
        );
    }

    /// The deployed agent's first connection with the staged token makes it
    /// the agent's only token: the one it replaced stops working.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn the_first_connection_with_the_staged_token_retires_the_old_one(pool: PgPool) {
        let id = agent_with_a_staged_token(&pool).await;

        let agent = verify_agent_token(&pool, "staged-host", STAGED).await;

        assert_eq!(agent.map(|a| a.id), Some(id));
        assert!(
            verify_agent_token(&pool, "staged-host", CURRENT)
                .await
                .is_none(),
            "the replaced token no longer authenticates"
        );
        assert_eq!(
            verify_agent_token(&pool, "staged-host", STAGED)
                .await
                .map(|a| a.id),
            Some(id)
        );
    }

    /// The staged token is the one the deployed agent holds, so it is let in
    /// even when the database refuses to retire the old one; the next
    /// connection tries again.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn the_staged_token_works_when_the_old_one_cannot_be_retired(pool: PgPool) {
        let id = agent_with_a_staged_token(&pool).await;
        sqlx::query!(
            "ALTER TABLE agents ADD CONSTRAINT keep_pending_tokens CHECK (pending_token_hash IS \
             NOT NULL) NOT VALID"
        )
        .execute(&pool)
        .await
        .expect("add constraint");

        let agent = verify_agent_token(&pool, "staged-host", STAGED).await;

        assert_eq!(agent.map(|a| a.id), Some(id));
        assert_eq!(
            verify_agent_token(&pool, "staged-host", CURRENT)
                .await
                .map(|a| a.id),
            Some(id),
            "the old token was not retired"
        );
    }
}
