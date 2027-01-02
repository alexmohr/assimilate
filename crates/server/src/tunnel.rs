// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use std::{
    collections::HashMap,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::{Arc, OnceLock},
    time::Duration,
};

use russh::{
    Channel, client,
    keys::{HashAlg, PublicKeyOrCertificate},
};
use shared::protocol::{ServerToUi, TunnelStatus};
use sqlx::PgPool;
use tokio::{
    io::copy_bidirectional,
    net::TcpStream,
    sync::{Notify, RwLock},
};
use tokio_util::sync::CancellationToken;
use tracing::{error, warn};

use crate::{db, ws::ui_broadcast::UiBroadcast};

/// Replace an unspecified IP (0.0.0.0 / ::) with the loopback address.
#[must_use]
pub fn tunnel_target_addr(bind_addr: SocketAddr) -> SocketAddr {
    if !bind_addr.ip().is_unspecified() {
        return bind_addr;
    }

    let ip = match bind_addr.ip() {
        IpAddr::V4(_) => IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V6(_) => IpAddr::V6(Ipv6Addr::LOCALHOST),
    };
    SocketAddr::new(ip, bind_addr.port())
}

/// Handles SSH channel open requests for forwarded TCP/IP connections in a reverse tunnel.
pub struct TunnelSshHandler {
    /// Address to forward connections to on the server side.
    pub server_addr: SocketAddr,
    /// Broadcast channel for UI status updates.
    pub ui_broadcast: UiBroadcast,
    /// Agent this tunnel belongs to.
    pub agent_id: i64,
    /// Expected SSH host key fingerprint, if pinned.
    pub expected_host_key: Option<String>,
    /// What the host presented, once it is refused for not being the pinned
    /// key: the connection error alone does not say.
    pub refused_host_key: Arc<OnceLock<String>>,
}

/// How a host key that is refused is named to an admin: by its fingerprint.
fn describe_host_key(offered: &PublicKeyOrCertificate) -> String {
    crate::ssh::plain_host_key(offered).map_or_else(
        || "a host certificate, which is not supported".to_owned(),
        |key| key.fingerprint(HashAlg::Sha256).to_string(),
    )
}

/// The message of a tunnel whose host presented `presented` instead of the
/// key pinned for it.
fn host_key_changed_message(tunnel: &db::SshTunnel, presented: &str) -> String {
    let pinned = tunnel
        .ssh_host_key
        .as_deref()
        .and_then(crate::ssh::host_keys::fingerprint_of)
        .unwrap_or_else(|| "another key".to_owned());
    format!(
        "the SSH host key of {}:{} changed: it presents {presented}, but {pinned} is pinned for \
         this tunnel. Scan the key and accept it only if you know why it changed",
        tunnel.ssh_host, tunnel.ssh_port
    )
}

impl client::Handler for TunnelSshHandler {
    type Error = russh::Error;

    fn check_server_key(
        &mut self,
        server_public_key: &PublicKeyOrCertificate,
    ) -> impl std::future::Future<Output = Result<bool, Self::Error>> {
        let accepted = crate::ssh::host_key_accepted(
            self.expected_host_key.as_deref(),
            server_public_key,
            "tunnel SSH",
        );
        if !accepted {
            self.refused_host_key
                .get_or_init(|| describe_host_key(server_public_key));
        }
        std::future::ready(Ok(accepted))
    }

    fn server_channel_open_forwarded_tcpip(
        &mut self,
        channel: Channel<client::Msg>,
        _connected_address: &str,
        _connected_port: u32,
        _originator_address: &str,
        _originator_port: u32,
        reply: client::ChannelOpenHandle,
        _session: &mut client::Session,
    ) -> impl std::future::Future<Output = Result<(), Self::Error>> {
        let server_addr = self.server_addr;

        tokio::spawn(async move {
            let mut tcp = match TcpStream::connect(server_addr).await {
                Ok(s) => s,
                Err(e) => {
                    warn!(
                        addr = %server_addr,
                        "tunnel: failed to connect to local addr: {e}"
                    );
                    // Dropping `reply` rejects the channel open.
                    return;
                }
            };

            reply.accept().await;
            let mut stream = channel.into_stream();
            if let Err(e) = copy_bidirectional(&mut stream, &mut tcp).await {
                error!("tunnel: copy_bidirectional error: {e}");
            }
        });

        std::future::ready(Ok(()))
    }
}

/// SSH client configuration for tunnel connections (no inactivity timeout, 15 s keepalive).
#[must_use]
pub fn tunnel_ssh_config() -> Arc<client::Config> {
    Arc::new(client::Config {
        inactivity_timeout: None,
        keepalive_interval: Some(Duration::from_secs(15)),
        keepalive_max: 3,
        ..client::Config::default()
    })
}

/// Manages SSH reverse tunnels to agents, including lifecycle, retry, and status tracking.
#[derive(Clone)]
pub struct TunnelManager {
    pool: PgPool,
    ui_broadcast: UiBroadcast,
    server_addr: SocketAddr,
    tunnels: Arc<RwLock<HashMap<i64, TunnelState>>>,
}

#[derive(Clone)]
struct TunnelState {
    agent_id: i64,
    status: TunnelStatus,
    cancel: CancellationToken,
    completion: Arc<Notify>,
}

struct TunnelTaskCompletion(Arc<Notify>);

impl Drop for TunnelTaskCompletion {
    fn drop(&mut self) {
        self.0.notify_one();
    }
}

impl TunnelManager {
    /// Create a new tunnel manager with the given pool, broadcast, and server address.
    #[must_use]
    pub fn new(pool: PgPool, ui_broadcast: UiBroadcast, server_addr: SocketAddr) -> Self {
        Self {
            pool,
            ui_broadcast,
            server_addr,
            tunnels: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// Load all enabled tunnels from the database and start them with staggered delays.
    pub async fn run(&self) {
        let tunnels = match db::list_enabled_tunnels(&self.pool).await {
            Ok(t) => t,
            Err(e) => {
                error!("failed to load tunnels: {e}");
                return;
            }
        };
        for tunnel in tunnels {
            let delay_ms = u64::from(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0u32, |d| d.subsec_nanos())
                    .checked_rem(450)
                    .unwrap_or(0)
                    .saturating_add(50),
            );
            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
            self.start_tunnel(tunnel.id).await;
        }
    }

    /// Start a reverse tunnel by its ID, stopping any previous instance first.
    pub async fn start_tunnel(&self, tunnel_id: i64) {
        self.stop_tunnel(tunnel_id).await;

        let tunnel = match db::get_tunnel_by_id(&self.pool, tunnel_id).await {
            Ok(t) => t,
            Err(e) => {
                error!(tunnel_id, "failed to load tunnel: {e}");
                return;
            }
        };

        let cancel = CancellationToken::new();
        let completion = Arc::new(Notify::new());
        let hostname = tunnel.ssh_host.clone();

        {
            let mut map = self.tunnels.write().await;
            map.insert(
                tunnel_id,
                TunnelState {
                    agent_id: tunnel.agent_id,
                    status: TunnelStatus::Disconnected,
                    cancel: cancel.clone(),
                    completion: Arc::clone(&completion),
                },
            );
        }

        let manager = self.clone();
        tokio::spawn(run_reconnect_loop(
            manager, tunnel_id, hostname, cancel, completion,
        ));
    }

    /// Stop a running tunnel by its ID, cancelling the task and waiting for it to complete.
    pub async fn stop_tunnel(&self, tunnel_id: i64) {
        // Extract the state in a separate let binding so the write guard is
        // dropped before awaiting completion. Holding it across notified().await
        // would deadlock: the task's cancellation path calls set_status() which
        // also needs the write lock.
        let maybe_state = self.tunnels.write().await.remove(&tunnel_id);
        if let Some(state) = maybe_state {
            state.cancel.cancel();
            state.completion.notified().await;
        }
    }

    /// Return the current tunnel status for the given tunnel ID, if it exists.
    pub async fn tunnel_status(&self, tunnel_id: i64) -> Option<TunnelStatus> {
        self.tunnels
            .read()
            .await
            .get(&tunnel_id)
            .map(|s| s.status.clone())
    }

    /// Return all active tunnel IDs and their current status.
    pub async fn all_statuses(&self) -> Vec<(i64, TunnelStatus)> {
        self.tunnels
            .read()
            .await
            .iter()
            .map(|(id, s)| (*id, s.status.clone()))
            .collect()
    }

    /// Cancel all running tunnels without waiting for them to stop.
    pub async fn shutdown(&self) {
        let tunnels = self.tunnels.read().await;
        for state in tunnels.values() {
            state.cancel.cancel();
        }
    }

    /// Ensures the tunnel for the given agent is started and not in a disconnected/error state.
    /// If it's not running or disconnected, restarts it. Returns `true` if the tunnel is
    /// connected or was just restarted (best-effort).
    pub async fn ensure_agent_tunnel_connected(&self, agent_id: i64) -> bool {
        let Ok(tunnel) = db::get_tunnel_by_agent_id(&self.pool, agent_id).await else {
            return true;
        };

        if !tunnel.enabled {
            return true;
        }

        let needs_restart = {
            let map = self.tunnels.read().await;
            match map.get(&tunnel.id) {
                None => true,
                Some(state) => matches!(
                    state.status,
                    TunnelStatus::Disconnected | TunnelStatus::Error { .. }
                ),
            }
        };

        if needs_restart {
            self.stop_tunnel(tunnel.id).await;
            self.start_tunnel(tunnel.id).await;
        }

        true
    }

    async fn set_status(&self, tunnel_id: i64, hostname: &str, status: TunnelStatus) {
        let agent_id = {
            let mut map = self.tunnels.write().await;
            if let Some(state) = map.get_mut(&tunnel_id) {
                state.status = status.clone();
                Some(state.agent_id)
            } else {
                None
            }
        };

        if let Some(cid) = agent_id {
            self.ui_broadcast.send(ServerToUi::TunnelStatusChanged {
                agent_id: cid,
                hostname: hostname.to_string(),
                status,
            });
        }
    }
}

#[derive(Debug)]
enum ConnectionOutcome {
    Stop,
    Retry(Duration),
}

/// Runs a tunnel's connect/retry loop until `ConnectionOutcome::Stop`.
/// Spawned in the background by `start_tunnel`; factored out of that
/// `tokio::spawn` closure so tests can await it directly instead of racing a
/// detached background task against the test's own completion - previously
/// nothing in the test suite drove this loop at all, so its coverage in CI
/// depended entirely on incidental scheduling from unrelated tests.
async fn run_reconnect_loop(
    manager: TunnelManager,
    tunnel_id: i64,
    hostname: String,
    cancel: CancellationToken,
    completion: Arc<Notify>,
) {
    let _completion = TunnelTaskCompletion(completion);
    let mut backoff = Duration::from_secs(1);
    loop {
        match run_tunnel_connection_attempt(&manager, tunnel_id, &hostname, &cancel, backoff).await
        {
            ConnectionOutcome::Stop => return,
            ConnectionOutcome::Retry(next_backoff) => backoff = next_backoff,
        }
    }
}

struct TunnelConnectionParams {
    tunnel: db::SshTunnel,
    ssh_port: u16,
    tunnel_port: u32,
    /// The admin key, tried first; the key the agents borrow is the fallback
    /// for a host set up before the admin key existed.
    key: russh::keys::PrivateKey,
    handler: TunnelSshHandler,
}

/// Loads the current tunnel row and validates/prepares everything needed to
/// attempt a connection (ports, server private key, expected host key).
///
/// Without a pinned host key the host is asked for one first. When it gives
/// none there is nothing to hold the connection to, so no connection is made:
/// the attempt ends in a retry.
///
/// Returns `Err` (after setting the tunnel's status, if applicable) when the
/// caller should stop, or retry after a backoff that has already been waited.
async fn resolve_tunnel_connection_params(
    manager: &TunnelManager,
    tunnel_id: i64,
    hostname: &str,
    cancel: &CancellationToken,
    backoff: Duration,
) -> Result<TunnelConnectionParams, ConnectionOutcome> {
    let current = tokio::select! {
        () = cancel.cancelled() => return Err(ConnectionOutcome::Stop),
        result = db::get_tunnel_by_id(&manager.pool, tunnel_id) => result,
    };
    let current = match current {
        Ok(t) => t,
        Err(e) => {
            error!(tunnel_id, "tunnel DB lookup failed: {e}");
            return Err(ConnectionOutcome::Stop);
        }
    };

    if !current.enabled {
        manager
            .set_status(tunnel_id, hostname, TunnelStatus::Disconnected)
            .await;
        return Err(ConnectionOutcome::Stop);
    }

    let Ok(ssh_port) = u16::try_from(current.ssh_port) else {
        manager
            .set_status(
                tunnel_id,
                hostname,
                TunnelStatus::Error {
                    message: format!("invalid ssh_port: {}", current.ssh_port),
                },
            )
            .await;
        return Err(ConnectionOutcome::Stop);
    };

    let Ok(tunnel_port) = u32::try_from(current.tunnel_port) else {
        manager
            .set_status(
                tunnel_id,
                hostname,
                TunnelStatus::Error {
                    message: format!("invalid tunnel_port: {}", current.tunnel_port),
                },
            )
            .await;
        return Err(ConnectionOutcome::Stop);
    };

    let key = match crate::ssh::load_private_key(crate::ssh::KeyRole::Admin).await {
        Ok(k) => k,
        Err(e) => {
            manager
                .set_status(
                    tunnel_id,
                    hostname,
                    TunnelStatus::Error {
                        message: e.to_string(),
                    },
                )
                .await;
            return Err(ConnectionOutcome::Stop);
        }
    };

    let scanned_key = match &current.ssh_host_key {
        Some(key) if !key.is_empty() => None,
        _ => {
            let scan = tokio::select! {
                () = cancel.cancelled() => return Err(ConnectionOutcome::Stop),
                result = crate::ssh::scan_host_key(&current.ssh_host, ssh_port) => result,
            };
            match scan {
                Ok(k) => Some(k),
                Err(e) => {
                    warn!(
                        tunnel_id,
                        "failed to scan SSH host key, not connecting without one: {e}"
                    );
                    return Err(retry_after(manager, tunnel_id, hostname, cancel, backoff).await);
                }
            }
        }
    };
    let expected_host_key =
        resolve_and_persist_host_key(&manager.pool, &current, scanned_key.as_deref()).await;

    let handler = TunnelSshHandler {
        server_addr: manager.server_addr,
        ui_broadcast: manager.ui_broadcast.clone(),
        agent_id: current.agent_id,
        expected_host_key,
        refused_host_key: Arc::default(),
    };

    Ok(TunnelConnectionParams {
        tunnel: current,
        ssh_port,
        tunnel_port,
        key,
        handler,
    })
}

/// Marks the tunnel as reconnecting and waits out `backoff`, for an attempt
/// that failed in a way a later one may not.
async fn retry_after(
    manager: &TunnelManager,
    tunnel_id: i64,
    hostname: &str,
    cancel: &CancellationToken,
    backoff: Duration,
) -> ConnectionOutcome {
    manager
        .set_status(tunnel_id, hostname, TunnelStatus::Reconnecting)
        .await;
    tokio::select! {
        () = cancel.cancelled() => ConnectionOutcome::Stop,
        () = tokio::time::sleep(backoff) => ConnectionOutcome::Retry(
            backoff.saturating_mul(2).min(Duration::from_mins(2)),
        ),
    }
}

/// Connects, authenticates, and requests the remote port forward. Returns
/// the established session on success, or the [`ConnectionOutcome`] the
/// caller should propagate (already having slept for backoff, on the retry
/// path) otherwise.
async fn connect_and_forward(
    manager: &TunnelManager,
    tunnel_id: i64,
    hostname: &str,
    cancel: &CancellationToken,
    params: TunnelConnectionParams,
    backoff: Duration,
) -> Result<client::Handle<TunnelSshHandler>, ConnectionOutcome> {
    let TunnelConnectionParams {
        tunnel: current,
        ssh_port,
        tunnel_port,
        key,
        handler,
    } = params;

    let refused_host_key = Arc::clone(&handler.refused_host_key);

    let session = tokio::select! {
        () = cancel.cancelled() => return Err(ConnectionOutcome::Stop),
        result = client::connect(
            tunnel_ssh_config(),
            (current.ssh_host.as_str(), ssh_port),
            handler,
        ) => result,
    };
    let mut session = match session {
        Ok(s) => s,
        Err(e) => {
            warn!(tunnel_id, "tunnel connect failed: {e}");
            // Retrying cannot help: the key stays refused until an admin
            // accepts it.
            if let Some(presented) = refused_host_key.get() {
                let message = host_key_changed_message(&current, presented);
                manager
                    .set_status(tunnel_id, hostname, TunnelStatus::Error { message })
                    .await;
                return Err(ConnectionOutcome::Stop);
            }
            return Err(retry_after(manager, tunnel_id, hostname, cancel, backoff).await);
        }
    };

    let auth = tokio::select! {
        () = cancel.cancelled() => return Err(ConnectionOutcome::Stop),
        result = crate::ssh::admin::authenticate(
            &mut session,
            &current.ssh_host,
            &current.ssh_user,
            key,
        ) => result,
    };
    let auth = match auth {
        Ok(a) => a,
        Err(e) => {
            warn!(tunnel_id, "tunnel auth error: {e}");
            manager
                .set_status(
                    tunnel_id,
                    hostname,
                    TunnelStatus::Error {
                        message: format!("auth error: {e}"),
                    },
                )
                .await;
            return Err(ConnectionOutcome::Stop);
        }
    };

    if auth.is_none() {
        manager
            .set_status(
                tunnel_id,
                hostname,
                TunnelStatus::Error {
                    message: "public key authentication rejected".to_string(),
                },
            )
            .await;
        return Err(ConnectionOutcome::Stop);
    }

    let forward = tokio::select! {
        () = cancel.cancelled() => return Err(ConnectionOutcome::Stop),
        result = session.tcpip_forward("127.0.0.1", tunnel_port) => result,
    };
    match forward {
        Ok(_bound_port) => {
            manager
                .set_status(tunnel_id, hostname, TunnelStatus::Connected)
                .await;
            Ok(session)
        }
        Err(e) => {
            warn!(tunnel_id, "tcpip_forward failed: {e}");
            Err(retry_after(manager, tunnel_id, hostname, cancel, backoff).await)
        }
    }
}

/// Runs one connect-authenticate-forward-and-wait cycle for a tunnel.
/// Returns whether the caller's retry loop should stop entirely or retry
/// after the returned backoff.
async fn run_tunnel_connection_attempt(
    manager: &TunnelManager,
    tunnel_id: i64,
    hostname: &str,
    cancel: &CancellationToken,
    backoff: Duration,
) -> ConnectionOutcome {
    let params =
        match resolve_tunnel_connection_params(manager, tunnel_id, hostname, cancel, backoff).await
        {
            Ok(p) => p,
            Err(outcome) => return outcome,
        };

    let session =
        match connect_and_forward(manager, tunnel_id, hostname, cancel, params, backoff).await {
            Ok(s) => s,
            Err(outcome) => return outcome,
        };

    run_connected_session(manager, tunnel_id, hostname, cancel, session, backoff).await
}

/// Waits for a connected tunnel session to end - either the caller cancels
/// it, or the periodic liveness check finds it closed - then decides
/// whether the reconnect loop should stop entirely or retry after backoff.
/// Split out of `run_tunnel_connection_attempt` so it can be exercised
/// directly against a local test SSH server: reaching this code otherwise
/// requires a real successful SSH connect-authenticate-forward cycle, which
/// nothing in the test suite ever drove, so its coverage in CI depended
/// entirely on incidental scheduling from unrelated tests.
async fn run_connected_session(
    manager: &TunnelManager,
    tunnel_id: i64,
    hostname: &str,
    cancel: &CancellationToken,
    session: client::Handle<TunnelSshHandler>,
    backoff: Duration,
) -> ConnectionOutcome {
    loop {
        tokio::select! {
            () = cancel.cancelled() => {
                if let Ok(Err(e)) = tokio::time::timeout(
                    Duration::from_secs(2),
                    session.disconnect(russh::Disconnect::ByApplication, "", "en"),
                )
                .await
                {
                    tracing::debug!(error = %e, "tunnel disconnect failed");
                }
                manager
                    .set_status(tunnel_id, hostname, TunnelStatus::Disconnected)
                    .await;
                return ConnectionOutcome::Stop;
            }
            () = tokio::time::sleep(Duration::from_secs(5)) => {
                if session.is_closed() {
                    break;
                }
            }
        }
    }

    manager
        .set_status(tunnel_id, hostname, TunnelStatus::Reconnecting)
        .await;

    tokio::select! {
        () = cancel.cancelled() => {
            manager
                .set_status(tunnel_id, hostname, TunnelStatus::Disconnected)
                .await;
            ConnectionOutcome::Stop
        }
        () = tokio::time::sleep(backoff) => {
            ConnectionOutcome::Retry(backoff.saturating_mul(2).min(Duration::from_mins(2)))
        }
    }
}

/// Resolves the expected SSH host key for a tunnel connection.
///
/// When `tunnel` has a pinned key, that is returned as-is and `scanned_key`
/// is ignored (no DB write).  Otherwise `scanned_key` is persisted via
/// `db::update_tunnel_ssh_host_key` and returned.
/// Returns `None` when neither key is available.
async fn resolve_and_persist_host_key(
    pool: &sqlx::PgPool,
    tunnel: &db::SshTunnel,
    scanned_key: Option<&str>,
) -> Option<String> {
    match &tunnel.ssh_host_key {
        Some(key) if !key.is_empty() => Some(key.clone()),
        _ => {
            let scanned = scanned_key?;
            // Not pinning it because the tunnel was changed meanwhile is fine:
            // whoever changed it restarts the tunnel, which ends this attempt.
            if let Err(e) = db::update_tunnel_ssh_host_key(pool, tunnel, scanned).await {
                error!(
                    tunnel_id = tunnel.id,
                    "failed to persist scanned SSH host key: {e}"
                );
            }
            Some(scanned.to_owned())
        }
    }
}

#[cfg(test)]
#[allow(
    clippy::disallowed_methods,
    reason = "tests use std::fs for simple synchronous setup/assertions"
)]
mod tests {
    use std::{
        net::SocketAddr,
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
        time::Duration,
    };

    use russh::{
        client::{self, Handler},
        keys::PublicKey,
    };
    use shared::time::Timestamp;
    use tokio::sync::Notify;
    use tokio_util::sync::CancellationToken;

    use super::{
        ConnectionOutcome, TunnelConnectionParams, TunnelManager, TunnelSshHandler, TunnelState,
        TunnelTaskCompletion, connect_and_forward, host_key_changed_message,
        resolve_and_persist_host_key, resolve_tunnel_connection_params, retry_after,
        run_connected_session, run_reconnect_loop, run_tunnel_connection_attempt,
        tunnel_ssh_config, tunnel_target_addr,
    };
    use crate::{
        db,
        test_support::{
            TestSshKeyDir, generate_test_host_certificate, generate_test_key,
            spawn_test_ssh_server, spawn_test_ssh_server_forwarding,
        },
        ws::ui_broadcast::UiBroadcast,
    };

    fn dummy_manager() -> TunnelManager {
        let pool = sqlx::PgPool::connect_lazy("postgres://localhost/nonexistent_test_db").unwrap();
        let ui = UiBroadcast::new();
        let addr: SocketAddr = "127.0.0.1:8080".parse().unwrap();
        TunnelManager::new(pool, ui, addr)
    }

    #[test]
    fn tunnel_ssh_config_no_inactivity_timeout() {
        let config = tunnel_ssh_config();
        assert_eq!(config.inactivity_timeout, None);
    }

    #[test]
    fn tunnel_ssh_config_keepalive() {
        let config = tunnel_ssh_config();
        assert_eq!(config.keepalive_interval, Some(Duration::from_secs(15)));
    }

    #[test]
    fn tunnel_ssh_config_keepalive_max() {
        let config = tunnel_ssh_config();
        assert_eq!(config.keepalive_max, 3);
    }

    #[test]
    fn tunnel_target_uses_ipv4_loopback_for_wildcard_bind() {
        let bind_addr: SocketAddr = "0.0.0.0:8080".parse().unwrap();
        let expected: SocketAddr = "127.0.0.1:8080".parse().unwrap();

        assert_eq!(tunnel_target_addr(bind_addr), expected);
    }

    #[test]
    fn tunnel_target_uses_ipv6_loopback_for_wildcard_bind() {
        let bind_addr: SocketAddr = "[::]:8080".parse().unwrap();
        let expected: SocketAddr = "[::1]:8080".parse().unwrap();

        assert_eq!(tunnel_target_addr(bind_addr), expected);
    }

    #[test]
    fn tunnel_target_preserves_specific_bind_address() {
        let bind_addr: SocketAddr = "192.0.2.10:8080".parse().unwrap();

        assert_eq!(tunnel_target_addr(bind_addr), bind_addr);
    }

    #[tokio::test]
    async fn tunnel_manager_new_creates_empty_map() {
        let mgr = dummy_manager();
        let statuses = mgr.all_statuses().await;
        assert_eq!(statuses.len(), 0);
    }

    #[tokio::test]
    async fn stop_nonexistent_tunnel_is_no_op() {
        let mgr = dummy_manager();
        mgr.stop_tunnel(999).await;
        let statuses = mgr.all_statuses().await;
        assert_eq!(statuses.len(), 0);
    }

    #[tokio::test]
    async fn stop_tunnel_waits_for_task_completion() {
        let mgr = dummy_manager();
        let cancel = CancellationToken::new();
        let completion = Arc::new(Notify::new());
        let task_finished = Arc::new(AtomicBool::new(false));

        mgr.tunnels.write().await.insert(
            1,
            TunnelState {
                agent_id: 2,
                status: shared::protocol::TunnelStatus::Connected,
                cancel: cancel.clone(),
                completion: Arc::clone(&completion),
            },
        );

        tokio::spawn({
            let task_finished = Arc::clone(&task_finished);
            async move {
                let _completion = TunnelTaskCompletion(completion);
                cancel.cancelled().await;
                tokio::time::sleep(Duration::from_millis(10)).await;
                task_finished.store(true, Ordering::SeqCst);
            }
        });

        mgr.stop_tunnel(1).await;

        assert!(task_finished.load(Ordering::SeqCst));
        assert!(mgr.tunnel_status(1).await.is_none());
    }

    fn check_server_key_sync(
        expected_host_key: Option<String>,
        public_key: &PublicKey,
    ) -> Result<bool, russh::Error> {
        let addr: SocketAddr = "127.0.0.1:2222".parse().unwrap();
        let mut handler = super::TunnelSshHandler {
            server_addr: addr,
            ui_broadcast: crate::ws::ui_broadcast::UiBroadcast::new(),
            agent_id: 1,
            expected_host_key,
            refused_host_key: Arc::default(),
        };

        tokio::runtime::Runtime::new()
            .unwrap()
            .block_on(handler.check_server_key(&public_key.clone().into()))
    }

    #[test]
    fn ssh_handler_accepts_when_keys_match() {
        let key_b64 = "AAAAC3NzaC1lZDI1NTE5AAAAINwxkbeQjd0zydveueMhRPJE+cxoP0DNuUcYAwqmOs6S";
        let public = russh::keys::parse_public_key_base64(key_b64).unwrap();
        let expected = public.to_openssh().unwrap();

        let result = check_server_key_sync(Some(expected), &public);
        assert!(result.is_ok());
        assert!(result.unwrap());
    }

    #[test]
    fn ssh_handler_rejects_when_keys_differ() {
        let key1_b64 = "AAAAC3NzaC1lZDI1NTE5AAAAINwxkbeQjd0zydveueMhRPJE+cxoP0DNuUcYAwqmOs6S";
        let key2_b64 = "AAAAC3NzaC1lZDI1NTE5AAAAIC2A0E0TgtMfIkRqPBL6S1a60f1VMJEbaDsaeS2KJoC8";
        let public1 = russh::keys::parse_public_key_base64(key1_b64).unwrap();
        let public2 = russh::keys::parse_public_key_base64(key2_b64).unwrap();
        let expected = public1.to_openssh().unwrap();

        let result = check_server_key_sync(Some(expected), &public2);
        assert!(result.is_ok());
        assert!(!result.unwrap());
    }

    #[test]
    fn ssh_handler_accepts_when_no_expected_key() {
        let key_b64 = "AAAAC3NzaC1lZDI1NTE5AAAAINwxkbeQjd0zydveueMhRPJE+cxoP0DNuUcYAwqmOs6S";
        let public = russh::keys::parse_public_key_base64(key_b64).unwrap();

        let result = check_server_key_sync(None, &public);
        assert!(result.is_ok());
        assert!(result.unwrap());
    }

    /// Regression: `stop_tunnel` must release the write lock before awaiting
    /// task completion so that the task's cancellation path (which calls
    /// `set_status` and needs the write lock) can proceed without deadlocking.
    #[tokio::test]
    async fn stop_tunnel_does_not_deadlock_when_task_acquires_write_lock_on_cancel() {
        let mgr = dummy_manager();
        let cancel = CancellationToken::new();
        let completion = Arc::new(Notify::new());

        mgr.tunnels.write().await.insert(
            42,
            TunnelState {
                agent_id: 7,
                status: shared::protocol::TunnelStatus::Connected,
                cancel: cancel.clone(),
                completion: Arc::clone(&completion),
            },
        );

        let mgr2 = mgr.clone();
        tokio::spawn(async move {
            let _completion = TunnelTaskCompletion(completion);
            cancel.cancelled().await;
            // Simulate what the connected-tunnel cancel path does: acquire the
            // write lock to update status. This would deadlock if stop_tunnel
            // were still holding the write lock here.
            mgr2.tunnels.write().await.remove(&42);
        });

        // Must complete without deadlocking (use a timeout to catch regressions).
        tokio::time::timeout(Duration::from_secs(5), mgr.stop_tunnel(42))
            .await
            .expect("stop_tunnel deadlocked while holding the write lock");
    }

    #[tokio::test]
    async fn resolve_returns_existing_key_when_present() {
        let pool = sqlx::PgPool::connect_lazy("postgres://localhost/nonexistent_test_db").unwrap();
        let tunnel = test_tunnel_pinned_to(Some("ssh-ed25519 AAAA"));
        let result = resolve_and_persist_host_key(&pool, &tunnel, None).await;
        assert_eq!(result, Some("ssh-ed25519 AAAA".to_string()));
    }

    #[tokio::test]
    async fn resolve_returns_scanned_key_when_no_existing() {
        let pool = sqlx::PgPool::connect_lazy("postgres://localhost/nonexistent_test_db").unwrap();
        let scanned = "ssh-ed25519 AABB";
        let result =
            resolve_and_persist_host_key(&pool, &test_tunnel_pinned_to(None), Some(scanned)).await;
        assert_eq!(result, Some(scanned.to_string()));
    }

    #[tokio::test]
    async fn resolve_returns_scanned_key_when_existing_is_empty() {
        let pool = sqlx::PgPool::connect_lazy("postgres://localhost/nonexistent_test_db").unwrap();
        let scanned = "ssh-ed25519 AACC";
        let result =
            resolve_and_persist_host_key(&pool, &test_tunnel_pinned_to(Some("")), Some(scanned))
                .await;
        assert_eq!(result, Some(scanned.to_string()));
    }

    #[tokio::test]
    async fn resolve_returns_none_when_no_keys() {
        let pool = sqlx::PgPool::connect_lazy("postgres://localhost/nonexistent_test_db").unwrap();
        let result = resolve_and_persist_host_key(&pool, &test_tunnel_pinned_to(None), None).await;
        assert_eq!(result, None);
    }

    #[tokio::test]
    async fn resolve_ignores_scanned_key_when_existing_present() {
        let pool = sqlx::PgPool::connect_lazy("postgres://localhost/nonexistent_test_db").unwrap();
        let tunnel = test_tunnel_pinned_to(Some("ssh-ed25519 EXISTING"));
        let result =
            resolve_and_persist_host_key(&pool, &tunnel, Some("ssh-ed25519 SCANNED")).await;
        assert_eq!(result, Some("ssh-ed25519 EXISTING".to_string()));
    }

    /// Regression: `run_reconnect_loop`'s outer `match` (the `Stop => return` /
    /// `Retry => backoff = ...` arms) previously had no dedicated test - it was
    /// only ever covered by chance, when some other test's leftover
    /// `start_tunnel`-spawned background task happened to still be scheduled
    /// when the coverage-instrumented process exited. That produced
    /// non-deterministic coverage on this loop (see #440). `dummy_manager()`'s
    /// pool points at a nonexistent database, so the very first
    /// `run_tunnel_connection_attempt` call fails its DB lookup and returns
    /// `ConnectionOutcome::Stop` on the first iteration, deterministically.
    #[tokio::test]
    async fn reconnect_loop_stops_immediately_when_tunnel_lookup_fails() {
        let mgr = dummy_manager();
        let cancel = CancellationToken::new();
        let completion = Arc::new(Notify::new());

        tokio::time::timeout(
            Duration::from_secs(5),
            run_reconnect_loop(mgr, 999, "unreachable-host".to_string(), cancel, completion),
        )
        .await
        .expect("reconnect loop should stop immediately on DB lookup failure");
    }

    fn test_tunnel_row(ssh_port: u16) -> crate::db::SshTunnel {
        crate::db::SshTunnel {
            id: 1,
            agent_id: 1,
            ssh_host: "127.0.0.1".to_string(),
            ssh_user: "test".to_string(),
            ssh_port: i32::from(ssh_port),
            tunnel_port: 0,
            ssh_host_key: None,
            enabled: true,
            created_at: Timestamp::now(),
        }
    }

    fn test_tunnel_pinned_to(ssh_host_key: Option<&str>) -> crate::db::SshTunnel {
        crate::db::SshTunnel {
            ssh_host_key: ssh_host_key.map(str::to_owned),
            ..test_tunnel_row(22)
        }
    }

    fn test_connection_params(ssh_port: u16) -> TunnelConnectionParams {
        let client_key = generate_test_key();

        TunnelConnectionParams {
            tunnel: test_tunnel_row(ssh_port),
            ssh_port,
            tunnel_port: 0,
            key: client_key,
            handler: super::TunnelSshHandler {
                server_addr: "127.0.0.1:0".parse().unwrap(),
                ui_broadcast: UiBroadcast::new(),
                agent_id: 1,
                expected_host_key: None,
                refused_host_key: Arc::default(),
            },
        }
    }

    #[tokio::test]
    async fn connect_and_forward_succeeds_against_local_ssh_server() {
        let server = spawn_test_ssh_server().await;
        let mgr = dummy_manager();
        let cancel = CancellationToken::new();

        let session = tokio::time::timeout(
            Duration::from_secs(5),
            connect_and_forward(
                &mgr,
                1,
                "test-host",
                &cancel,
                test_connection_params(server.port),
                Duration::from_millis(10),
            ),
        )
        .await
        .expect("connect_and_forward should not hang")
        .expect("connect_and_forward should succeed against the local test server");

        drop(session);
        server.shutdown().await;
    }

    #[test]
    fn ssh_handler_rejects_host_certificates_when_a_key_is_pinned() {
        let key_b64 = "AAAAC3NzaC1lZDI1NTE5AAAAINwxkbeQjd0zydveueMhRPJE+cxoP0DNuUcYAwqmOs6S";
        let public = russh::keys::parse_public_key_base64(key_b64).unwrap();
        let mut handler = super::TunnelSshHandler {
            server_addr: "127.0.0.1:2222".parse().unwrap(),
            ui_broadcast: crate::ws::ui_broadcast::UiBroadcast::new(),
            agent_id: 1,
            expected_host_key: Some(public.to_openssh().unwrap()),
            refused_host_key: Arc::default(),
        };
        let offered =
            russh::keys::PublicKeyOrCertificate::Certificate(generate_test_host_certificate());

        let accepted = tokio::runtime::Runtime::new()
            .unwrap()
            .block_on(handler.check_server_key(&offered))
            .unwrap();
        assert!(!accepted);
        assert_eq!(
            handler.refused_host_key.get().map(String::as_str),
            Some("a host certificate, which is not supported")
        );
    }

    #[test]
    fn a_changed_key_is_named_even_when_the_pinned_one_is_unknown() {
        let message = host_key_changed_message(&test_tunnel_pinned_to(None), "SHA256:now");
        assert!(message.contains("127.0.0.1:22 changed"), "{message}");
        assert!(
            message.contains("presents SHA256:now, but another key is pinned"),
            "{message}"
        );
    }

    /// Regression (#796): a host that presents another key than the pinned one
    /// used to leave the tunnel retrying as Reconnecting for good, with the
    /// reason only in the server log.
    #[tokio::test]
    async fn a_changed_host_key_stops_the_tunnel_with_an_error_naming_both_keys() {
        let server = spawn_test_ssh_server().await;
        let presented = crate::ssh::host_keys::scan("127.0.0.1", server.port)
            .await
            .unwrap()
            .fingerprint;
        let pinned = crate::ssh::host_keys::tests::key_line();
        let (_, pinned_fingerprint) = crate::ssh::host_keys::normalize(&pinned).unwrap();
        let mgr = dummy_manager();
        mgr.tunnels.write().await.insert(
            1,
            TunnelState {
                agent_id: 1,
                status: shared::protocol::TunnelStatus::Disconnected,
                cancel: CancellationToken::new(),
                completion: Arc::new(Notify::new()),
            },
        );
        let mut params = test_connection_params(server.port);
        params.tunnel.ssh_host_key = Some(pinned.clone());
        params.handler.expected_host_key = Some(pinned);

        let outcome = tokio::time::timeout(
            Duration::from_secs(5),
            connect_and_forward(
                &mgr,
                1,
                "test-host",
                &CancellationToken::new(),
                params,
                Duration::from_millis(10),
            ),
        )
        .await
        .expect("connect_and_forward should not hang")
        .err();

        assert!(
            matches!(outcome, Some(ConnectionOutcome::Stop)),
            "{outcome:?}"
        );
        let status = mgr.tunnel_status(1).await;
        assert!(
            matches!(
                &status,
                Some(shared::protocol::TunnelStatus::Error { message })
                    if message.contains(&presented) && message.contains(&pinned_fingerprint)
            ),
            "{status:?}"
        );
        server.shutdown().await;
    }

    /// A connection the server opens through the tunnel is accepted and
    /// carried to the local address: bytes sent into the channel reach it and
    /// its replies come back.
    #[tokio::test]
    async fn forwarded_channel_is_bridged_to_the_local_address() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let echo = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let echo_addr = echo.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut conn, _) = echo.accept().await.unwrap();
            let mut buf = [0u8; 4];
            conn.read_exact(&mut buf).await.unwrap();
            conn.write_all(&buf).await.unwrap();
        });

        let (server, mut forwarded) = spawn_test_ssh_server_forwarding().await;
        let mgr = dummy_manager();
        let cancel = CancellationToken::new();
        let mut params = test_connection_params(server.port);
        params.handler.server_addr = echo_addr;

        let session = connect_and_forward(
            &mgr,
            1,
            "test-host",
            &cancel,
            params,
            Duration::from_millis(10),
        )
        .await
        .expect("connect_and_forward should succeed against the local test server");

        let mut channel = tokio::time::timeout(Duration::from_secs(5), forwarded.recv())
            .await
            .expect("server should open a forwarded channel")
            .expect("forwarded channel");
        channel.data(&b"ping"[..]).await.unwrap();

        let msg = tokio::time::timeout(Duration::from_secs(5), channel.wait())
            .await
            .expect("echo should come back through the tunnel")
            .expect("channel should stay open");
        assert!(
            matches!(&msg, russh::ChannelMsg::Data { data } if data.as_ref() == b"ping"),
            "expected the echoed bytes, got {msg:?}"
        );

        drop(session);
        server.shutdown().await;
    }

    /// A session `connect_and_forward` opened to the local test server on
    /// `port`, forwarding as a live tunnel does.
    async fn connected_test_session(
        mgr: &TunnelManager,
        cancel: &CancellationToken,
        port: u16,
    ) -> client::Handle<TunnelSshHandler> {
        connect_and_forward(
            mgr,
            1,
            "test-host",
            cancel,
            test_connection_params(port),
            Duration::from_millis(10),
        )
        .await
        .expect("connect_and_forward should succeed against the local test server")
    }

    /// Cancels the tunnel, then checks that running `session` stops instead
    /// of reconnecting. Cancelling before running makes the `cancel.cancelled()`
    /// arm win the `tokio::select!` deterministically instead of racing the
    /// 5-second liveness-check sleep.
    async fn assert_stops_once_cancelled(
        mgr: &TunnelManager,
        cancel: &CancellationToken,
        session: client::Handle<TunnelSshHandler>,
    ) {
        cancel.cancel();

        let outcome = tokio::time::timeout(
            Duration::from_secs(5),
            run_connected_session(
                mgr,
                1,
                "test-host",
                cancel,
                session,
                Duration::from_millis(10),
            ),
        )
        .await
        .expect("run_connected_session should not hang");

        assert!(matches!(outcome, ConnectionOutcome::Stop));
    }

    /// Regression: reaching `run_connected_session`'s cancellation branch
    /// (disconnect the live session, mark the tunnel disconnected, return
    /// `Stop`) requires a real successful SSH connect-authenticate-forward
    /// cycle, which nothing in the test suite drove before this test existed
    /// - see #440.
    #[tokio::test]
    async fn connected_session_disconnects_and_stops_when_cancelled() {
        let server = spawn_test_ssh_server().await;
        let mgr = dummy_manager();
        let cancel = CancellationToken::new();

        let session = connected_test_session(&mgr, &cancel, server.port).await;

        assert_stops_once_cancelled(&mgr, &cancel, session).await;
        server.shutdown().await;
    }

    /// Cancelling a session whose server already went away must still mark
    /// the tunnel disconnected and stop, logging the failed disconnect rather
    /// than giving up on it. Shutting the server down first makes that failed
    /// disconnect deterministic instead of a race between the cancel and the
    /// connection dropping.
    #[tokio::test]
    async fn connected_session_stops_when_cancelled_after_server_went_away() {
        let server = spawn_test_ssh_server().await;
        let mgr = dummy_manager();
        let cancel = CancellationToken::new();

        let session = connected_test_session(&mgr, &cancel, server.port).await;

        server.shutdown().await;
        tokio::time::timeout(Duration::from_secs(5), async {
            while !session.is_closed() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("session should notice the server went away");
        assert!(
            session
                .disconnect(russh::Disconnect::ByApplication, "", "en")
                .await
                .is_err(),
            "disconnecting a closed session should fail"
        );

        assert_stops_once_cancelled(&mgr, &cancel, session).await;
    }

    async fn insert_test_agent(pool: &sqlx::PgPool, hostname: &str) -> i64 {
        sqlx::query_scalar!(
            "INSERT INTO agents (hostname, agent_token_hash) VALUES ($1, 'fakehash') RETURNING id",
            hostname,
        )
        .fetch_one(pool)
        .await
        .expect("insert test agent")
    }

    /// End-to-end regression test for the gap this whole file's changes
    /// close: `start_tunnel`'s own `tokio::spawn(run_reconnect_loop(...))`
    /// call site, and the full `resolve_tunnel_connection_params` ->
    /// `connect_and_forward` -> `run_connected_session` chain it drives, were
    /// never reachable by any test - `TunnelManager::start_tunnel` was only
    /// ever invoked (in production) once an SSH tunnel row existed, and
    /// nothing in the test suite created one with `enabled = true` (see
    /// #440's coverage-diff investigation).
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn start_tunnel_connects_and_stops_against_local_ssh_server(pool: sqlx::PgPool) {
        let _key_dir = TestSshKeyDir::setup().await;
        let server = spawn_test_ssh_server().await;
        let agent_id = insert_test_agent(&pool, "tunnel-e2e-host").await;
        let tunnel = db::insert_tunnel(
            &pool,
            &db::NewSshTunnel {
                agent_id,
                ssh_host: "127.0.0.1".to_string(),
                ssh_user: "test".to_string(),
                ssh_port: Some(i32::from(server.port)),
                tunnel_port: 0,
                enabled: Some(true),
                ssh_host_key: None,
            },
        )
        .await
        .expect("insert test tunnel");

        let mgr = TunnelManager::new(pool, UiBroadcast::new(), "127.0.0.1:0".parse().unwrap());
        mgr.start_tunnel(tunnel.id).await;

        let connected = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if matches!(
                    mgr.tunnel_status(tunnel.id).await,
                    Some(shared::protocol::TunnelStatus::Connected)
                ) {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        assert!(connected.is_ok(), "tunnel should reach Connected status");

        // Exercises run_connected_session's cancellation branch via the full
        // production call chain (start_tunnel -> run_reconnect_loop ->
        // run_tunnel_connection_attempt -> run_connected_session).
        mgr.stop_tunnel(tunnel.id).await;
        assert!(mgr.tunnel_status(tunnel.id).await.is_none());

        server.shutdown().await;
    }

    /// Pointing a tunnel elsewhere stops it first, which must not wait for the
    /// key scan of a host that never answers.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn stopping_a_tunnel_does_not_wait_for_its_key_scan(pool: sqlx::PgPool) {
        let _key_dir = TestSshKeyDir::setup().await;
        let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let agent_id = insert_test_agent(&pool, "tunnel-silent-host").await;
        let tunnel = db::insert_tunnel(
            &pool,
            &db::NewSshTunnel {
                agent_id,
                ssh_host: "127.0.0.1".to_string(),
                ssh_user: "test".to_string(),
                ssh_port: Some(i32::from(silent.local_addr().unwrap().port())),
                tunnel_port: 0,
                enabled: Some(true),
                ssh_host_key: None,
            },
        )
        .await
        .expect("insert test tunnel");

        let mgr = TunnelManager::new(pool, UiBroadcast::new(), "127.0.0.1:0".parse().unwrap());
        mgr.start_tunnel(tunnel.id).await;
        // The scan has connected, and now waits for an answer.
        let _connection = silent.accept().await.unwrap();

        tokio::time::timeout(Duration::from_secs(5), mgr.stop_tunnel(tunnel.id))
            .await
            .expect("stopping should cancel the scan");
    }

    #[tokio::test]
    async fn waiting_to_retry_ends_when_the_tunnel_is_stopped() {
        let cancel = CancellationToken::new();
        cancel.cancel();
        let outcome = tokio::time::timeout(
            Duration::from_secs(5),
            retry_after(
                &dummy_manager(),
                1,
                "host",
                &cancel,
                Duration::from_hours(1),
            ),
        )
        .await
        .expect("a stopped tunnel does not wait out its backoff");
        assert!(matches!(outcome, ConnectionOutcome::Stop));
    }

    /// A host whose key could not be read must not be connected to: with
    /// nothing to compare against, whatever key it presents would be accepted.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_tunnel_without_a_readable_host_key_is_not_connected(pool: sqlx::PgPool) {
        let _key_dir = TestSshKeyDir::setup().await;
        let server = spawn_test_ssh_server().await;
        let front = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let front_port = front.local_addr().unwrap().port();
        let connections = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let accepted = Arc::clone(&connections);
        let ssh_port = server.port;
        // Hangs up on the first connection, then passes the rest on.
        let relay = tokio::spawn(async move {
            loop {
                let (mut inbound, _) = front.accept().await.unwrap();
                if accepted.fetch_add(1, Ordering::SeqCst) == 0 {
                    continue;
                }
                tokio::spawn(async move {
                    let mut outbound = tokio::net::TcpStream::connect(("127.0.0.1", ssh_port))
                        .await
                        .unwrap();
                    let _ = tokio::io::copy_bidirectional(&mut inbound, &mut outbound).await;
                });
            }
        });
        let agent_id = insert_test_agent(&pool, "tunnel-unread-key").await;
        let tunnel = db::insert_tunnel(
            &pool,
            &db::NewSshTunnel {
                agent_id,
                ssh_host: "127.0.0.1".to_string(),
                ssh_user: "test".to_string(),
                ssh_port: Some(i32::from(front_port)),
                tunnel_port: 22,
                enabled: Some(true),
                ssh_host_key: None,
            },
        )
        .await
        .unwrap();
        let mgr = TunnelManager::new(
            pool.clone(),
            UiBroadcast::new(),
            "127.0.0.1:0".parse().unwrap(),
        );
        let cancel = CancellationToken::new();
        let backoff = Duration::from_millis(10);
        let pinned = || async {
            db::get_tunnel_by_id(&pool, tunnel.id)
                .await
                .unwrap()
                .ssh_host_key
        };

        let outcome =
            run_tunnel_connection_attempt(&mgr, tunnel.id, "unread", &cancel, backoff).await;
        assert!(
            matches!(outcome, ConnectionOutcome::Retry(next) if next == backoff.saturating_mul(2)),
            "{outcome:?}"
        );
        assert_eq!(
            connections.load(Ordering::SeqCst),
            1,
            "only the scan may connect"
        );
        assert_eq!(pinned().await, None);

        let params =
            resolve_tunnel_connection_params(&mgr, tunnel.id, "unread", &cancel, backoff).await;
        let expected = params.ok().and_then(|p| p.handler.expected_host_key);
        assert!(expected.is_some(), "the retry reads the key");
        assert_eq!(pinned().await, expected, "and pins it");

        // The server logs the tunnel in but refuses the port, and is then
        // gone: both are tried again later.
        let refused =
            run_tunnel_connection_attempt(&mgr, tunnel.id, "unread", &cancel, backoff).await;
        assert!(
            matches!(refused, ConnectionOutcome::Retry(_)),
            "{refused:?}"
        );
        assert_eq!(connections.load(Ordering::SeqCst), 3);
        relay.abort();
        assert!(relay.await.unwrap_err().is_cancelled());
        let gone = run_tunnel_connection_attempt(&mgr, tunnel.id, "unread", &cancel, backoff).await;
        assert!(matches!(gone, ConnectionOutcome::Retry(_)), "{gone:?}");
        server.shutdown().await;
    }

    /// Regression: `run_reconnect_loop`'s `ConnectionOutcome::Retry` match arm
    /// (`backoff = next_backoff`) was never reachable by any test either,
    /// since it requires a real failed connection attempt followed by the
    /// loop actually running a second iteration.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn start_tunnel_retries_after_connection_refused(pool: sqlx::PgPool) {
        let _key_dir = TestSshKeyDir::setup().await;
        // Bind and immediately drop a listener: its port is guaranteed to
        // refuse connections for the rest of the test.
        let refused_port = {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind throwaway listener");
            listener.local_addr().expect("listener addr").port()
        };
        let agent_id = insert_test_agent(&pool, "tunnel-retry-host").await;
        let tunnel = db::insert_tunnel(
            &pool,
            &db::NewSshTunnel {
                agent_id,
                ssh_host: "127.0.0.1".to_string(),
                ssh_user: "test".to_string(),
                ssh_port: Some(i32::from(refused_port)),
                tunnel_port: 0,
                enabled: Some(true),
                ssh_host_key: None,
            },
        )
        .await
        .expect("insert test tunnel");

        let ui_broadcast = UiBroadcast::new();
        let mut ui_events = ui_broadcast.subscribe();
        let mgr = TunnelManager::new(pool, ui_broadcast, "127.0.0.1:0".parse().unwrap());
        mgr.start_tunnel(tunnel.id).await;

        // The first `Reconnecting` status change comes from the initial
        // failed connect attempt; a second one only happens after
        // `run_reconnect_loop`'s `ConnectionOutcome::Retry` arm re-loops and
        // `connect_and_forward` fails again. Waiting for two proves the
        // Retry arm actually ran, instead of just inferring it from
        // wall-clock timing (which can't tell a broken Retry arm from a
        // slow-but-working one).
        let reconnecting_count = tokio::time::timeout(Duration::from_secs(5), async {
            let mut count = 0u32;
            while count < 2 {
                match ui_events.recv().await {
                    Ok(shared::protocol::ServerToUi::TunnelStatusChanged {
                        status: shared::protocol::TunnelStatus::Reconnecting,
                        ..
                    }) => count = count.saturating_add(1),
                    Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
            count
        })
        .await;
        assert_eq!(
            reconnecting_count,
            Ok(2),
            "retry loop should reach Reconnecting twice, proving the Retry arm ran"
        );

        mgr.stop_tunnel(tunnel.id).await;
        assert!(mgr.tunnel_status(tunnel.id).await.is_none());
    }
}
