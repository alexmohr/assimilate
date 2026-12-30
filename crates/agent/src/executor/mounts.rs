// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The server's requests to mount an archive and to unmount it again.

#[cfg(target_os = "linux")]
use shared::{
    borg::Borg1Feature,
    mounts::{IdleTimeout, UnmountReason},
};
use shared::{mounts::MountRequest, protocol::AgentToServer};
use tokio::sync::mpsc;

use super::{Executor, send_operation_failed};
#[cfg(target_os = "linux")]
use super::{RepoOperationKey, send_outbound};
#[cfg(target_os = "linux")]
use crate::{
    backup::BackupTarget,
    link::ServerLink,
    mount::{MountHost, MountJob, Mounts, Ticket, Timing},
};

/// The archives mounted on this host.
#[cfg(target_os = "linux")]
#[derive(Default)]
pub(super) struct MountState {
    pub(super) mounts: Mounts,
    pub(super) host: MountHost,
    pub(super) timing: Timing,
}

/// Mounts an archive on a task of its own, which holds the repository's queue
/// on this host until it is unmounted: borg would fail whatever needs the
/// lock meanwhile.
#[cfg(target_os = "linux")]
pub(super) async fn mount(
    executor: &Executor,
    request: MountRequest,
    outbound_tx: &mpsc::Sender<AgentToServer>,
) {
    executor.mount_archive(request, outbound_tx).await;
}

/// Ends a mount. One this agent does not have is reported as gone, so the
/// server stops waiting for it.
#[cfg(target_os = "linux")]
pub(super) async fn unmount(
    executor: &Executor,
    request_id: String,
    outbound_tx: &mpsc::Sender<AgentToServer>,
) {
    let mounts = &executor.mounted.mounts;
    if !mounts.stop(&request_id, UnmountReason::Requested) {
        let reason = UnmountReason::Ended;
        let gone = AgentToServer::ArchiveUnmounted { request_id, reason };
        send_outbound(outbound_tx, gone).await;
    }
}

#[cfg(target_os = "linux")]
impl Executor {
    async fn mount_archive(
        &self,
        request: MountRequest,
        outbound_tx: &mpsc::Sender<AgentToServer>,
    ) {
        let (repo_id, request_id) = (request.repo_id, request.request_id.clone());
        let Some((target, hostname)) = self
            .request_target_with(Borg1Feature::Mount, repo_id, &request_id, outbound_tx)
            .await
        else {
            return;
        };
        let (idle, ticket) = match self.admit(&request) {
            Ok(admitted) => admitted,
            Err(error) => return send_operation_failed(outbound_tx, request_id, error).await,
        };
        let repo_key = RepoOperationKey::from_backup_target(&target);
        let ctx = self.owned_task_context(hostname, outbound_tx);
        let job = MountJob {
            request,
            idle: idle.duration(),
            target,
            hostname: ctx.hostname,
            server: ctx.server,
            borg: ctx.borg,
            rules: self.limits.restore.clone(),
            host: self.mounted.host.clone(),
            timing: self.mounted.timing,
            link: self.server_link.clone(),
            outbound: ctx.outbound_tx,
        };
        self.spawn_queued(repo_id, repo_key, job.run(ticket)).await;
    }

    fn admit(&self, request: &MountRequest) -> Result<(IdleTimeout, Ticket), String> {
        let idle =
            IdleTimeout::try_from(request.idle_timeout_minutes).map_err(|e| e.to_string())?;
        let ticket = self
            .mounted
            .mounts
            .begin(request)
            .ok_or_else(|| "this mount was already asked for".to_owned())?;
        Ok((idle, ticket))
    }

    /// `target`, with mounted archives kept out of its backup.
    pub(super) fn leave_out_mounts(&self, mut target: BackupTarget) -> BackupTarget {
        target.keep_out(self.mounted.mounts.exclude_patterns());
        target
    }

    /// Unmounts what an earlier run left mounted, then tells the server which
    /// archives are mounted each time the agent connects, for as long as it
    /// is polled.
    pub(super) fn tend_mounts(
        &self,
        outbound_tx: &mpsc::Sender<AgentToServer>,
    ) -> impl Future<Output = ()> + Send + 'static {
        let host = self.mounted.host.clone();
        let mounts = self.mounted.mounts.clone();
        let link = self.server_link.clone();
        let outbound_tx = outbound_tx.clone();
        async move {
            crate::mount::detach_leftovers(&host).await;
            if let Some(link) = link {
                report_mounts(link, &mounts, &outbound_tx).await;
            }
        }
    }

    /// Ends every mount because the agent stops.
    pub(super) fn stop_mounts(&self) {
        self.mounted.mounts.stop_all(UnmountReason::AgentStopped);
    }
}

#[cfg(target_os = "linux")]
async fn report_mounts(
    mut link: ServerLink,
    mounts: &Mounts,
    outbound_tx: &mpsc::Sender<AgentToServer>,
) {
    while link.connected_anew().await {
        let mounts = mounts.list();
        send_outbound(outbound_tx, AgentToServer::ActiveMounts { mounts }).await;
    }
}

/// Only Linux agents mount archives.
#[cfg(not(target_os = "linux"))]
pub(super) async fn mount(
    _: &Executor,
    request: MountRequest,
    outbound_tx: &mpsc::Sender<AgentToServer>,
) {
    let error = "archives can only be mounted on a Linux agent".to_owned();
    send_operation_failed(outbound_tx, request.request_id, error).await;
}

/// There is never a mount to end.
#[cfg(not(target_os = "linux"))]
pub(super) async fn unmount(
    _: &Executor,
    request_id: String,
    outbound_tx: &mpsc::Sender<AgentToServer>,
) {
    let reason = shared::mounts::UnmountReason::Ended;
    let gone = AgentToServer::ArchiveUnmounted { request_id, reason };
    super::send_outbound(outbound_tx, gone).await;
}

#[cfg(test)]
#[cfg(target_os = "linux")]
mod tests;
