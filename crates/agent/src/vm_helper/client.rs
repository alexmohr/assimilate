// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The agent's side of the helper.

use std::{path::PathBuf, time::Duration};

use shared::vm::{DiscoveredVm, VmSnapshotConfig, VmSnapshotMode, VmSnapshotOutcome};
use tokio::net::UnixStream;
use tracing::info;

use super::protocol::{FrameError, Hello, Reply, Request, StageSettings, read_frame, write_frame};

/// How often the agent asks again when it reached a helper of another
/// version, which makes way for a new one.
const VERSION_ATTEMPTS: u32 = 5;

/// How long it waits before each time it asks again.
const VERSION_RETRY_DELAY: Duration = Duration::from_secs(2);

/// Reaches the host's virtual machine helper.
#[derive(Debug, Clone)]
pub struct VmHelperClient {
    socket: PathBuf,
    version: String,
    retry_delay: Duration,
}

/// Why the helper did not do what it was asked.
#[derive(Debug, thiserror::Error)]
pub enum VmHelperError {
    #[error(
        "could not reach the virtual machine helper at {}: {error}; see `systemctl status \
         assimilate-agent-vm.socket assimilate-agent-vm.service` on the host",
        socket.display()
    )]
    Unreachable {
        socket: PathBuf,
        error: std::io::Error,
    },
    #[error(
        "the connection to the virtual machine helper failed: {0}; see `journalctl -u \
         assimilate-agent-vm.service` on the host"
    )]
    Connection(#[from] FrameError),
    #[error(
        "the virtual machine helper is version {helper}, but the agent is {agent}; run `sudo \
         assimilate-agent install-vm-helper` on the host again"
    )]
    Version { helper: String, agent: String },
    /// Its own words, which say what is wrong.
    #[error("the virtual machine helper refused: {0}")]
    Refused(String),
    /// Its own words, which say what failed.
    #[error("{0}")]
    Failed(String),
    #[error("the virtual machine helper gave an answer that does not fit the request")]
    Unexpected,
}

/// Keeps the images of a finished staging run as they are until borg has
/// read them. Dropping it closes the connection, which lets the helper go on.
#[derive(Debug)]
pub struct StagedImages {
    _connection: UnixStream,
}

impl VmHelperClient {
    /// The helper that listens at `socket`.
    #[must_use]
    pub fn new(socket: PathBuf) -> Self {
        Self {
            socket,
            version: crate::agent_version_string().to_owned(),
            retry_delay: VERSION_RETRY_DELAY,
        }
    }

    /// This client, saying it is `version` and asking again at once.
    #[cfg(test)]
    #[must_use]
    pub(super) fn of_version(mut self, version: &str) -> Self {
        version.clone_into(&mut self.version);
        self.retry_delay = Duration::from_millis(10);
        self
    }

    /// The host's domains, with those `config` leaves out marked excluded.
    pub async fn scan(
        &self,
        config: &VmSnapshotConfig,
    ) -> Result<Vec<DiscoveredVm>, VmHelperError> {
        let mut connection = self.open().await?;
        match ask(&mut connection, &Request::Scan).await? {
            Reply::Scanned { mut vms } => {
                for vm in vms.iter_mut().filter(|vm| !config.includes(&vm.name)) {
                    vm.mode = VmSnapshotMode::Excluded;
                }
                Ok(vms)
            }
            reply => Err(unanswered(reply)),
        }
    }

    /// Stages every domain `config` includes. The images stay as they are
    /// for as long as the returned guard lives.
    pub async fn stage_all(
        &self,
        config: &VmSnapshotConfig,
    ) -> Result<(Vec<VmSnapshotOutcome>, StagedImages), VmHelperError> {
        let mut connection = self.open().await?;
        let request = Request::StageAll {
            settings: StageSettings::from(config),
        };
        match ask(&mut connection, &request).await? {
            Reply::StagedAll { outcomes } => Ok((
                outcomes,
                StagedImages {
                    _connection: connection,
                },
            )),
            reply => Err(unanswered(reply)),
        }
    }

    /// Stages the one domain `domain`.
    pub async fn stage_one(
        &self,
        config: &VmSnapshotConfig,
        domain: &str,
    ) -> Result<VmSnapshotOutcome, VmHelperError> {
        let mut connection = self.open().await?;
        let request = Request::StageOne {
            domain: domain.to_owned(),
            settings: StageSettings::from(config),
        };
        match ask(&mut connection, &request).await? {
            Reply::StagedOne { outcome } => Ok(outcome),
            reply => Err(unanswered(reply)),
        }
    }

    /// Connects to a helper of this agent's version. After an update, the
    /// one that answers may still be the old one; it exits once it is asked,
    /// and systemd starts the new one for the next connection.
    async fn open(&self) -> Result<UnixStream, VmHelperError> {
        let mut attempt = 1;
        loop {
            let mut connection = UnixStream::connect(&self.socket).await.map_err(|error| {
                VmHelperError::Unreachable {
                    socket: self.socket.clone(),
                    error,
                }
            })?;
            let hello = Hello {
                version: self.version.clone(),
            };
            match ask(&mut connection, &hello).await? {
                Reply::Welcome => return Ok(connection),
                Reply::OutOfDate { version } if attempt < VERSION_ATTEMPTS => {
                    info!(
                        helper = version,
                        "waiting for the new virtual machine helper"
                    );
                    attempt = attempt.saturating_add(1);
                    drop(connection);
                    tokio::time::sleep(self.retry_delay).await;
                }
                Reply::OutOfDate { version } => {
                    return Err(VmHelperError::Version {
                        helper: version,
                        agent: self.version.clone(),
                    });
                }
                reply => return Err(unanswered(reply)),
            }
        }
    }
}

/// Sends `message` and waits for the answer, for as long as it takes: the
/// caller's own limit ends the request by dropping it, which closes the
/// connection.
///
/// The answer is read even when the message could not be sent whole: a
/// helper that refuses the connection says why without reading it.
async fn ask(
    connection: &mut UnixStream,
    message: &(impl serde::Serialize + Sync),
) -> Result<Reply, FrameError> {
    let sent = write_frame(connection, message).await;
    if let Err(e @ (FrameError::TooLarge(_) | FrameError::Invalid(_))) = sent {
        return Err(e);
    }
    read_frame(connection).await
}

/// The error a reply stands for that is not the one asked for.
fn unanswered(reply: Reply) -> VmHelperError {
    match reply {
        Reply::Refused { reason } => VmHelperError::Refused(reason),
        Reply::Failed { reason } => VmHelperError::Failed(reason),
        Reply::Welcome
        | Reply::OutOfDate { .. }
        | Reply::Scanned { .. }
        | Reply::StagedAll { .. }
        | Reply::StagedOne { .. } => VmHelperError::Unexpected,
    }
}
