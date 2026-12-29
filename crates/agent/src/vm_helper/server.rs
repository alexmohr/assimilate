// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The helper itself: it answers the connections systemd's socket hands it,
//! and exits once there is nothing left to do.

use std::{future::Future, os::fd::AsFd as _, sync::Arc, time::Duration};

use shared::task_registry::TaskRegistry;
use tokio::{
    net::{UnixListener, UnixStream},
    sync::{Notify, OnceCell},
    task::JoinSet,
};
use tracing::{info, warn};

use super::{
    HelperError, HelperHost, SnapshotLock,
    protocol::{FrameError, Hello, Reply, Request, StageSettings, read_frame, write_frame},
};
use crate::vm::{StagingHold, VmStager};

/// How long an agent that has connected may take to say what it wants.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// How long the helper stays without a connection before it exits.
const IDLE_TIMEOUT: Duration = Duration::from_secs(10);

/// The most connections served at once. The agent uses one for each running
/// backup and one for each operator request.
const MAX_CONNECTIONS: usize = 16;

/// How long the helper waits for what it still has to clean up before it
/// exits: merging a snapshot back into a busy domain's disks takes a while.
/// Less than the service's `TimeoutStopSec`.
const DRAIN_TIMEOUT: Duration = Duration::from_mins(55);

/// The socket systemd handed this process as its standard input.
///
/// # Errors
///
/// Returns [`HelperError::NoSocket`] when standard input is something else.
pub fn listener_from_stdin() -> Result<UnixListener, HelperError> {
    let stdin = std::io::stdin()
        .as_fd()
        .try_clone_to_owned()
        .map_err(HelperError::NoSocket)?;
    let listener = std::os::unix::net::UnixListener::from(stdin);
    listener
        .local_addr()
        .and_then(|_| listener.set_nonblocking(true))
        .and_then(|()| UnixListener::from_std(listener))
        .map_err(HelperError::NoSocket)
}

/// The virtual machine helper.
pub struct Helper {
    host: HelperHost,
    /// The version it answers to.
    version: String,
    /// Where the work that outlives a request registers, such as merging an
    /// interrupted snapshot back.
    task_registry: TaskRegistry,
    /// Held from the first snapshot on until the process exits.
    lock: OnceCell<SnapshotLock>,
    /// Told once an agent of another version asked: a new process, of the
    /// binary now installed, has to take over.
    out_of_date: Notify,
    idle_timeout: Duration,
}

/// An answer, and what keeps the staging folder as it is until the agent has
/// read the images.
struct Answer {
    reply: Reply,
    staging: Option<StagingHold>,
}

impl From<Reply> for Answer {
    fn from(reply: Reply) -> Self {
        Self {
            reply,
            staging: None,
        }
    }
}

impl Helper {
    /// The helper for `host`, answering agents of `version`.
    #[must_use]
    pub fn new(host: HelperHost, version: String) -> Self {
        Self {
            host,
            version,
            task_registry: TaskRegistry::default(),
            lock: OnceCell::new(),
            out_of_date: Notify::new(),
            idle_timeout: IDLE_TIMEOUT,
        }
    }

    /// This helper, exiting after `idle_timeout` without a connection.
    #[cfg(test)]
    #[must_use]
    pub(super) fn exiting_after(mut self, idle_timeout: Duration) -> Self {
        self.idle_timeout = idle_timeout;
        self
    }

    /// Answers connections until there have been none for a while, another
    /// version has to take over, or `shutdown` resolves. Returns once
    /// everything it started is undone or finished.
    pub async fn serve(self, listener: UnixListener, shutdown: impl Future<Output = ()>) {
        let helper = Arc::new(self);
        let mut connections = JoinSet::new();
        tokio::pin!(shutdown);
        loop {
            tokio::select! {
                accepted = listener.accept() => match accepted {
                    Ok((stream, _)) if connections.len() < MAX_CONNECTIONS => {
                        connections.spawn(Arc::clone(&helper).answer_one(stream));
                    }
                    Ok(_) => warn!("too many connections, closing a new one"),
                    Err(e) => {
                        warn!("could not accept a connection: {e}");
                        break;
                    }
                },
                Some(_) = connections.join_next() => {}
                () = tokio::time::sleep(helper.idle_timeout), if connections.is_empty() => break,
                () = helper.out_of_date.notified() => {
                    info!("an agent of another version connected, making way for a new helper");
                    // What still runs is finished first; systemd keeps new
                    // connections waiting until the next helper starts.
                    tokio::select! {
                        () = async { while connections.join_next().await.is_some() {} } => {}
                        () = &mut shutdown => {}
                    }
                    break;
                }
                () = &mut shutdown => break,
            }
        }
        drop(listener);
        connections.shutdown().await;
        let unfinished = helper.task_registry.shutdown(DRAIN_TIMEOUT).await;
        info!(unfinished, "nothing left to do, exiting");
    }

    async fn answer_one(self: Arc<Self>, stream: UnixStream) {
        if let Err(e) = self.converse(stream).await {
            warn!("a connection ended early: {e}");
        }
    }

    /// One connection, from its greeting to the end of its request.
    async fn converse(&self, mut stream: UnixStream) -> Result<(), FrameError> {
        let peer = stream.peer_cred()?.uid();
        if peer != self.host.agent_uid {
            warn!(
                peer,
                "refusing a connection of another user than the agent's"
            );
            let reason = format!("this helper does not answer uid {peer}");
            return write_frame(&mut stream, &Reply::Refused { reason }).await;
        }
        let hello: Hello = in_time(read_frame(&mut stream)).await?;
        if hello.version != self.version {
            let version = self.version.clone();
            let sent = write_frame(&mut stream, &Reply::OutOfDate { version }).await;
            self.out_of_date.notify_one();
            return sent;
        }
        write_frame(&mut stream, &Reply::Welcome).await?;
        let request: Request = match in_time(read_frame(&mut stream)).await {
            Ok(request) => request,
            Err(e @ FrameError::Io(_)) => return Err(e),
            Err(e @ (FrameError::TooLarge(_) | FrameError::Invalid(_))) => {
                let reason = e.to_string();
                return write_frame(&mut stream, &Reply::Refused { reason }).await;
            }
        };

        let (mut reader, mut writer) = stream.into_split();
        // Whatever comes next ends the request: a `Cancel`, something that
        // makes no sense, or the end of the connection when the agent is
        // gone.
        let over = read_frame::<Request>(&mut reader);
        tokio::pin!(over);
        let Answer { reply, staging } = tokio::select! {
            answer = self.answer(request) => answer,
            _ = &mut over => {
                info!("the request was cancelled");
                return Ok(());
            }
        };
        let sent = async {
            write_frame(&mut writer, &reply).await?;
            // The agent closes the connection once it has read the images.
            let _ = over.await;
            Ok(())
        }
        .await;
        if let Some(staging) = staging {
            staging.release();
        }
        sent
    }

    async fn answer(&self, request: Request) -> Answer {
        match request {
            Request::Scan => self.scan().await.into(),
            Request::StageAll { settings } => self.stage_all(settings).await,
            Request::StageOne { domain, settings } => {
                self.stage_one(&domain, settings).await.into()
            }
            Request::Cancel => Reply::Refused {
                reason: "there is nothing to cancel".to_owned(),
            }
            .into(),
        }
    }

    async fn scan(&self) -> Reply {
        let stager = match self.host.stager(None, &self.task_registry).await {
            Ok(stager) => stager,
            Err(reason) => return Reply::Refused { reason },
        };
        match stager.scan().await {
            Ok(vms) => Reply::Scanned { vms },
            Err(e) => Reply::Failed {
                reason: e.to_string(),
            },
        }
    }

    async fn stage_all(&self, settings: StageSettings) -> Answer {
        let stager = match self.stager_for(settings).await {
            Ok(stager) => stager,
            Err(refusal) => return refusal.into(),
        };
        info!("staging the host's virtual machines");
        match stager.stage_all_holding().await {
            Ok((outcomes, staging)) => Answer {
                reply: Reply::StagedAll { outcomes },
                staging: Some(staging),
            },
            Err(e) => Reply::Failed {
                reason: e.to_string(),
            }
            .into(),
        }
    }

    async fn stage_one(&self, domain: &str, settings: StageSettings) -> Reply {
        let stager = match self.stager_for(settings).await {
            Ok(stager) => stager,
            Err(refusal) => return refusal,
        };
        info!(domain, "staging one virtual machine");
        Reply::StagedOne {
            outcome: stager.stage_one(domain).await,
        }
    }

    /// The stager for a request that writes, with the lock taken that keeps
    /// the updater away, or the reply that says why there is none.
    async fn stager_for(&self, settings: StageSettings) -> Result<VmStager, Reply> {
        let stager = self
            .host
            .stager(Some(settings), &self.task_registry)
            .await
            .map_err(|reason| {
                warn!(%reason, "refusing to stage virtual machines");
                Reply::Refused { reason }
            })?;
        let path = &self.host.lock_file;
        self.lock
            .get_or_try_init(|| SnapshotLock::take(path))
            .await
            .map_err(|e| Reply::Failed {
                reason: format!("could not lock {}: {e}", path.display()),
            })?;
        Ok(stager)
    }
}

/// `reading`, failing once [`REQUEST_TIMEOUT`] has passed.
pub(super) async fn in_time<T>(
    reading: impl Future<Output = Result<T, FrameError>>,
) -> Result<T, FrameError> {
    tokio::time::timeout(REQUEST_TIMEOUT, reading)
        .await
        .unwrap_or_else(|_| Err(std::io::Error::from(std::io::ErrorKind::TimedOut).into()))
}
