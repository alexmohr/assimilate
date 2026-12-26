// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Archives mounted on agents.
//!
//! `borg mount` holds the repository's lock for as long as the mount lives,
//! and borg refuses to back up, prune, compact or check meanwhile. A mount
//! therefore holds the repository's [`crate::RepoLock`] here too: whatever
//! needs the repository queues behind it, visibly, instead of failing, and
//! runs once the mount is gone. The agent ends a mount nobody uses by itself,
//! so a forgotten one only ever delays a backup.
//!
//! Mounts live in memory. The agent lists those it holds each time it
//! connects, which settles what became of them over a lost connection and
//! tells a restarted server about them.

use std::{
    collections::BTreeMap,
    fmt,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

use shared::{
    audit::AuditEvent,
    borg::log_json::truncate_chars,
    mounts::{
        AgentMount, ArchiveMount, IdleTimeout, MAX_MOUNT_LIFETIME, MOUNT_LINK_GRACE, MountRequest,
        MountStatus, UnmountReason,
    },
    protocol::{RepoOpKind, ServerToAgent, ServerToUi},
    time::Timestamp,
    types::RepoId,
};
use tokio::sync::OwnedMutexGuard;

use crate::{
    AppState,
    api::audit_trail::{self, AuditTarget},
    db,
    error::ApiError,
    repo_jobs,
    repo_op_tracker::RepoOpGuard,
};

/// How often mounts are checked for ones nobody will report on any more.
const SWEEP_INTERVAL: Duration = Duration::from_mins(1);

/// How much longer than an agent the server waits before it takes a mount
/// for gone, so the agent always ends it first.
const MARGIN: Duration = Duration::from_mins(5);

/// How long a mount that failed stays listed.
const FAILURE_SHOWN: Duration = Duration::from_hours(1);

/// Longest error or path kept from an agent.
const MAX_TEXT_CHARS: usize = 8_000;

/// What a mount occupies its repository with.
struct Hold {
    op: RepoOpGuard,
    lock: OwnedMutexGuard<()>,
}

struct Session {
    mount: ArchiveMount,
    /// `None` once it failed, and for a mount the server learned of while
    /// something else had the repository.
    hold: Option<Hold>,
    /// Since when: the request, or for a failed mount the failure.
    since: Instant,
    /// Since when the agent's connection it was last seen on is gone.
    unseen: Option<Instant>,
}

/// Every archive mounted on an agent, by the mount's id.
#[derive(Clone, Default)]
pub struct ArchiveMounts(Arc<Mutex<BTreeMap<String, Session>>>);

impl fmt::Debug for ArchiveMounts {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.list()).finish()
    }
}

impl ArchiveMounts {
    fn sessions(&self) -> MutexGuard<'_, BTreeMap<String, Session>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Every mount, the failed ones of the last hour included.
    #[must_use]
    pub fn list(&self) -> Vec<ArchiveMount> {
        self.sessions().values().map(|s| s.mount.clone()).collect()
    }

    /// The mount `id`.
    #[must_use]
    pub fn get(&self, id: &str) -> Option<ArchiveMount> {
        self.sessions().get(id).map(|s| s.mount.clone())
    }

    /// Notes that `agent_id`'s connection is gone: until the agent lists its
    /// mounts again, nobody knows whether they are still there.
    pub fn lose_sight_of(&self, agent_id: i64) {
        let now = Instant::now();
        for session in self.sessions().values_mut() {
            if session.mount.agent_id == agent_id {
                session.unseen.get_or_insert(now);
            }
        }
    }

    /// Changes `agent_id`'s mount `id`. Returns `None` when there is none.
    fn change<T>(
        &self,
        agent_id: i64,
        id: &str,
        change: impl FnOnce(&mut Session) -> T,
    ) -> Option<T> {
        self.sessions()
            .get_mut(id)
            .filter(|session| session.mount.agent_id == agent_id)
            .map(change)
    }

    fn insert(&self, session: Session) {
        self.sessions().insert(session.mount.id.clone(), session);
    }

    fn remove(&self, id: &str) -> Option<Session> {
        self.sessions().remove(id)
    }

    /// The mounts `wanted` accepts.
    fn ids(&self, wanted: impl Fn(&Session) -> bool) -> Vec<String> {
        self.sessions()
            .iter()
            .filter(|(_, session)| wanted(session))
            .map(|(id, _)| id.clone())
            .collect()
    }
}

/// An archive to mount.
pub struct NewMount {
    /// The repository to mount from.
    pub repo_id: i64,
    /// Its name.
    pub repo_name: String,
    /// The agent to mount it on.
    pub agent_id: i64,
    /// Its hostname.
    pub hostname: String,
    /// The archive, or `None` for all of the repository's.
    pub archive_name: Option<String>,
    /// The directory asked for, or `None` for one the agent makes.
    pub mount_point: Option<String>,
    /// How long it may go unread.
    pub idle_timeout: IdleTimeout,
    /// Who asked for it.
    pub requested_by: String,
}

/// Takes the repository for a mount if nothing uses it or waits for it.
async fn hold(state: &AppState, repo_id: i64, hostname: &str) -> Option<Hold> {
    if state.repo_lock.queued(repo_id).await > 0 {
        return None;
    }
    let lock = state.repo_lock.try_acquire(repo_id).await?;
    // An agent may be busy there without the lock, after a server restart.
    if state.repo_op_tracker.get(repo_id).await.is_some() {
        return None;
    }
    let op = state
        .repo_op_tracker
        .set_guarded(
            repo_id,
            RepoOpKind::Mount,
            hostname.to_owned(),
            state.task_registry.clone(),
        )
        .await;
    op.begin().await;
    Some(Hold { op, lock })
}

/// Asks the agent to mount an archive. The mount is there right away as
/// [`MountStatus::Mounting`]; the agent's answer follows over its connection.
///
/// # Errors
///
/// Returns [`ApiError::Conflict`] when the repository is in use or the agent
/// is not connected.
pub async fn start(state: &AppState, new: NewMount) -> Result<ArchiveMount, ApiError> {
    let NewMount {
        repo_id,
        repo_name,
        agent_id,
        hostname,
        archive_name,
        mount_point,
        idle_timeout,
        requested_by,
    } = new;
    let Some(hold) = hold(state, repo_id, &hostname).await else {
        return Err(ApiError::Conflict(busy(state, repo_id, &repo_name).await));
    };
    let mount = ArchiveMount {
        id: uuid::Uuid::new_v4().to_string(),
        repo_id,
        repo_name,
        agent_id,
        hostname,
        archive_name: archive_name.clone(),
        mount_point: None,
        status: MountStatus::Mounting,
        error_message: None,
        idle_timeout_minutes: idle_timeout.minutes(),
        requested_by: Some(requested_by),
        requested_at: Timestamp::now(),
    };
    // Listed before the agent hears of it, so its answer always finds it.
    state.registry.mounts().insert(Session {
        mount: mount.clone(),
        hold: Some(hold),
        since: Instant::now(),
        unseen: None,
    });
    let request = ServerToAgent::MountArchive(MountRequest {
        request_id: mount.id.clone(),
        repo_id: RepoId(repo_id),
        archive_name,
        mount_point,
        idle_timeout_minutes: idle_timeout.minutes(),
    });
    let sent = repo_jobs::send(&state.pool, &state.registry, agent_id, request).await;
    if sent.is_err() {
        end(state, &mount.id).await;
        return Err(offline(&mount.hostname));
    }
    announce(state, repo_id).await;
    Ok(mount)
}

fn offline(hostname: &str) -> ApiError {
    ApiError::Conflict(format!("the agent on {hostname} is not connected"))
}

/// Why the repository cannot be mounted now.
async fn busy(state: &AppState, repo_id: i64, repo_name: &str) -> String {
    let running = state.repo_op_tracker.get(repo_id).await;
    match running {
        Some(op) if matches!(op.kind, RepoOpKind::Mount) => format!(
            "an archive of {repo_name} is already mounted on {}: unmount it first, or mount all \
             archives at once",
            op.actor
        ),
        _ => format!(
            "{repo_name} is in use: a backup or another operation is running or waiting, and a \
             mount would hold it up. Try again once it is done"
        ),
    }
}

/// Tells the UI that the mounts of `repo_id` changed, and what uses it now.
async fn announce(state: &AppState, repo_id: i64) {
    let op = state.repo_op_tracker.get(repo_id).await;
    state
        .ui_broadcast
        .send(ServerToUi::RepoOpChanged { repo_id, op });
    state
        .ui_broadcast
        .send(ServerToUi::MountsChanged { repo_id });
}

/// Lets go of the repository, so what waits for it runs.
async fn release(hold: Option<Hold>) {
    if let Some(Hold { op, lock }) = hold {
        op.clear_now().await;
        drop(lock);
    }
}

/// Takes the mount `id` off the list and frees its repository.
async fn end(state: &AppState, id: &str) -> Option<ArchiveMount> {
    let Session { mount, hold, .. } = state.registry.mounts().remove(id)?;
    repo_jobs::end_request(&state.pool, mount.agent_id, id).await;
    release(hold).await;
    announce(state, mount.repo_id).await;
    Some(mount)
}

/// Asks the agent to end the mount `id`, or takes a failed one off the list.
///
/// # Errors
///
/// Returns [`ApiError::Conflict`] when the agent is not connected.
pub async fn stop(state: &AppState, mount: &ArchiveMount) -> Result<(), ApiError> {
    if !mount.status.is_active() {
        end(state, &mount.id).await;
        return Ok(());
    }
    // Before it is sent, so the answer finds it that way.
    let before = state
        .registry
        .mounts()
        .change(mount.agent_id, &mount.id, |session| {
            std::mem::replace(&mut session.mount.status, MountStatus::Unmounting)
        });
    if !send_unmount(state, mount.agent_id, &mount.id).await {
        state
            .registry
            .mounts()
            .change(mount.agent_id, &mount.id, |session| {
                session.mount.status = before.unwrap_or(mount.status);
            });
        return Err(ApiError::Conflict(format!(
            "the agent on {} is not connected; it unmounts the archive by itself {} minutes after \
             losing the connection",
            mount.hostname,
            MOUNT_LINK_GRACE.as_secs() / 60
        )));
    }
    announce(state, mount.repo_id).await;
    Ok(())
}

/// Returns whether the agent was there to be told.
async fn send_unmount(state: &AppState, agent_id: i64, id: &str) -> bool {
    let request_id = id.to_owned();
    state
        .registry
        .send_to(agent_id, ServerToAgent::UnmountArchive { request_id })
        .await
        .is_ok()
}

/// Asks every agent to end its mounts, for the system reset.
pub async fn stop_all(state: &AppState) {
    for mount in state.registry.mounts().list() {
        if let Err(error) = stop(state, &mount).await {
            tracing::warn!(repo_id = mount.repo_id, %error, "could not unmount an archive");
        }
    }
}

/// Records that an agent mounted an archive.
pub async fn mounted(state: &AppState, agent_id: i64, id: String, mount_point: String) {
    let repo_id = state.registry.mounts().change(agent_id, &id, |session| {
        if matches!(session.mount.status, MountStatus::Mounting) {
            session.mount.status = MountStatus::Mounted;
        }
        session.mount.mount_point = Some(truncate_chars(mount_point, MAX_TEXT_CHARS));
        session.mount.repo_id
    });
    if let Some(repo_id) = repo_id {
        announce(state, repo_id).await;
    } else {
        // Given up on meanwhile, so nothing here keeps the repository for it.
        tracing::warn!(agent_id, "an agent mounted an archive nobody waits for");
        send_unmount(state, agent_id, &id).await;
    }
}

/// Records that an agent could not mount an archive. Returns whether there
/// is such a mount.
pub async fn failed(state: &AppState, agent_id: i64, id: &str, error: &str) -> bool {
    let freed = state.registry.mounts().change(agent_id, id, |session| {
        session.mount.status = MountStatus::Failed;
        session.mount.error_message = Some(truncate_chars(error.to_owned(), MAX_TEXT_CHARS));
        session.since = Instant::now();
        (session.mount.repo_id, session.hold.take())
    });
    let Some((repo_id, hold)) = freed else {
        return false;
    };
    release(hold).await;
    announce(state, repo_id).await;
    true
}

/// Records that a mount ended.
pub async fn unmounted(state: &AppState, agent_id: i64, id: &str, reason: UnmountReason) {
    let known = state
        .registry
        .mounts()
        .change(agent_id, id, |_| ())
        .is_some();
    if known && let Some(mount) = end(state, id).await {
        record_end(state, mount, reason).await;
    }
}

/// Puts the end of a mount on record, unless the request to end it already is.
async fn record_end(state: &AppState, mount: ArchiveMount, reason: UnmountReason) {
    if matches!(mount.status, MountStatus::Unmounting) {
        return;
    }
    let event = AuditEvent::UnmountArchive {
        archive: mount.archive_name,
        hostname: mount.hostname,
        reason,
    };
    audit_trail::record_system(&state.pool, Some(AuditTarget::Repo(mount.repo_id)), event).await;
}

/// Settles what became of an agent's mounts from the list it sends on each
/// connection: those it no longer has are over, and those the server does
/// not know, because it restarted, are taken on.
pub async fn reconcile(state: &AppState, agent_id: i64, hostname: &str, listed: Vec<AgentMount>) {
    let gone = state.registry.mounts().ids(|session| {
        session.mount.agent_id == agent_id
            && session.unseen.is_some()
            && session.mount.status.is_active()
            && !listed.iter().any(|m| m.request_id == session.mount.id)
    });
    for id in gone {
        unmounted(state, agent_id, &id, UnmountReason::AgentStopped).await;
    }
    for mount in listed {
        let seen = state
            .registry
            .mounts()
            .change(agent_id, &mount.request_id, |session| {
                session.unseen = None;
                matches!(session.mount.status, MountStatus::Unmounting)
            });
        let id = mount.request_id.clone();
        match seen {
            // The request to end it may have been lost with the connection.
            Some(true) => {
                send_unmount(state, agent_id, &id).await;
            }
            Some(false) => {}
            None => adopt(state, agent_id, hostname, &mount).await,
        }
        if let Some(mount_point) = mount.mount_point {
            mounted(state, agent_id, id, mount_point).await;
        }
    }
}

/// Takes on a mount an agent has and the server does not know.
async fn adopt(state: &AppState, agent_id: i64, hostname: &str, listed: &AgentMount) {
    let repo_id = listed.repo_id.0;
    let assigned = crate::ws::handler::validate_agent_repo(
        &state.pool,
        agent_id,
        repo_id,
        hostname,
        "ActiveMounts",
    )
    .await;
    // Ids are this server's; a made-up or foreign one is not taken on.
    let ours = uuid::Uuid::parse_str(&listed.request_id).is_ok()
        && state.registry.mounts().get(&listed.request_id).is_none();
    let repo_name = db::get_repo_name(&state.pool, repo_id).await.ok();
    let Some(repo_name) = repo_name.filter(|_| assigned && ours) else {
        return;
    };
    tracing::info!(repo_id, hostname, "an agent still has an archive mounted");
    let archive_name = listed.archive_name.clone();
    state.registry.mounts().insert(Session {
        mount: ArchiveMount {
            id: listed.request_id.clone(),
            repo_id,
            repo_name,
            agent_id,
            hostname: hostname.to_owned(),
            archive_name: archive_name.map(|name| truncate_chars(name, MAX_TEXT_CHARS)),
            mount_point: None,
            status: MountStatus::Mounting,
            error_message: None,
            idle_timeout_minutes: listed.idle_timeout_minutes,
            requested_by: None,
            requested_at: Timestamp::now(),
        },
        hold: hold(state, repo_id, hostname).await,
        since: Instant::now(),
        unseen: None,
    });
    announce(state, repo_id).await;
}

/// Runs [`sweep`] on [`SWEEP_INTERVAL`] until the server shuts down.
pub async fn run_sweeps(state: AppState, shutdown_token: tokio_util::sync::CancellationToken) {
    let mut interval = tokio::time::interval(SWEEP_INTERVAL);
    loop {
        tokio::select! {
            biased;
            () = shutdown_token.cancelled() => return,
            _ = interval.tick() => {}
        }
        sweep(&state, Instant::now()).await;
    }
}

/// Gives up on mounts no agent will report on any more, so none can keep its
/// repository for good: one whose agent has been gone for longer than it
/// keeps a mount, and one past the longest life of any. Also takes the
/// repository for a mount that could not have it before.
async fn sweep(state: &AppState, now: Instant) {
    for mount in state.registry.mounts().list() {
        if !state.registry.is_connected(mount.agent_id).await {
            state.registry.mounts().lose_sight_of(mount.agent_id);
        }
    }
    let past = |since: Instant, limit: Duration| {
        now.saturating_duration_since(since) >= limit.saturating_add(MARGIN)
    };
    let forgotten = state
        .registry
        .mounts()
        .ids(|s| !s.mount.status.is_active() && past(s.since, FAILURE_SHOWN));
    for id in forgotten {
        end(state, &id).await;
    }
    let lost = state.registry.mounts().ids(|s| {
        s.mount.status.is_active()
            && (s.unseen.is_some_and(|gone| past(gone, MOUNT_LINK_GRACE))
                || past(s.since, MAX_MOUNT_LIFETIME))
    });
    let mut ended = Vec::new();
    for id in lost {
        ended.extend(end(state, &id).await);
    }
    for mount in ended {
        tracing::warn!(repo_id = mount.repo_id, "gave up on an archive mount");
        send_unmount(state, mount.agent_id, &mount.id).await;
        record_end(state, mount, UnmountReason::ConnectionLost).await;
    }
    for id in state
        .registry
        .mounts()
        .ids(|s| s.mount.status.is_active() && s.hold.is_none())
    {
        take_hold(state, &id).await;
    }
}

/// Takes the repository for the mount `id`, if it is free by now.
async fn take_hold(state: &AppState, id: &str) {
    let Some(mount) = state.registry.mounts().get(id) else {
        return;
    };
    let taken = hold(state, mount.repo_id, &mount.hostname).await;
    // Dropped again, and the repository freed, if the mount ended meanwhile.
    state
        .registry
        .mounts()
        .change(mount.agent_id, id, |session| {
            session.hold = taken;
        });
    announce(state, mount.repo_id).await;
}

#[cfg(test)]
pub(crate) mod tests;
