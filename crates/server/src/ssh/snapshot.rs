// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Asking the storage for a snapshot of a repository.
//!
//! The server logs in with the maintenance key to a login whose
//! `authorized_keys` line forces one command, chosen by the storage's admin.
//! So all the server can do there is to have a snapshot taken: neither it nor
//! somebody who took it over can delete one, roll one back or say how long it
//! is kept.

use std::time::Duration;

use shared::{append_only::SnapshotLogin, ssh_host_keys::SshHostKeyScan};

use super::{KeyRole, SshError, connect_as, exec_to_end};

/// What the server asks the login to run. sshd runs the forced command
/// instead. A login without one has no such command, so it fails, rather than
/// passing for a storage that took a snapshot.
const REQUEST: &str = "assimilate-snapshot";

/// How long the storage may take. A snapshot is quick, but one of many
/// datasets on busy disks need not be.
const TIMEOUT: Duration = Duration::from_mins(2);

/// How much of the command's output is kept.
const MAX_OUTPUT_CHARS: usize = 1000;

/// Why there is no snapshot, or no telling whether there is one.
#[derive(Debug, thiserror::Error)]
pub enum SnapshotError {
    /// The login did not work.
    #[error(transparent)]
    Ssh(#[from] SshError),
    /// The storage did not finish in time.
    #[error("the storage did not finish within {} seconds", TIMEOUT.as_secs())]
    Timeout,
    /// The connection ended before the command reported how it went.
    #[error("the connection ended before the storage said whether the snapshot was taken")]
    NoAnswer,
    /// The command failed.
    #[error("the snapshot command failed with exit code {status}: {output}")]
    Failed {
        /// Its exit status.
        status: u32,
        /// What it printed.
        output: String,
    },
}

impl SnapshotError {
    /// This error, unless the host key is why the connection failed: that
    /// refusal is returned instead, for the caller to answer 409 with.
    ///
    /// # Errors
    ///
    /// Returns the host's scan for a refused host key.
    pub fn unless_refused(self) -> Result<Self, Box<SshHostKeyScan>> {
        match self {
            Self::Ssh(SshError::HostKey(scan)) => Err(scan),
            other => Ok(other),
        }
    }
}

/// Has the storage take a snapshot, and returns what its command printed.
///
/// # Errors
///
/// Returns a [`SnapshotError`] unless the command reported success.
pub async fn take(login: &SnapshotLogin) -> Result<String, SnapshotError> {
    take_within(login, TIMEOUT).await
}

async fn take_within(login: &SnapshotLogin, limit: Duration) -> Result<String, SnapshotError> {
    let answered = async {
        let session = connect_as(
            KeyRole::Maintenance,
            &login.ssh_host,
            &login.ssh_user,
            login.ssh_port,
            None,
        )
        .await?;
        exec_to_end(&session, REQUEST, None).await
    };
    let (status, stdout, stderr) = tokio::time::timeout(limit, answered)
        .await
        .map_err(|_| SnapshotError::Timeout)??;
    let printed = |text: &str| -> String { text.trim().chars().take(MAX_OUTPUT_CHARS).collect() };
    match status {
        Some(0) => Ok(printed(&stdout)),
        Some(status) => Err(SnapshotError::Failed {
            status,
            output: printed(&format!("{}\n{}", stderr.trim(), stdout.trim())),
        }),
        None => Err(SnapshotError::NoAnswer),
    }
}

#[cfg(test)]
#[path = "snapshot_tests.rs"]
mod tests;
