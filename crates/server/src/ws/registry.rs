// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use std::{
    collections::{HashMap, VecDeque, hash_map::Entry},
    sync::Arc,
    time::{Duration, Instant},
};

use shared::{
    borg::BorgStatus, host_policy::HostPolicyReport, protocol::ServerToAgent,
    snapshot::FsSnapshotKind,
};
use tokio::sync::{
    Mutex, RwLock,
    mpsc::{self, error::SendTimeoutError},
};
use tokio_util::sync::CancellationToken;

use crate::{mounts::ArchiveMounts, ws::completion_bus::RECONNECT_GRACE};

/// How long a message may wait for room in an agent's outbound channel. An
/// agent whose channel stays full that long has stopped taking messages, and
/// its connection is closed.
const SEND_TIMEOUT: Duration = Duration::from_secs(10);

/// A connected agent's outbound channel and capability flags.
#[derive(Debug)]
pub struct AgentConnection {
    /// Channel for sending messages to this agent.
    pub sender: mpsc::Sender<ServerToAgent>,
    /// Whether the agent supports the restart command.
    pub supports_restart: bool,
    /// If restart is unavailable, the reason provided by the agent.
    pub restart_unavailable_reason: Option<String>,
    /// The agent process behind this connection, from its Hello; `None`
    /// for an agent too old to name one.
    pub instance_id: Option<String>,
    /// The filesystem snapshots the agent's host can take, from its Hello.
    pub snapshot_tools: Vec<FsSnapshotKind>,
    /// Whether the agent's host can run borg, from its Hello or its latest
    /// answer to a check; `None` for an agent too old to say.
    pub borg: Option<BorgStatus>,
    /// The same of its borg 2. `None` until the agent says it has one.
    pub borg_2: Option<BorgStatus>,
    /// The host's policy, as the agent reported it after its Hello; `None`
    /// until it has, or for an agent too old to.
    pub host_policy: Option<HostPolicyReport>,
    /// Cancelled when the registry gives up on this connection because the
    /// agent stopped taking messages; the connection must then close.
    pub stalled: CancellationToken,
}

/// Where a message for a connected agent goes, taken out of the registry so
/// it is sent without holding the registry's lock.
struct Route {
    sender: mpsc::Sender<ServerToAgent>,
    stalled: CancellationToken,
    instance_id: Option<String>,
}

impl Route {
    fn of(connection: &AgentConnection) -> Self {
        Self {
            sender: connection.sender.clone(),
            stalled: connection.stalled.clone(),
            instance_id: connection.instance_id.clone(),
        }
    }
}

/// A point in the registry's history of revocations, taken before an agent's
/// token is checked. A session whose agent was revoked after this point was
/// authenticated with a token that no longer holds, and must not start.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct RevocationEpoch(u64);

/// The agent's sessions were revoked (its token regenerated, or the agent
/// deleted) after the token it presented was checked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the agent's token was revoked after it was checked")]
pub struct Revoked;

/// A connection the registry accepted.
#[derive(Debug)]
pub struct Registration {
    /// Whether this replaced an already-registered connection for the same
    /// agent (a reconnect).
    pub replaced: bool,
    /// Cancelled when the agent's sessions are revoked; the connection must
    /// then close.
    pub revoked: CancellationToken,
    /// Cancelled when the registry gives up on the connection because the
    /// agent stopped taking messages; it was unregistered, and must close.
    pub stalled: CancellationToken,
}

/// Which agents' sessions were revoked, and the means to end the ones still
/// open.
#[derive(Debug, Default)]
struct Revocations {
    /// Advanced by every revocation.
    epoch: u64,
    /// The epoch each agent's sessions were last revoked at.
    revoked_at: HashMap<i64, u64>,
    /// Per agent, the token every session it has open is a child of. A
    /// revocation cancels it, and the agent's next session gets a fresh one.
    sessions: HashMap<i64, CancellationToken>,
}

impl Revocations {
    /// A token cancelled when `agent_id`'s sessions are next revoked, unless
    /// they already were after `since`.
    fn session_token(
        &mut self,
        agent_id: i64,
        since: Option<RevocationEpoch>,
    ) -> Result<CancellationToken, Revoked> {
        let revoked_since = since.is_some_and(|RevocationEpoch(since)| {
            self.revoked_at
                .get(&agent_id)
                .is_some_and(|&revoked_at| revoked_at > since)
        });
        if revoked_since {
            return Err(Revoked);
        }
        Ok(self.sessions.entry(agent_id).or_default().child_token())
    }
}

/// Registry of all currently connected agents, keyed by agent ID.
///
/// Keyed by ID rather than hostname because more than one agent can share
/// an OS hostname (agents in different domains) -- hostname alone can't
/// safely address a specific live connection.
#[derive(Debug, Clone)]
pub struct AgentRegistry {
    connections: Arc<RwLock<HashMap<i64, AgentConnection>>>,
    /// The agent process each agent last connected as, kept after it
    /// disconnects so its next connection can tell a restart (a new process,
    /// which lost whatever the old one was running) from a reconnect of the
    /// same process (which carried on).
    last_instances: Arc<RwLock<HashMap<i64, String>>>,
    revocations: Arc<Mutex<Revocations>>,
    /// The results the server is waiting on: `borg check`s and verifies sent,
    /// and the canary results of backups that settled, which have not come
    /// back yet. Kept across a reconnect of the same agent process, as a run
    /// carries on when only the connection dropped, and forgotten when the
    /// agent comes back as a new process. A result nobody is waiting on is
    /// refused (see [`Self::take_awaited`]).
    awaited: Arc<Mutex<AwaitedResults>>,
    /// The archives mounted on the agents, kept across a reconnect too.
    mounts: ArchiveMounts,
    /// When each agent that is not connected was last, for
    /// [`Self::presence`].
    left_at: Arc<Mutex<HashMap<i64, Instant>>>,
    /// When this registry, and so the server, started.
    started_at: Instant,
}

impl Default for AgentRegistry {
    fn default() -> Self {
        Self::new()
    }
}

/// Whether an agent is there to do the jobs it was handed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Presence {
    /// Connected, as the process named, if it names itself.
    Connected(Option<String>),
    /// Not connected, but it may still be at work and come back as the
    /// process named, if the server knows it.
    Away(Option<String>),
    /// Not connected for longer than an agent gets to come back.
    Gone,
}

/// A result an agent reports only when the server asked for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum AwaitedResult {
    /// A `CheckCompleted`, owed for each `RunCheckNow` sent.
    Check,
    /// A `VerifyCompleted`, owed for each `RunVerifyNow` sent.
    Verify,
    /// A `CanaryVerified`, which an agent sends right after the result of a
    /// backup that wrote a canary file.
    Canary,
}

impl AwaitedResult {
    /// Most results of this kind one `(agent, repository)` pair can be owed
    /// at once; recording one more forgets the oldest. A scheduled check or
    /// verify and a "Run now" can overlap, so each one sent admits its own
    /// result, but an agent runs them one at a time, so even an agent that
    /// fell far behind owes few. An agent runs one backup of a repository at
    /// a time and reports its canary before the next one starts, so only the
    /// latest backup's canary is ever owed.
    fn most_outstanding(self) -> usize {
        match self {
            Self::Check | Self::Verify => 64,
            Self::Canary => 1,
        }
    }
}

/// One `(agent, repository)` pair's results of one kind.
type AwaitedKey = (i64, i64, AwaitedResult);

/// The results each `(agent, repository)` pair owes, oldest first, each
/// tagged with the agent process it was asked of (`None` for an agent that
/// names none).
#[derive(Debug, Default)]
struct AwaitedResults(HashMap<AwaitedKey, VecDeque<Option<String>>>);

impl AwaitedResults {
    fn record(&mut self, key: AwaitedKey, instance_id: Option<String>) {
        let (_, _, kind) = key;
        let outstanding = self.0.entry(key).or_default();
        outstanding.push_back(instance_id);
        let excess = outstanding.len().saturating_sub(kind.most_outstanding());
        outstanding.drain(..excess);
    }

    /// Settles one outstanding result of `key`; whether there was one.
    fn take(&mut self, key: AwaitedKey) -> bool {
        let Entry::Occupied(mut outstanding) = self.0.entry(key) else {
            return false;
        };
        outstanding.get_mut().pop_front();
        if outstanding.get().is_empty() {
            outstanding.remove();
        }
        true
    }

    /// Forgets every result `agent_id` owes that was asked of a process
    /// other than `instance_id`.
    fn forget_other_instances(&mut self, agent_id: i64, instance_id: Option<&str>) {
        self.0.retain(|&(agent, _, _), outstanding| {
            if agent == agent_id {
                outstanding.retain(|asked_of| asked_of.as_deref() == instance_id);
            }
            !outstanding.is_empty()
        });
    }
}

impl AgentRegistry {
    /// The archives mounted on the agents.
    #[must_use]
    pub fn mounts(&self) -> &ArchiveMounts {
        &self.mounts
    }

    /// Create an empty agent registry.
    #[must_use]
    pub fn new() -> Self {
        Self {
            connections: Arc::new(RwLock::new(HashMap::new())),
            last_instances: Arc::new(RwLock::new(HashMap::new())),
            revocations: Arc::new(Mutex::new(Revocations::default())),
            awaited: Arc::new(Mutex::new(AwaitedResults::default())),
            mounts: ArchiveMounts::default(),
            left_at: Arc::default(),
            started_at: Instant::now(),
        }
    }

    /// Whether `agent_id` is connected or may come back as the same process.
    /// Every agent gets that chance after a server restart too.
    pub(crate) async fn presence(&self, agent_id: i64) -> Presence {
        if let Some(process) = self.instance_id(agent_id).await {
            return Presence::Connected(process);
        }
        let left_at = self.left_at.lock().await.get(&agent_id).copied();
        if left_at.unwrap_or(self.started_at).elapsed() >= RECONNECT_GRACE {
            return Presence::Gone;
        }
        Presence::Away(self.last_instance(agent_id).await)
    }

    /// Makes `agent_id` count as gone since `at`.
    #[cfg(test)]
    pub(crate) async fn set_left_at(&self, agent_id: i64, at: Instant) {
        self.left_at.lock().await.insert(agent_id, at);
    }

    async fn note_left(&self, agent_id: i64) {
        self.left_at.lock().await.insert(agent_id, Instant::now());
    }

    /// Register a newly connected agent. Returns `true` if this replaced an
    /// already-registered connection for the same agent ID (a reconnect) -
    /// callers use this to detect that the previous session is gone and any
    /// in-flight operations tied to it are now abandoned, since
    /// [`is_connected`](Self::is_connected) alone can't tell a fresh session
    /// apart from the one that was there before.
    pub async fn register(
        &self,
        agent_id: i64,
        sender: mpsc::Sender<ServerToAgent>,
        supports_restart: bool,
        restart_unavailable_reason: Option<String>,
        instance_id: Option<String>,
    ) -> bool {
        let connection = AgentConnection {
            sender,
            supports_restart,
            restart_unavailable_reason,
            instance_id,
            snapshot_tools: Vec::new(),
            borg: None,
            borg_2: None,
            host_policy: None,
            stalled: CancellationToken::new(),
        };
        self.insert(agent_id, None, connection)
            .await
            .is_ok_and(|registration| registration.replaced)
    }

    /// As [`register`](Self::register), for an agent whose token was checked
    /// after `since`: refused if its sessions were revoked in the meantime,
    /// so a token rotated while it was being checked opens no session.
    ///
    /// # Errors
    ///
    /// Returns [`Revoked`] if the agent's sessions were revoked after
    /// `since`.
    pub async fn register_authenticated(
        &self,
        agent_id: i64,
        since: RevocationEpoch,
        sender: mpsc::Sender<ServerToAgent>,
        supports_restart: bool,
        restart_unavailable_reason: Option<String>,
        instance_id: Option<String>,
    ) -> Result<Registration, Revoked> {
        let connection = AgentConnection {
            sender,
            supports_restart,
            restart_unavailable_reason,
            instance_id,
            snapshot_tools: Vec::new(),
            borg: None,
            borg_2: None,
            host_policy: None,
            stalled: CancellationToken::new(),
        };
        self.insert(agent_id, Some(since), connection).await
    }

    async fn insert(
        &self,
        agent_id: i64,
        since: Option<RevocationEpoch>,
        connection: AgentConnection,
    ) -> Result<Registration, Revoked> {
        // Held across the revocation check so a revocation cannot slip in
        // between it and the insert.
        let mut connections = self.connections.write().await;
        let revoked = self
            .revocations
            .lock()
            .await
            .session_token(agent_id, since)?;
        let stalled = connection.stalled.clone();
        let replaced = connections.insert(agent_id, connection).is_some();
        // Until the agent lists them on this connection.
        self.mounts.lose_sight_of(agent_id);
        Ok(Registration {
            replaced,
            revoked,
            stalled,
        })
    }

    /// The current point in the history of revocations. Take it before
    /// checking an agent's token, and hand it to
    /// [`register_authenticated`](Self::register_authenticated) or
    /// [`session_token`](Self::session_token).
    pub async fn revocation_epoch(&self) -> RevocationEpoch {
        RevocationEpoch(self.revocations.lock().await.epoch)
    }

    /// A token cancelled when `agent_id`'s sessions are revoked, for a
    /// session outside the registry (an SSH agent relay) whose token was
    /// checked after `since`.
    ///
    /// # Errors
    ///
    /// Returns [`Revoked`] if the agent's sessions were revoked after
    /// `since`.
    pub async fn session_token(
        &self,
        agent_id: i64,
        since: RevocationEpoch,
    ) -> Result<CancellationToken, Revoked> {
        self.revocations
            .lock()
            .await
            .session_token(agent_id, Some(since))
    }

    /// Ends every session `agent_id` has open, because the token they were
    /// opened with no longer holds: its connection leaves the registry, and
    /// it and any SSH agent relay it has open are told to close. A session
    /// whose token was checked before this call cannot start afterwards.
    /// Returns whether the agent had a connection registered.
    pub async fn revoke(&self, agent_id: i64) -> bool {
        let mut connections = self.connections.write().await;
        let removed = connections.remove(&agent_id).is_some();
        let mut revocations = self.revocations.lock().await;
        revocations.epoch = revocations.epoch.saturating_add(1);
        let epoch = revocations.epoch;
        revocations.revoked_at.insert(agent_id, epoch);
        if let Some(sessions) = revocations.sessions.remove(&agent_id) {
            sessions.cancel();
        }
        removed
    }

    /// The agent process `agent_id` last connected as, since this server
    /// started: `None` before its first connection, or when it names none.
    pub async fn last_instance(&self, agent_id: i64) -> Option<String> {
        self.last_instances.read().await.get(&agent_id).cloned()
    }

    /// Records `instance_id` as the agent process `agent_id` now runs as, and
    /// returns whether that replaces a different process this server saw it
    /// connect as before - the agent restarted, so anything the earlier
    /// process had running died with it. `false` for the first connection
    /// since this server started, and for an agent that names no instance.
    pub async fn record_instance(&self, agent_id: i64, instance_id: Option<&str>) -> bool {
        let Some(instance_id) = instance_id else {
            return false;
        };
        self.last_instances
            .write()
            .await
            .insert(agent_id, instance_id.to_owned())
            .is_some_and(|previous| previous != instance_id)
    }

    /// Remove a disconnected agent from the registry.
    pub async fn unregister(&self, agent_id: i64) {
        self.connections.write().await.remove(&agent_id);
        self.note_left(agent_id).await;
    }

    /// Removes `agent_id`'s entry only if it still belongs to the connection
    /// that owns `sender`. Returns whether it did.
    ///
    /// A connection that lingers after its host rebooted (the TCP session was
    /// never closed) is torn down long after the agent has reconnected. Its
    /// cleanup must not evict the live replacement, which [`unregister`]
    /// would do because it keys on the agent ID alone.
    ///
    /// [`unregister`]: Self::unregister
    pub async fn unregister_if_current(
        &self,
        agent_id: i64,
        sender: &mpsc::Sender<ServerToAgent>,
    ) -> bool {
        let removed = remove_if_current(&mut *self.connections.write().await, agent_id, sender);
        if removed {
            self.note_left(agent_id).await;
        }
        removed
    }

    /// Sends `msg` to `agent_id`. The message waits at most
    /// [`SEND_TIMEOUT`] for room in the agent's channel, and never while the
    /// registry is locked, so one agent that stopped reading cannot hold up
    /// the others. An agent whose channel stays full that long is given up:
    /// its connection is unregistered and told to close.
    ///
    /// # Errors
    ///
    /// Returns the message back if the agent is not connected, its
    /// connection is closing, or it stopped taking messages.
    pub async fn send_to(
        &self,
        agent_id: i64,
        msg: ServerToAgent,
    ) -> Result<(), Box<mpsc::error::SendError<ServerToAgent>>> {
        let route = self.connections.read().await.get(&agent_id).map(Route::of);
        self.deliver(agent_id, route, msg).await
    }

    /// Sends `msg` to `agent_id` only if its connection is still the agent
    /// process `instance_id` names, as [`send_to`](Self::send_to) does. A
    /// restore is recorded against the process it goes to; a connection
    /// replaced since (the agent restarted) must not receive it under the old
    /// process's name.
    ///
    /// # Errors
    ///
    /// Returns the message back if the agent is not connected, is now a
    /// different process, its connection is closing, or it stopped taking
    /// messages.
    pub async fn send_to_instance(
        &self,
        agent_id: i64,
        instance_id: Option<&str>,
        msg: ServerToAgent,
    ) -> Result<(), Box<mpsc::error::SendError<ServerToAgent>>> {
        let route = self
            .connections
            .read()
            .await
            .get(&agent_id)
            .filter(|conn| conn.instance_id.as_deref() == instance_id)
            .map(Route::of);
        self.deliver(agent_id, route, msg).await
    }

    async fn deliver(
        &self,
        agent_id: i64,
        route: Option<Route>,
        msg: ServerToAgent,
    ) -> Result<(), Box<mpsc::error::SendError<ServerToAgent>>> {
        let Some(route) = route else {
            return Err(Box::new(mpsc::error::SendError(msg)));
        };
        // Recorded before the request goes out, so its result can never
        // arrive ahead of the record.
        let awaited = awaited_result(agent_id, &msg);
        if let Some(key) = awaited {
            self.awaited
                .lock()
                .await
                .record(key, route.instance_id.clone());
        }
        let sent = self.send_on(agent_id, &route, msg).await;
        if sent.is_err()
            && let Some(key) = awaited
        {
            self.awaited.lock().await.take(key);
        }
        sent
    }

    /// Records that `agent_id` owes one more `kind` result for `repo_id`.
    /// A check or verify sent is recorded on its way out; this is for a
    /// result the server comes to expect otherwise, a backup's canary.
    pub(crate) async fn expect_result(&self, agent_id: i64, repo_id: i64, kind: AwaitedResult) {
        let instance_id = self
            .connections
            .read()
            .await
            .get(&agent_id)
            .and_then(|connection| connection.instance_id.clone());
        self.awaited
            .lock()
            .await
            .record((agent_id, repo_id, kind), instance_id);
    }

    /// Forgets the results `agent_id` owes from any process other than
    /// `instance_id`, the one it now runs as. A process that is gone never
    /// reports what it was asked for; what the new process was already asked
    /// for is kept.
    pub(crate) async fn forget_results_of_other_instances(
        &self,
        agent_id: i64,
        instance_id: Option<&str>,
    ) {
        self.awaited
            .lock()
            .await
            .forget_other_instances(agent_id, instance_id);
    }

    /// Whether `agent_id` owes a `kind` result for `repo_id`; if so, it now
    /// owes one fewer. Each request sent admits one result.
    pub(crate) async fn take_awaited(
        &self,
        agent_id: i64,
        repo_id: i64,
        kind: AwaitedResult,
    ) -> bool {
        self.awaited.lock().await.take((agent_id, repo_id, kind))
    }

    async fn send_on(
        &self,
        agent_id: i64,
        route: &Route,
        msg: ServerToAgent,
    ) -> Result<(), Box<mpsc::error::SendError<ServerToAgent>>> {
        match route.sender.send_timeout(msg, SEND_TIMEOUT).await {
            Ok(()) => Ok(()),
            Err(SendTimeoutError::Closed(msg)) => Err(Box::new(mpsc::error::SendError(msg))),
            Err(SendTimeoutError::Timeout(msg)) => {
                tracing::warn!(
                    agent_id,
                    "agent stopped taking messages, closing its connection"
                );
                self.give_up(agent_id, route).await;
                Err(Box::new(mpsc::error::SendError(msg)))
            }
        }
    }

    /// Unregisters the connection `route` leads to, if it is still the
    /// agent's, and tells it to close. Both happen under the registry's lock,
    /// so a session that ends meanwhile sees either its entry still there or
    /// the connection already marked stalled. Cancelling after the lock is
    /// released would open a gap in which it sees neither, takes itself for a
    /// replaced stale connection and skips the disconnect cleanup, which is
    /// why this does not just call [`unregister_if_current`].
    ///
    /// [`unregister_if_current`]: Self::unregister_if_current
    async fn give_up(&self, agent_id: i64, route: &Route) {
        let mut connections = self.connections.write().await;
        if remove_if_current(&mut connections, agent_id, &route.sender) {
            self.note_left(agent_id).await;
        }
        route.stalled.cancel();
    }

    /// Return the IDs of all currently connected agents.
    pub async fn connected_agents(&self) -> Vec<i64> {
        self.connections.read().await.keys().copied().collect()
    }

    /// Check whether a given agent is currently connected.
    pub async fn is_connected(&self, agent_id: i64) -> bool {
        self.connections.read().await.contains_key(&agent_id)
    }

    /// The agent process behind `agent_id`'s connection: `None` when it is
    /// not connected, `Some(None)` when the agent names no instance.
    pub async fn instance_id(&self, agent_id: i64) -> Option<Option<String>> {
        self.connections
            .read()
            .await
            .get(&agent_id)
            .map(|conn| conn.instance_id.clone())
    }

    /// Records the filesystem snapshots a connected agent's host can take.
    pub async fn set_snapshot_tools(&self, agent_id: i64, tools: Vec<FsSnapshotKind>) {
        if let Some(conn) = self.connections.write().await.get_mut(&agent_id) {
            conn.snapshot_tools = tools;
        }
    }

    /// Records whether a connected agent's host can run borg.
    pub async fn set_borg(&self, agent_id: i64, status: Option<BorgStatus>) {
        if let Some(conn) = self.connections.write().await.get_mut(&agent_id) {
            conn.borg = status;
        }
    }

    /// Records whether a connected agent's host can run borg 2.
    pub async fn set_borg_2(&self, agent_id: i64, status: BorgStatus) {
        if let Some(conn) = self.connections.write().await.get_mut(&agent_id) {
            conn.borg_2 = Some(status);
        }
    }

    /// Whether a connected agent's host can run borg 2; `None` for an agent
    /// that is not connected or has said nothing of it: it has none, or is
    /// too old to know borg 2.
    pub async fn borg_2(&self, agent_id: i64) -> Option<BorgStatus> {
        self.connections
            .read()
            .await
            .get(&agent_id)
            .and_then(|conn| conn.borg_2.clone())
    }

    /// Records the host policy a connected agent reported.
    pub async fn set_host_policy(&self, agent_id: i64, report: HostPolicyReport) {
        if let Some(conn) = self.connections.write().await.get_mut(&agent_id) {
            conn.host_policy = Some(report);
        }
    }

    /// The host policy a connected agent reported; `None` for an agent that
    /// is not connected or has not reported one.
    pub async fn host_policy(&self, agent_id: i64) -> Option<HostPolicyReport> {
        self.connections
            .read()
            .await
            .get(&agent_id)
            .and_then(|conn| conn.host_policy.clone())
    }

    /// Whether a connected agent's host can run borg; `None` for an agent
    /// that is not connected or too old to say.
    pub async fn borg(&self, agent_id: i64) -> Option<BorgStatus> {
        self.connections
            .read()
            .await
            .get(&agent_id)
            .and_then(|conn| conn.borg.clone())
    }

    /// The filesystem snapshots a connected agent's host can take; empty for
    /// an agent that is not connected or too old to say.
    pub async fn snapshot_tools(&self, agent_id: i64) -> Vec<FsSnapshotKind> {
        self.connections
            .read()
            .await
            .get(&agent_id)
            .map(|conn| conn.snapshot_tools.clone())
            .unwrap_or_default()
    }

    /// Return the restart capability for a given agent (`supports_restart`, reason).
    pub async fn restart_capability(&self, agent_id: i64) -> (bool, Option<String>) {
        let connections = self.connections.read().await;
        connections.get(&agent_id).map_or(
            (false, Some("agent is not connected".to_owned())),
            |conn| {
                (
                    conn.supports_restart,
                    conn.restart_unavailable_reason.clone(),
                )
            },
        )
    }
}

/// Removes `agent_id`'s entry from `connections` only if it still belongs to
/// the connection that owns `sender`, and returns whether it did. The caller
/// holds the registry's write lock, so it can pair the removal with other
/// steps that must happen under the same lock.
fn remove_if_current(
    connections: &mut HashMap<i64, AgentConnection>,
    agent_id: i64,
    sender: &mpsc::Sender<ServerToAgent>,
) -> bool {
    let is_current = connections
        .get(&agent_id)
        .is_some_and(|conn| conn.sender.same_channel(sender));
    if is_current {
        connections.remove(&agent_id);
    }
    is_current
}

/// The result `msg` asks `agent_id` for, if it asks for one.
fn awaited_result(agent_id: i64, msg: &ServerToAgent) -> Option<AwaitedKey> {
    if let ServerToAgent::RunCheckNow { repo_id, .. } = msg {
        Some((agent_id, repo_id.0, AwaitedResult::Check))
    } else if let ServerToAgent::RunVerifyNow { repo_id, .. } = msg {
        Some((agent_id, repo_id.0, AwaitedResult::Verify))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use shared::{borg::BorgStatus, protocol::ServerToAgent, snapshot::FsSnapshotKind};
    use tokio::{
        sync::{mpsc, mpsc::error::SendError},
        task::JoinHandle,
    };

    use super::{
        AgentRegistry, AwaitedResult, Instant, Presence, RECONNECT_GRACE, Registration, Revoked,
        SEND_TIMEOUT,
    };

    /// Lets every other task run until it parks.
    async fn settle() {
        for _ in 0..8 {
            tokio::task::yield_now().await;
        }
    }

    /// Agent 1, connected with a full channel nobody drains, and a message
    /// for it already waiting for room.
    async fn stuck_agent(
        registry: &AgentRegistry,
    ) -> (
        Registration,
        mpsc::Receiver<ServerToAgent>,
        JoinHandle<Result<(), Box<SendError<ServerToAgent>>>>,
    ) {
        let since = registry.revocation_epoch().await;
        let (tx, rx) = mpsc::channel(1);
        let registration = registry
            .register_authenticated(1, since, tx, false, None, None)
            .await
            .expect("not revoked");
        registry
            .send_to(1, ServerToAgent::Ping)
            .await
            .expect("the first message fits");
        let waiting = tokio::spawn({
            let registry = registry.clone();
            async move { registry.send_to(1, ServerToAgent::Ping).await }
        });
        settle().await;
        (registration, rx, waiting)
    }

    /// An agent that stopped reading its socket: a message for it waits for
    /// room in its full channel, and while it does, every other agent can
    /// still be registered, reached and unregistered at once. Once the wait
    /// runs out the stuck agent is given up and told to close.
    #[tokio::test(start_paused = true)]
    async fn an_agent_that_stops_reading_does_not_hold_up_the_others() {
        let registry = AgentRegistry::new();
        let (stuck, _never_drained, waiting) = stuck_agent(&registry).await;
        assert!(!waiting.is_finished());

        let started = tokio::time::Instant::now();
        let (other_tx, mut other_rx) = mpsc::channel(4);
        assert!(
            !registry
                .register(2, other_tx.clone(), false, None, None)
                .await
        );
        assert!(registry.send_to(2, ServerToAgent::Ping).await.is_ok());
        assert!(registry.is_connected(1).await);
        assert!(registry.unregister_if_current(2, &other_tx).await);
        assert_eq!(started.elapsed(), std::time::Duration::ZERO);
        assert!(matches!(other_rx.try_recv(), Ok(ServerToAgent::Ping)));

        assert!(waiting.await.expect("no panic").is_err());
        assert_eq!(started.elapsed(), SEND_TIMEOUT);
        assert!(stuck.stalled.is_cancelled());
        assert!(!stuck.revoked.is_cancelled());
        assert!(!registry.is_connected(1).await);
    }

    /// Room that frees up within the wait is all a healthy agent needs: the
    /// message goes through and its connection stays.
    #[tokio::test(start_paused = true)]
    async fn a_full_channel_that_drains_in_time_still_delivers() {
        let registry = AgentRegistry::new();
        let since = registry.revocation_epoch().await;
        let (tx, mut rx) = mpsc::channel(1);
        let registration = registry
            .register_authenticated(1, since, tx, false, None, None)
            .await
            .expect("not revoked");
        registry.send_to(1, ServerToAgent::Ping).await.unwrap();
        let waiting = tokio::spawn({
            let registry = registry.clone();
            async move {
                registry
                    .send_to_instance(1, None, ServerToAgent::CheckBorg)
                    .await
            }
        });
        settle().await;

        tokio::time::advance(SEND_TIMEOUT / 2).await;
        assert!(matches!(rx.recv().await, Some(ServerToAgent::Ping)));

        assert!(waiting.await.expect("no panic").is_ok());
        assert!(matches!(rx.recv().await, Some(ServerToAgent::CheckBorg)));
        assert!(!registration.stalled.is_cancelled());
        assert!(registry.is_connected(1).await);
    }

    /// A connection given up as stalled after the agent reconnected is told
    /// to close, but its replacement stays registered.
    #[tokio::test(start_paused = true)]
    async fn giving_up_a_stale_connection_keeps_its_replacement() {
        let registry = AgentRegistry::new();
        let (stuck, _never_drained, waiting) = stuck_agent(&registry).await;
        let since = registry.revocation_epoch().await;
        let (live_tx, _live_rx) = mpsc::channel(4);
        let live = registry
            .register_authenticated(1, since, live_tx.clone(), false, None, None)
            .await
            .expect("not revoked");

        assert!(waiting.await.expect("no panic").is_err());

        assert!(stuck.stalled.is_cancelled());
        assert!(!live.stalled.is_cancelled());
        assert!(registry.unregister_if_current(1, &live_tx).await);
    }

    #[tokio::test]
    async fn an_agent_is_away_before_it_is_gone() {
        let registry = AgentRegistry::default();
        assert_eq!(registry.presence(1).await, Presence::Away(None));

        let (tx, _rx) = mpsc::channel(1);
        registry
            .register(1, tx, false, None, Some("a".to_owned()))
            .await;
        registry.record_instance(1, Some("a")).await;
        let process = Some("a".to_owned());
        assert_eq!(
            registry.presence(1).await,
            Presence::Connected(process.clone())
        );

        registry.unregister(1).await;
        assert_eq!(registry.presence(1).await, Presence::Away(process));
        let long_ago = Instant::now().checked_sub(RECONNECT_GRACE).unwrap();
        registry.set_left_at(1, long_ago).await;
        assert_eq!(registry.presence(1).await, Presence::Gone);
    }

    #[tokio::test]
    async fn revoking_an_agent_drops_its_connection_and_ends_its_sessions() {
        let registry = AgentRegistry::new();
        let since = registry.revocation_epoch().await;
        let (tx, mut rx) = mpsc::channel(4);
        let registration = registry
            .register_authenticated(1, since, tx, false, None, None)
            .await
            .expect("not revoked");
        let relay = registry.session_token(1, since).await.expect("not revoked");
        let (other_tx, _other_rx) = mpsc::channel(4);
        let other = registry
            .register_authenticated(2, since, other_tx, false, None, None)
            .await
            .expect("not revoked");

        assert!(registry.revoke(1).await);

        assert!(!registry.is_connected(1).await);
        assert!(registration.revoked.is_cancelled());
        assert!(relay.is_cancelled());
        // Nothing sends to it any more, and the channel's last sender is gone.
        assert!(registry.send_to(1, ServerToAgent::Ping).await.is_err());
        assert!(rx.recv().await.is_none());
        // Another agent's session is untouched.
        assert!(registry.is_connected(2).await);
        assert!(!other.revoked.is_cancelled());
        // An agent with no connection has nothing to drop.
        assert!(!registry.revoke(1).await);
    }

    #[tokio::test]
    async fn a_token_checked_before_a_revocation_opens_no_session() {
        let registry = AgentRegistry::new();
        let before = registry.revocation_epoch().await;
        registry.revoke(1).await;
        let after = registry.revocation_epoch().await;
        let (tx, _rx) = mpsc::channel(4);

        let stale = registry
            .register_authenticated(1, before, tx.clone(), false, None, None)
            .await;

        assert!(matches!(stale, Err(Revoked)));
        assert_eq!(
            registry.session_token(1, before).await.unwrap_err(),
            Revoked
        );
        assert!(!registry.is_connected(1).await);
        // Another agent was not revoked.
        assert!(registry.session_token(2, before).await.is_ok());
        // A token checked since is the agent's new one.
        let fresh = registry
            .register_authenticated(1, after, tx, false, None, None)
            .await
            .expect("not revoked");
        assert!(!fresh.revoked.is_cancelled());
        assert!(registry.session_token(1, after).await.is_ok());
    }

    #[tokio::test]
    async fn record_instance_reports_a_restart_only_for_a_new_process() {
        let registry = AgentRegistry::new();

        assert!(!registry.record_instance(1, Some("instance-a")).await);
        assert!(!registry.record_instance(1, Some("instance-a")).await);
        assert!(registry.record_instance(1, Some("instance-b")).await);
        assert!(!registry.record_instance(2, Some("instance-b")).await);
    }

    #[tokio::test]
    async fn record_instance_ignores_an_agent_that_names_no_instance() {
        let registry = AgentRegistry::new();
        assert!(!registry.record_instance(1, Some("instance-a")).await);

        assert!(!registry.record_instance(1, None).await);
        assert!(!registry.record_instance(1, Some("instance-a")).await);
    }

    #[tokio::test]
    async fn send_to_instance_reaches_only_the_named_process() {
        let registry = AgentRegistry::new();
        let (tx, mut rx) = mpsc::channel(4);
        registry
            .register(1, tx, false, None, Some("instance-b".to_owned()))
            .await;

        let stale = registry
            .send_to_instance(1, Some("instance-a"), ServerToAgent::Ping)
            .await;
        let current = registry
            .send_to_instance(1, Some("instance-b"), ServerToAgent::Ping)
            .await;
        let absent = registry
            .send_to_instance(2, Some("instance-b"), ServerToAgent::Ping)
            .await;

        assert!(stale.is_err());
        assert!(current.is_ok());
        assert!(absent.is_err());
        // Only the message for the current process was delivered.
        assert!(matches!(rx.try_recv(), Ok(ServerToAgent::Ping)));
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn a_stale_connection_does_not_unregister_its_replacement() {
        let registry = AgentRegistry::new();
        let (stale_tx, _stale_rx) = mpsc::channel(1);
        let (live_tx, _live_rx) = mpsc::channel(1);
        registry
            .register(1, stale_tx.clone(), true, None, None)
            .await;
        registry
            .register(1, live_tx.clone(), true, None, None)
            .await;

        let stale_removed = registry.unregister_if_current(1, &stale_tx).await;

        assert!(!stale_removed);
        assert!(registry.is_connected(1).await);
        let live_removed = registry.unregister_if_current(1, &live_tx).await;
        assert!(live_removed);
        assert!(!registry.is_connected(1).await);
    }

    #[tokio::test]
    async fn unregistering_an_agent_that_is_gone_removes_nothing() {
        let registry = AgentRegistry::new();
        let (tx, _rx) = mpsc::channel(1);

        assert!(!registry.unregister_if_current(1, &tx).await);
    }

    #[tokio::test]
    async fn the_snapshot_tools_of_a_connected_agent_are_kept() {
        let registry = AgentRegistry::new();
        let (tx, _rx) = mpsc::channel(4);
        registry.register(1, tx, false, None, None).await;
        registry
            .set_snapshot_tools(1, vec![FsSnapshotKind::Zfs, FsSnapshotKind::Lvm])
            .await;
        // One that is not connected has nothing to record them on.
        registry
            .set_snapshot_tools(2, vec![FsSnapshotKind::Btrfs])
            .await;
        assert_eq!(
            registry.snapshot_tools(1).await,
            [FsSnapshotKind::Zfs, FsSnapshotKind::Lvm]
        );
        assert_eq!(registry.snapshot_tools(2).await.len(), 0);
    }

    #[tokio::test]
    async fn the_borg_status_of_a_connected_agent_is_kept_and_replaced() {
        let registry = AgentRegistry::new();
        let (tx, _rx) = mpsc::channel(4);
        registry.register(1, tx, false, None, None).await;
        assert_eq!(registry.borg(1).await, None);

        let missing = BorgStatus::Missing {
            binary: "borg".into(),
        };
        registry.set_borg(1, Some(missing.clone())).await;
        // One that is not connected has nothing to record it on.
        registry.set_borg(2, Some(missing.clone())).await;
        assert_eq!(registry.borg(1).await, Some(missing));
        assert_eq!(registry.borg(2).await, None);

        let found = BorgStatus::Available {
            version: "1.4.1".into(),
        };
        registry.set_borg(1, Some(found.clone())).await;
        assert_eq!(registry.borg(1).await, Some(found));
    }

    #[tokio::test]
    async fn register_reports_first_registration_as_not_a_replacement() {
        let registry = AgentRegistry::new();
        let (tx, _rx) = mpsc::channel(1);

        let replaced = registry.register(1, tx, true, None, None).await;

        assert!(!replaced);
        assert!(registry.is_connected(1).await);
    }

    #[tokio::test]
    async fn register_reports_reconnect_as_a_replacement() {
        let registry = AgentRegistry::new();
        let (tx1, _rx1) = mpsc::channel(1);
        let (tx2, _rx2) = mpsc::channel(1);

        let first = registry.register(1, tx1, true, None, None).await;
        let second = registry.register(1, tx2, true, None, None).await;

        assert!(!first);
        assert!(second);
    }

    #[tokio::test]
    async fn register_does_not_report_replacement_for_a_different_agent() {
        let registry = AgentRegistry::new();
        let (tx1, _rx1) = mpsc::channel(1);
        let (tx2, _rx2) = mpsc::channel(1);

        registry.register(1, tx1, true, None, None).await;
        let replaced = registry.register(2, tx2, true, None, None).await;

        assert!(!replaced);
    }

    #[tokio::test]
    async fn two_agents_sharing_a_hostname_get_independent_registry_slots() {
        // Regression test: before the registry was keyed by agent ID, two
        // agents reporting the same OS hostname (different domains) would
        // collide on a single hostname-keyed slot.
        let registry = AgentRegistry::new();
        let (tx1, _rx1) = mpsc::channel(1);
        let (tx2, _rx2) = mpsc::channel(1);

        registry.register(1, tx1, true, None, None).await;
        registry.register(2, tx2, true, None, None).await;

        assert!(registry.is_connected(1).await);
        assert!(registry.is_connected(2).await);
    }

    /// The kinds of result the server asks for by sending a request.
    const REQUESTED: [AwaitedResult; 2] = [AwaitedResult::Check, AwaitedResult::Verify];

    fn request_of(kind: AwaitedResult, repo_id: i64) -> ServerToAgent {
        let repo_id = shared::types::RepoId(repo_id);
        match kind {
            AwaitedResult::Check => ServerToAgent::RunCheckNow {
                repo_id,
                request_id: None,
            },
            AwaitedResult::Verify => ServerToAgent::RunVerifyNow {
                repo_id,
                request_id: None,
            },
            AwaitedResult::Canary => ServerToAgent::RunBackupNow {
                repo_id,
                schedule_id: None,
                request_id: None,
                run_id: None,
            },
        }
    }

    #[tokio::test]
    async fn a_request_sent_to_an_agent_admits_one_result() {
        for kind in REQUESTED {
            let registry = AgentRegistry::new();
            let (tx, _rx) = mpsc::channel(4);
            registry.register(1, tx, true, None, None).await;

            registry.send_to(1, request_of(kind, 7)).await.unwrap();

            assert!(!registry.take_awaited(2, 7, kind).await, "another agent's");
            assert!(
                !registry.take_awaited(1, 8, kind).await,
                "another repository's"
            );
            assert!(registry.take_awaited(1, 7, kind).await, "{kind:?}");
            assert!(!registry.take_awaited(1, 7, kind).await, "only once");
        }
    }

    #[tokio::test]
    async fn each_outstanding_request_admits_its_own_result() {
        for kind in REQUESTED {
            let registry = AgentRegistry::new();
            let (tx, _rx) = mpsc::channel(4);
            registry.register(1, tx, true, None, None).await;

            registry.send_to(1, request_of(kind, 7)).await.unwrap();
            registry.send_to(1, request_of(kind, 7)).await.unwrap();

            assert!(registry.take_awaited(1, 7, kind).await);
            assert!(registry.take_awaited(1, 7, kind).await);
            assert!(
                !registry.take_awaited(1, 7, kind).await,
                "only as many results as requests sent"
            );
        }
    }

    #[tokio::test]
    async fn a_request_that_fails_to_go_out_leaves_the_others_outstanding() {
        for kind in REQUESTED {
            let registry = AgentRegistry::new();
            let (tx, rx) = mpsc::channel(4);
            registry.register(1, tx, true, None, None).await;
            registry.send_to(1, request_of(kind, 7)).await.unwrap();
            drop(rx);

            assert!(registry.send_to(1, request_of(kind, 7)).await.is_err());

            assert!(registry.take_awaited(1, 7, kind).await);
            assert!(!registry.take_awaited(1, 7, kind).await);
        }
    }

    #[tokio::test]
    async fn a_request_that_never_went_out_admits_no_result() {
        for kind in REQUESTED {
            let registry = AgentRegistry::new();
            assert!(registry.send_to(1, request_of(kind, 7)).await.is_err());
            assert!(!registry.take_awaited(1, 7, kind).await, "not connected");

            let (tx, rx) = mpsc::channel(4);
            registry.register(1, tx, true, None, None).await;
            drop(rx);
            assert!(registry.send_to(1, request_of(kind, 7)).await.is_err());
            assert!(
                !registry.take_awaited(1, 7, kind).await,
                "connection closed"
            );
        }
    }

    #[tokio::test]
    async fn only_a_request_of_its_kind_admits_a_result() {
        let kinds = [
            AwaitedResult::Check,
            AwaitedResult::Verify,
            AwaitedResult::Canary,
        ];
        for sent in kinds {
            let registry = AgentRegistry::new();
            let (tx, _rx) = mpsc::channel(4);
            registry.register(1, tx, true, None, None).await;

            registry.send_to(1, request_of(sent, 7)).await.unwrap();

            for asked in kinds.into_iter().filter(|kind| *kind != sent) {
                assert!(
                    !registry.take_awaited(1, 7, asked).await,
                    "{sent:?} admitted {asked:?}"
                );
            }
        }
    }

    #[tokio::test]
    async fn a_backup_sent_admits_no_canary_result_before_it_settles() {
        let registry = AgentRegistry::new();
        let (tx, _rx) = mpsc::channel(4);
        registry.register(1, tx, true, None, None).await;

        registry
            .send_to(1, request_of(AwaitedResult::Canary, 7))
            .await
            .unwrap();
        assert!(!registry.take_awaited(1, 7, AwaitedResult::Canary).await);

        registry.expect_result(1, 7, AwaitedResult::Canary).await;
        assert!(
            !registry.take_awaited(2, 7, AwaitedResult::Canary).await,
            "another agent's"
        );
        assert!(
            !registry.take_awaited(1, 8, AwaitedResult::Canary).await,
            "another repository's"
        );
        assert!(registry.take_awaited(1, 7, AwaitedResult::Canary).await);
        assert!(
            !registry.take_awaited(1, 7, AwaitedResult::Canary).await,
            "only once"
        );
    }

    #[tokio::test]
    async fn only_the_latest_backups_canary_is_owed() {
        let registry = AgentRegistry::new();
        registry.expect_result(1, 7, AwaitedResult::Canary).await;
        registry.expect_result(1, 7, AwaitedResult::Canary).await;

        assert!(registry.take_awaited(1, 7, AwaitedResult::Canary).await);
        assert!(
            !registry.take_awaited(1, 7, AwaitedResult::Canary).await,
            "backups that wrote no canary must not pile up room for forged ones"
        );
    }

    #[tokio::test]
    async fn a_new_process_owes_nothing_its_predecessor_was_asked() {
        let registry = AgentRegistry::new();
        let (old_tx, _old_rx) = mpsc::channel(4);
        registry
            .register(1, old_tx, true, None, Some("old".to_owned()))
            .await;
        registry
            .send_to(1, request_of(AwaitedResult::Check, 7))
            .await
            .unwrap();
        registry.expect_result(1, 7, AwaitedResult::Canary).await;
        registry.expect_result(2, 7, AwaitedResult::Canary).await;
        let (new_tx, _new_rx) = mpsc::channel(4);
        registry
            .register(1, new_tx, true, None, Some("new".to_owned()))
            .await;
        registry
            .send_to(1, request_of(AwaitedResult::Verify, 7))
            .await
            .unwrap();

        registry
            .forget_results_of_other_instances(1, Some("new"))
            .await;

        assert!(!registry.take_awaited(1, 7, AwaitedResult::Check).await);
        assert!(!registry.take_awaited(1, 7, AwaitedResult::Canary).await);
        assert!(
            registry.take_awaited(1, 7, AwaitedResult::Verify).await,
            "what the new process was asked is kept"
        );
        assert!(
            registry.take_awaited(2, 7, AwaitedResult::Canary).await,
            "another agent's is kept"
        );
    }

    #[tokio::test]
    async fn the_same_process_still_owes_what_it_was_asked() {
        let registry = AgentRegistry::new();
        let (tx, _rx) = mpsc::channel(4);
        registry
            .register(1, tx, true, None, Some("same".to_owned()))
            .await;
        registry
            .send_to(1, request_of(AwaitedResult::Check, 7))
            .await
            .unwrap();

        registry
            .forget_results_of_other_instances(1, Some("same"))
            .await;

        assert!(registry.take_awaited(1, 7, AwaitedResult::Check).await);
    }

    #[tokio::test]
    async fn only_so_many_requests_are_owed_at_once() {
        let registry = AgentRegistry::new();
        let most = AwaitedResult::Check.most_outstanding();
        for _ in 0..=most {
            registry.expect_result(1, 7, AwaitedResult::Check).await;
        }
        for _ in 0..most {
            assert!(registry.take_awaited(1, 7, AwaitedResult::Check).await);
        }
        assert!(
            !registry.take_awaited(1, 7, AwaitedResult::Check).await,
            "the oldest is forgotten"
        );
    }

    /// The policy a connected agent reported is kept for as long as it is
    /// connected; an agent that is not connected has none to keep.
    #[tokio::test]
    async fn a_connected_agents_host_policy_is_kept_until_it_disconnects() {
        use shared::host_policy::{HostPolicy, HostPolicyReport, PolicySource, SelfUpdateStatus};

        let registry = AgentRegistry::new();
        let report = HostPolicyReport {
            policy: HostPolicy::default(),
            source: PolicySource::File,
            hook_scripts: Vec::new(),
            runs_as_root: true,
            user: None,
            self_update: SelfUpdateStatus::Ready,
            release_key: None,
            vm_helper: None,
        };
        registry.set_host_policy(1, report.clone()).await;
        assert_eq!(registry.host_policy(1).await, None);

        let (tx, _rx) = mpsc::channel(1);
        registry.register(1, tx, false, None, None).await;
        assert_eq!(registry.host_policy(1).await, None);

        registry.set_host_policy(1, report.clone()).await;
        assert_eq!(registry.host_policy(1).await, Some(report));
        assert_eq!(registry.host_policy(2).await, None);

        registry.unregister(1).await;
        assert_eq!(registry.host_policy(1).await, None);
    }
}
