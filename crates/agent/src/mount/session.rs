// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! One mounted archive, from `borg mount` until it is unmounted.

use std::{
    path::Path,
    time::{Duration, Instant},
};

use nix::{
    sys::signal::{Signal, kill},
    unistd::Pid,
};
use shared::{
    borg::{GracefulChild, Keep, output::drain_lines},
    mounts::{MAX_MOUNT_LIFETIME, MOUNT_LINK_GRACE, MountRequest, UnmountReason},
    protocol::AgentToServer,
};
use tokio::{process::ChildStdout, sync::mpsc, task::JoinHandle};

use super::{
    MountHost, Ticket,
    fuse::{NoFuse, detach, requests_served, source_name},
    point::{MountPoint, PointError},
};
use crate::{
    ServerEndpoint,
    backup::{BackupTarget, borg_env},
    borg::Borg,
    executor::setup_ssh_forward,
    host_policy::RestoreRules,
    link::{LinkState, ServerLink},
};

/// How long borg waits for the repository's lock. The server mounts only
/// what nothing else of its own uses, so a lock still held is someone
/// else's, and waiting longer would only hide that.
const LOCK_WAIT_SECS: &str = "60";

/// How long each step of a mount takes at most, and how often it is looked at.
#[derive(Debug, Clone, Copy)]
pub struct Timing {
    /// How often to look whether borg has mounted the archive.
    pub poll: Duration,
    /// How long borg may take to mount it.
    pub start: Duration,
    /// How often a mount is checked for use.
    pub watch: Duration,
    /// How long borg gets to unmount it before it is made to.
    pub stop: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            poll: Duration::from_millis(200),
            start: Duration::from_mins(10),
            watch: Duration::from_secs(10),
            stop: Duration::from_secs(5),
        }
    }
}

/// Why an archive was not mounted.
#[derive(Debug, thiserror::Error)]
enum MountError {
    #[error(transparent)]
    NoFuse(#[from] NoFuse),
    #[error(transparent)]
    Point(#[from] PointError),
    #[error("could not start borg: {0}")]
    Spawn(std::io::Error),
    #[error("borg could not mount it: {0}")]
    Borg(String),
    #[error("borg did not mount it within {} minutes", .0.as_secs() / 60)]
    TimedOut(Duration),
    /// It was asked to end before it was there.
    #[error("the mount was cancelled")]
    Cancelled(UnmountReason),
}

/// An archive to mount and everything serving it takes.
pub struct MountJob {
    pub request: MountRequest,
    /// How long it may go unread.
    pub idle: Duration,
    pub target: BackupTarget,
    pub hostname: String,
    pub server: ServerEndpoint,
    pub borg: Borg,
    pub rules: RestoreRules,
    pub host: MountHost,
    pub timing: Timing,
    pub link: Option<ServerLink>,
    pub outbound: mpsc::Sender<AgentToServer>,
}

/// borg serving a mount.
struct Serving {
    child: GracefulChild,
    /// Kept open: borg would fail writing to a pipe nobody holds.
    _stdout: ChildStdout,
    stderr: JoinHandle<String>,
}

impl MountJob {
    /// Mounts the archive, serves it until it should end and unmounts it,
    /// telling the server about each.
    pub async fn run(mut self, mut ticket: Ticket) {
        let repo_id = self.request.repo_id;
        let request_id = ticket.id().to_owned();
        let outcome = self.serve(&mut ticket).await;
        // Off the list before the server hears of it, so a list sent right
        // after never names it again.
        drop(ticket);
        let message = match outcome {
            Ok(reason) | Err(MountError::Cancelled(reason)) => {
                tracing::info!(?repo_id, ?reason, "archive unmounted");
                AgentToServer::ArchiveUnmounted { request_id, reason }
            }
            Err(error) => {
                tracing::warn!(?repo_id, %error, "could not mount the archive");
                let error = error.to_string();
                AgentToServer::OperationFailed { request_id, error }
            }
        };
        self.send(message).await;
    }

    async fn send(&self, message: AgentToServer) {
        if self.outbound.send(message).await.is_err() {
            tracing::debug!("the server connection is gone; a mount's state was not sent");
        }
    }

    async fn serve(&mut self, ticket: &mut Ticket) -> Result<UnmountReason, MountError> {
        self.host.check_fuse().await?;
        let point = self.host.prepare(&self.request, &self.rules).await?;
        // Held while mounted: borg may log in to the repository's host again.
        let _transport = setup_ssh_forward(&mut self.target, &self.hostname, &self.server).await;
        let served = self.serve_at(&point, ticket).await;
        point.remove().await;
        served
    }

    async fn serve_at(
        &self,
        point: &MountPoint,
        ticket: &mut Ticket,
    ) -> Result<UnmountReason, MountError> {
        let mut serving = self.start(&point.path).map_err(MountError::Spawn)?;
        let outcome = match self.wait_mounted(&mut serving, &point.path, ticket).await {
            Ok(()) => {
                let mount_point = point.path.display().to_string();
                tracing::info!(repo_id = ?self.request.repo_id, %mount_point, "archive mounted");
                ticket.mounted_at(&mount_point);
                self.send(AgentToServer::ArchiveMounted {
                    request_id: ticket.id().to_owned(),
                    mount_point,
                })
                .await;
                Ok(self.wait_over(&mut serving.child, ticket).await)
            }
            Err(error) => Err(error),
        };
        self.unmount(serving.child, &point.path).await;
        outcome
    }

    /// Starts `borg mount`. The passphrase goes in its environment, and the
    /// archive's name after `::`, where it cannot be taken for an option.
    fn start(&self, point: &Path) -> std::io::Result<Serving> {
        let options = format!("fsname={}", source_name());
        let archive = format!("::{}", self.request.archive_name.as_deref().unwrap_or(""));
        let args = Borg::args_with_positional(
            &[
                "mount",
                "--foreground",
                "--lock-wait",
                LOCK_WAIT_SECS,
                "-o",
                &options,
            ],
            &[archive.as_str(), &point.to_string_lossy()],
        );
        let borg = self.borg.spawn(&args, &borg_env(&self.target))?;
        let stderr = borg.stderr;
        Ok(Serving {
            child: borg.child,
            _stdout: borg.stdout,
            stderr: tokio::spawn(async move {
                let said = drain_lines(stderr, |_| Keep::Yes).await.unwrap_or_default();
                String::from_utf8_lossy(&said).trim().to_owned()
            }),
        })
    }

    /// Waits for the archive to show up in the host's mount table: borg says
    /// nothing once it is ready.
    async fn wait_mounted(
        &self,
        serving: &mut Serving,
        point: &Path,
        ticket: &mut Ticket,
    ) -> Result<(), MountError> {
        let deadline = Instant::now().checked_add(self.timing.start);
        while !self.host.is_mounted(point).await {
            if deadline.is_none_or(|deadline| Instant::now() >= deadline) {
                return Err(MountError::TimedOut(self.timing.start));
            }
            tokio::select! {
                _ = serving.child.wait() => {
                    let said = (&mut serving.stderr).await.unwrap_or_default();
                    return Err(MountError::Borg(said));
                }
                reason = ticket.stopped() => return Err(MountError::Cancelled(reason)),
                () = tokio::time::sleep(self.timing.poll) => {}
            }
        }
        Ok(())
    }

    /// Waits until the mount should end, and says why.
    async fn wait_over(&self, child: &mut GracefulChild, ticket: &mut Ticket) -> UnmountReason {
        let mut watch = Watch::new(Instant::now(), self.idle);
        loop {
            let borg = child.id();
            tokio::select! {
                _ = child.wait() => return UnmountReason::Ended,
                reason = ticket.stopped() => return reason,
                () = tokio::time::sleep(self.timing.watch) => {}
            }
            let reads = requests_served(borg, &self.host.device).await;
            let link = self.link.as_ref().map_or(LinkState::Up, ServerLink::state);
            if let Some(reason) = watch.observe(Instant::now(), reads, link) {
                return reason;
            }
        }
    }

    /// Unmounts the archive and ends borg, which frees the repository. An
    /// interrupted borg does both by itself, also while someone still has a
    /// file open; one that was killed leaves the mount behind.
    async fn unmount(&self, mut child: GracefulChild, point: &Path) {
        if let Some(pid) = child.id().and_then(|pid| i32::try_from(pid).ok()) {
            let _ = kill(Pid::from_raw(pid), Signal::SIGINT);
            let _ = tokio::time::timeout(self.timing.stop, child.wait()).await;
        }
        if self.host.is_mounted(point).await {
            // Without root only `borg umount`, which asks fusermount, can.
            let point_arg = point.to_string_lossy();
            let args = Borg::args_with_positional(&["umount"], &[point_arg.as_ref()]);
            let _ = tokio::time::timeout(self.timing.stop, self.borg.run(&args, &[])).await;
        }
        if self.host.is_mounted(point).await {
            let error = detach(point).await.err();
            tracing::warn!(point = %point.display(), ?error, "borg left its mount; detached it");
        }
    }
}

/// Decides when a mount is over from what is seen of it.
struct Watch {
    started: Instant,
    idle: Duration,
    last_read: Instant,
    reads: Option<u64>,
    link_lost: Option<Instant>,
}

impl Watch {
    fn new(started: Instant, idle: Duration) -> Self {
        Self {
            started,
            idle,
            last_read: started,
            reads: None,
            link_lost: None,
        }
    }

    /// Takes in the mount's request count and the agent's connection at
    /// `now`. A count that cannot be read counts as nobody reading: a mount
    /// ending early is a nuisance, one that never ends stops backups.
    fn observe(
        &mut self,
        now: Instant,
        reads: Option<u64>,
        link: LinkState,
    ) -> Option<UnmountReason> {
        if reads.is_some() && reads != self.reads {
            self.reads = reads;
            self.last_read = now;
        }
        match link {
            LinkState::Up => self.link_lost = None,
            LinkState::Down => {
                self.link_lost.get_or_insert(now);
            }
        }
        let past = |since: Instant, limit| now.saturating_duration_since(since) >= limit;
        if past(self.started, MAX_MOUNT_LIFETIME) {
            Some(UnmountReason::Expired)
        } else if past(self.last_read, self.idle) {
            Some(UnmountReason::Idle)
        } else if self
            .link_lost
            .is_some_and(|since| past(since, MOUNT_LINK_GRACE))
        {
            Some(UnmountReason::ConnectionLost)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const IDLE: Duration = Duration::from_mins(30);

    fn after(start: Instant, minutes: u64) -> Instant {
        start.checked_add(Duration::from_mins(minutes)).unwrap()
    }

    #[test]
    fn a_mount_ends_once_nobody_reads_it() {
        let start = Instant::now();
        let mut watch = Watch::new(start, IDLE);
        assert_eq!(
            watch.observe(after(start, 20), Some(5), LinkState::Up),
            None
        );
        assert_eq!(
            watch.observe(after(start, 45), Some(6), LinkState::Up),
            None
        );
        assert_eq!(
            watch.observe(after(start, 74), Some(6), LinkState::Up),
            None
        );
        assert_eq!(
            watch.observe(after(start, 75), Some(6), LinkState::Up),
            Some(UnmountReason::Idle)
        );
    }

    #[test]
    fn a_mount_whose_use_is_unknown_counts_as_idle() {
        let start = Instant::now();
        let mut watch = Watch::new(start, IDLE);
        assert_eq!(watch.observe(after(start, 29), None, LinkState::Up), None);
        assert_eq!(
            watch.observe(after(start, 30), None, LinkState::Up),
            Some(UnmountReason::Idle)
        );
    }

    #[test]
    fn a_busy_mount_ends_at_its_longest_life() {
        let start = Instant::now();
        let mut watch = Watch::new(start, IDLE);
        let mut reads = 0;
        let ended = (1..)
            .map(|step: u64| step.saturating_mul(10))
            .find_map(|minutes| {
                reads += 1;
                watch
                    .observe(after(start, minutes), Some(reads), LinkState::Up)
                    .map(|reason| (minutes, reason))
            });
        assert_eq!(ended, Some((8 * 60, UnmountReason::Expired)));
    }

    #[test]
    fn a_lost_connection_ends_a_mount_only_after_a_while() {
        let start = Instant::now();
        let mut watch = Watch::new(start, IDLE);
        assert_eq!(watch.observe(after(start, 1), None, LinkState::Down), None);
        assert_eq!(watch.observe(after(start, 9), None, LinkState::Down), None);
        // Back for a moment, so the wait starts over.
        assert_eq!(watch.observe(after(start, 10), None, LinkState::Up), None);
        assert_eq!(watch.observe(after(start, 11), None, LinkState::Down), None);
        assert_eq!(watch.observe(after(start, 20), None, LinkState::Down), None);
        assert_eq!(
            watch.observe(after(start, 21), None, LinkState::Down),
            Some(UnmountReason::ConnectionLost)
        );
    }
}
