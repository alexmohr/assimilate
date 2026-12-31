// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Agent connection lifecycle: the `Hello` handshake and authentication, the
//! socket loop, reconnect catch-up and the keepalive ping.

use std::time::Duration;

use axum::extract::ws::{Message, WebSocket};
use futures_util::{Sink, Stream, StreamExt};
use shared::{
    protocol::{ServerToAgent, ServerToUi},
    time::Timestamp,
    types::SystemEventType,
};
use sqlx::PgPool;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::{
    close::{send_close, send_retry_later},
    completion::{BackupSettlement, owns_repo_progress},
    completion_budget::CompletionBudget,
    first_message::{FirstReadError, HelloFields, receive_hello},
    handle_session_message,
    session::{Session, SessionSignals, Step, write_frame},
};
use crate::{
    AppState,
    api::audit_trail::ClientIp,
    catch_up,
    db::{self, open_checks::QueuedCheck, repo_jobs::Reconnect},
    job_queue, repo_jobs,
    restore_runs::{self},
    run_dispatch::{RunOrigin, RunRequest, run_targets_sequential},
    ws::{
        pre_auth::{self, AgentAuth, AgentHostname},
        registry::{Registration, RevocationEpoch, Revoked},
        stopped_backup,
    },
};

pub(super) const PING_INTERVAL: Duration = Duration::from_secs(30);

const CHANNEL_BUFFER: usize = 32;

/// Why a `Hello` naming an unusable hostname is refused.
pub(super) const INVALID_HOSTNAME_REASON: &str = "invalid hostname";

/// Why a `Hello` whose version, commit or build time could forge a log line
/// is refused.
pub(super) const INVALID_BUILD_REASON: &str = "invalid build details";

/// The close reason an agent's connection ends with once its token is
/// regenerated or the agent deleted.
pub(super) const REVOKED_REASON: &str = "agent token revoked";

/// What an agent's `Hello` says about the process that sent it.
struct ConnectedProcess {
    instance_id: Option<String>,
    running_backups: Option<Vec<String>>,
    /// Read before the agent is registered, so whatever is sent to it on
    /// this connection is later.
    connected_at: Timestamp,
}

impl ConnectedProcess {
    fn of(hello: &HelloFields) -> Self {
        Self {
            instance_id: hello.instance_id.clone(),
            running_backups: hello.running_backups.clone(),
            connected_at: Timestamp::now(),
        }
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

/// Why too many failed authentications from one address end a connection.
pub(super) const THROTTLED_REASON: &str = "too many failed authentications, try again later";

/// Looks up the agent's token hash and verifies the presented token, unless
/// the connection's address failed too often lately. Sends a close frame on
/// any failure, and logs a system event for a wrong token. Returns the agent
/// on success.
async fn authenticate_agent<Si>(
    state: &AppState,
    client: ClientIp,
    ws_sink: &mut Si,
    hostname: AgentHostname<'_>,
    token: &str,
) -> Option<AuthenticatedAgent>
where
    Si: Sink<Message> + Unpin,
    Si::Error: std::fmt::Display,
{
    match pre_auth::authenticate(state, client, hostname, token).await {
        AgentAuth::Authenticated(agent) => Some(agent),
        AgentAuth::Refused => {
            tracing::warn!(hostname = %hostname, "invalid agent token or unknown agent");
            if let Err(e) = db::insert_system_event(
                &state.pool,
                SystemEventType::AuthFailed,
                Some(hostname.as_str()),
                &format!("Invalid token for agent '{hostname}'"),
            )
            .await
            {
                tracing::error!(error = %e, "failed to insert system event");
            }
            send_close(ws_sink, "authentication failed").await;
            None
        }
        AgentAuth::Throttled => {
            // Neither logged per attempt nor recorded: that is the flood
            // this guards against.
            tracing::debug!("agent authentication throttled for its address");
            send_retry_later(ws_sink, THROTTLED_REASON).await;
            None
        }
    }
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

pub(super) async fn handle_socket(socket: WebSocket, client: ClientIp, state: AppState) {
    let (ws_sink, ws_stream) = socket.split();
    let Some((ws_sink, ws_stream)) =
        crate::ws::channel::establish(ws_sink, ws_stream, &state.channel_keys, "agent").await
    else {
        return;
    };
    Box::pin(serve_agent(client, ws_sink, ws_stream, state)).await;
}

/// The agent connection behind [`handle_socket`]: the Hello handshake, then
/// the message loop until either side ends it. Generic over the socket's two
/// halves so tests can drive it without a network.
pub(super) async fn serve_agent<Si, St, E>(
    client: ClientIp,
    mut ws_sink: Si,
    mut ws_stream: St,
    state: AppState,
) where
    Si: Sink<Message> + Unpin,
    Si::Error: std::fmt::Display,
    St: Stream<Item = Result<Message, E>> + Unpin,
    E: std::fmt::Display + FirstReadError,
{
    let Some(hello) = receive_hello(&mut ws_sink, &mut ws_stream, &state).await else {
        return;
    };
    let reported = match AgentHostname::parse(&hello.hostname) {
        Ok(reported) => reported,
        Err(e) => {
            // The hostname itself is what is wrong, so it is left out.
            tracing::warn!(error = %e, "agent reported an invalid hostname");
            send_close(&mut ws_sink, INVALID_HOSTNAME_REASON).await;
            return;
        }
    };
    let agent_version = match hello.build_version() {
        Ok(version) => version.to_string(),
        Err(e) => {
            // What the agent sent is what is wrong, so it is left out.
            tracing::warn!(hostname = %reported, error = %e, "agent reported invalid build details");
            send_close(&mut ws_sink, INVALID_BUILD_REASON).await;
            return;
        }
    };
    // The version waits for the "agent connected" line: until the token
    // checks out it is just more text from anyone.
    tracing::info!(hostname = %reported, "agent attempting connection");

    // Taken before the token is checked: a token rotated while it is being
    // checked must not open a session.
    let since = state.registry.revocation_epoch().await;
    let Some(AuthenticatedAgent {
        id: agent_id,
        hostname,
    }) = authenticate_agent(&state, client, &mut ws_sink, reported, &hello.token).await
    else {
        return;
    };

    record_agent_seen(&state.pool, agent_id, &hello).await;
    let process = ConnectedProcess::of(&hello);

    let (outbound_tx, mut outbound_rx) = mpsc::channel::<ServerToAgent>(CHANNEL_BUFFER);
    let ping_tx = outbound_tx.clone();
    let connection_tx = outbound_tx.clone();
    let Ok(Registration {
        replaced: replaced_connection,
        revoked,
        stalled,
    }) = register_connection(&state, agent_id, since, outbound_tx, hello).await
    else {
        tracing::warn!(hostname = %hostname, "agent token was revoked while it was being checked");
        send_close(&mut ws_sink, REVOKED_REASON).await;
        return;
    };

    tracing::info!(hostname = %hostname, agent_version = %agent_version, "agent connected");

    // First, before anything new is started for the agent: what this gives up
    // on is what the previous connection left, not a catch-up run that is only
    // just being sent on this one.
    settle_previous_connection(&state, agent_id, &hostname, replaced_connection, &process).await;

    reenable_system_disabled_schedules_on_reconnect(&state, agent_id, &hostname).await;

    // After the re-enable pass, never before it: a schedule this host's outage
    // auto-disabled is only eligible for its pending catch-up once it is enabled
    // again.
    catch_up::run_catch_ups_on_reconnect(&state, agent_id, &hostname).await;

    state.ui_broadcast.send(ServerToUi::AgentConnected {
        hostname: hostname.clone(),
        agent_id,
    });

    send_reconnect_catchup(
        &state,
        &mut ws_sink,
        &hostname,
        agent_id,
        process.instance_id,
    )
    .await;

    tokio::spawn(ping_loop(ping_tx, state.shutdown_token.clone()));

    let mut session = Session::new(
        &mut ws_sink,
        &mut ws_stream,
        &mut outbound_rx,
        SessionSignals {
            shutdown: &state.shutdown_token,
            revoked: &revoked,
            stalled: &stalled,
        },
        &hostname,
    );
    let mut completions = CompletionBudget::new();
    let end = loop {
        match session.next().await {
            Step::Text(text) => {
                handle_session_message(
                    text.as_str(),
                    &hostname,
                    agent_id,
                    &state,
                    &mut completions,
                )
                .await;
            }
            Step::End(end) => break end,
        }
    };
    tracing::debug!(hostname = %hostname, ?end, "agent session ended");

    end_session(
        &state,
        agent_id,
        &hostname,
        &connection_tx,
        &revoked,
        &stalled,
    )
    .await;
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
/// a new session took its place. So does a session the registry gave up on
/// as stalled, which it unregistered as it did.
async fn end_session(
    state: &AppState,
    agent_id: i64,
    hostname: &str,
    connection_tx: &mpsc::Sender<ServerToAgent>,
    revoked: &CancellationToken,
    stalled: &CancellationToken,
) {
    let ended = if revoked.is_cancelled() {
        !state.registry.is_connected(agent_id).await
    } else {
        state
            .registry
            .unregister_if_current(agent_id, connection_tx)
            .await
            || (stalled.is_cancelled() && !state.registry.is_connected(agent_id).await)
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
            let unsent = state.repo_lock.jobs().unsent_runs(agent_id);
            job_queue::reports::keep_waiting(&state.pool, agent_id, &unsent).await;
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

/// Settles what the agent's previous connection left in flight, from how this
/// connection replaces it: a different process replacing a still-open
/// connection, or one that restarted after it closed, leaves backups that will
/// never report back.
async fn settle_previous_connection(
    state: &AppState,
    agent_id: i64,
    hostname: &str,
    replaced_connection: bool,
    process: &ConnectedProcess,
) {
    let instance_id = process.instance_id.as_deref();
    let previous_instance = state.registry.last_instance(agent_id).await;
    let restarted = state.registry.record_instance(agent_id, instance_id).await;
    // The same process replacing a connection the server had not seen close
    // yet (its socket was cut by a proxy restart) is still running its
    // backups, and its reports arrive on this connection.
    let same_process = instance_id.is_some() && previous_instance.as_deref() == instance_id;
    if replaced_connection && !same_process {
        abandon_stale_operations_on_reconnect(state, agent_id, hostname).await;
    } else if restarted {
        abandon_backups_of_previous_instance(state, agent_id, hostname).await;
    } else if let Some(running) = &process.running_backups {
        // The same process is back (or the server restarted and cannot tell
        // which process it last saw): what it no longer holds is over.
        crate::stale_runs::reconcile_on_reconnect(state, agent_id, running).await;
    }
    let new_process = (replaced_connection && !same_process) || restarted;
    let reconnect = Reconnect {
        at: process.connected_at,
        new_process,
        instance: instance_id,
        running: process.running_backups.as_deref(),
    };
    repo_jobs::settle_reconnect(&state.pool, agent_id, reconnect).await;
    if new_process {
        state
            .registry
            .forget_results_of_other_instances(agent_id, instance_id)
            .await;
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
    write_frame(ws_sink, Message::Text(json.into()))
        .await
        .is_ok()
}

/// Writes `msg` to the agent, with the job it hands over on record.
async fn send_job<Si>(
    state: &AppState,
    ws_sink: &mut Si,
    agent_id: i64,
    instance_id: Option<&str>,
    msg: &ServerToAgent,
) -> bool
where
    Si: Sink<Message> + Unpin,
{
    let job = repo_jobs::record(&state.pool, agent_id, instance_id, msg).await;
    let sent = send_ws_message(ws_sink, msg).await;
    if !sent {
        repo_jobs::forget(&state.pool, agent_id, job).await;
    }
    sent
}

/// Catches the agent up on state it may have missed while offline: pushes a
/// fresh config, notifies it of any backups the user cancelled while it was
/// disconnected, re-triggers any backup runs a person queued (via "Run
/// now") that were never dispatched, and settles and hands over its restores.
pub(super) async fn send_reconnect_catchup<Si>(
    state: &AppState,
    ws_sink: &mut Si,
    hostname: &str,
    agent_id: i64,
    instance_id: Option<String>,
) where
    Si: Sink<Message> + Unpin,
{
    let message = crate::borg_2::config_message(
        &state.pool,
        &state.registry,
        &state.encryption_key,
        agent_id,
    );
    match message.await {
        Ok(config) => {
            if !send_ws_message(ws_sink, &config).await {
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
            if !send_job(state, ws_sink, agent_id, instance_id.as_deref(), &msg).await {
                tracing::warn!(
                    hostname = %hostname,
                    repo_id,
                    "failed to notify agent of cancelled backup on reconnect"
                );
            }
        }
    }

    close_runs_of_deleted_schedules(state, hostname, agent_id).await;

    // Execute any pending backup runs a person asked for ("Run now") while
    // this agent was offline. The backup_report is already in the DB as 'pending'
    // and will be updated to 'started' when the agent reports BackupStarted.
    // Runs the server started itself (scheduled runs and catch-ups) are left
    // out: one per missed occurrence would stack up here, and what a missed
    // occurrence runs is the catch-up's to decide - see `crate::catch_up`.
    hand_over_pending_runs(state, hostname, agent_id).await;
    hand_over_queued_checks(state, hostname, agent_id).await;

    // After the config push above: the agent needs the repo's config to run
    // a restore handed to it.
    spawn_restore_catchup(state, agent_id, hostname, instance_id);
}

/// Hands the agent the runs a person queued for it while it was away, through
/// the job queue, so that they wait for their turn and their repository.
///
/// One the queue knows of already is left to it: it still waits there, or the
/// dispatch it belongs to gets to it once the hosts before it are done.
async fn hand_over_pending_runs(state: &AppState, hostname: &str, agent_id: i64) {
    let runs = match db::dispatch::runs_queued_by_hand(&state.pool, agent_id).await {
        Ok(runs) => runs,
        Err(e) => {
            tracing::error!(
                hostname = %hostname,
                error = %e,
                "failed to look up the runs queued for the agent on reconnect"
            );
            return;
        }
    };
    let in_queue = state.repo_lock.jobs().unsent_runs(agent_id);
    for run in runs {
        let db::dispatch::QueuedRun {
            repo_id,
            schedule_id,
            run_id,
        } = run;
        if in_queue
            .iter()
            .any(|(queued, repo)| *repo == repo_id && *queued == run_id)
        {
            continue;
        }
        let target = db::ScheduleRunTarget {
            agent_id,
            hostname: hostname.to_owned(),
        };
        queue_pending_run(state, target, repo_id, schedule_id, run_id).await;
    }
}

/// Starts the checks and verifies a person asked for while the agent was away.
/// Always through the job queue, which waits for their results.
async fn hand_over_queued_checks(state: &AppState, hostname: &str, agent_id: i64) {
    let in_queue = state.repo_lock.jobs().runs_of(agent_id);
    for check in crate::open_checks::queued_for_agent(&state.pool, agent_id).await {
        let QueuedCheck {
            run_id,
            repo_id,
            schedule_id,
        } = check;
        if in_queue.contains(&(run_id.clone(), repo_id)) {
            continue;
        }
        let target = db::ScheduleRunTarget {
            agent_id,
            hostname: hostname.to_owned(),
        };
        queue_pending_run(state, target, repo_id, schedule_id, run_id).await;
    }
}

/// Starts a run a person had queued again, through the job queue.
pub(super) async fn queue_pending_run(
    state: &AppState,
    target: db::ScheduleRunTarget,
    repo_id: i64,
    schedule_id: i64,
    run_id: String,
) {
    let schedule = match db::get_schedule_by_id(&state.pool, schedule_id).await {
        Ok(schedule) => schedule,
        Err(e) => {
            tracing::error!(
                hostname = %target.hostname,
                schedule_id,
                error = %e,
                "failed to load the schedule of a pending run on reconnect"
            );
            return;
        }
    };
    let request = RunRequest {
        repo_ids: vec![shared::types::RepoId(repo_id)],
        schedule_type: schedule.schedule_type,
        schedule_id,
        cron_expression: schedule.cron_expression,
        now: Timestamp::now(),
        run_id,
        origin: RunOrigin::Manual,
    };
    state
        .background_task_tracker
        .spawn_tracked(run_targets_sequential(state.clone(), vec![target], request));
}

/// Fails the runs a person queued whose schedule was deleted while the agent
/// was away. Sent without a schedule, the agent would run them with the
/// settings of whichever schedule its config lists first.
async fn close_runs_of_deleted_schedules(state: &AppState, hostname: &str, agent_id: i64) {
    let repo_ids = match db::fail_queued_backups_without_schedule(&state.pool, agent_id).await {
        Ok(repo_ids) => repo_ids,
        Err(e) => {
            tracing::error!(
                hostname = %hostname,
                error = %e,
                "failed to close queued runs of deleted schedules on reconnect"
            );
            return;
        }
    };
    for repo_id in repo_ids {
        tracing::warn!(
            hostname = %hostname,
            repo_id,
            "not sending a queued backup on reconnect: its schedule was deleted"
        );
        // Not while another backup runs there: that one's progress and
        // whoever waits on it would be told it had ended.
        if owns_repo_progress(state, repo_id, BackupSettlement::Corrected).await {
            stopped_backup::announce_stopped(state, agent_id, repo_id, None).await;
        }
    }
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
