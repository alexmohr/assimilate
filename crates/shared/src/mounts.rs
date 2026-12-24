// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Archives mounted read-only on an agent with `borg mount`.
//!
//! A mount holds the repository's lock for as long as it lives: borg can
//! list and extract next to it, but not back up, prune, compact or check. So
//! every mount ends by itself, once nobody has read from it for its idle
//! timeout and at the latest after [`MAX_MOUNT_LIFETIME`].

use std::time::Duration;

use serde::{Deserialize, Serialize};
use ts_rs::TS;
use utoipa::ToSchema;

use crate::{time::Timestamp, types::RepoId};

/// Below this directory the agent makes a mount point of its own when none
/// was asked for.
pub const DEFAULT_MOUNT_BASE: &str = "/run/assimilate/mounts";

/// How long a mount stays after the last read when nothing else was asked for.
pub const DEFAULT_IDLE_TIMEOUT_MINUTES: u32 = 30;
/// The shortest idle timeout a mount can have.
pub const MIN_IDLE_TIMEOUT_MINUTES: u32 = 5;
/// The longest idle timeout a mount can have.
pub const MAX_IDLE_TIMEOUT_MINUTES: u32 = 240;

/// How long a mount may live, however busy it is.
pub const MAX_MOUNT_LIFETIME: Duration = Duration::from_hours(8);

/// How long an agent keeps its mounts without a connection to the server.
pub const MOUNT_LINK_GRACE: Duration = Duration::from_mins(10);

/// How long a mount stays idle before the agent unmounts it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IdleTimeout(u32);

/// Why an idle timeout was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error(
    "the idle timeout must be from {MIN_IDLE_TIMEOUT_MINUTES} to {MAX_IDLE_TIMEOUT_MINUTES} \
     minutes"
)]
pub struct InvalidIdleTimeout;

impl IdleTimeout {
    /// The timeout in whole minutes.
    #[must_use]
    pub fn minutes(self) -> u32 {
        self.0
    }

    /// The timeout as a duration.
    #[must_use]
    pub fn duration(self) -> Duration {
        Duration::from_mins(u64::from(self.0))
    }
}

impl Default for IdleTimeout {
    fn default() -> Self {
        Self(DEFAULT_IDLE_TIMEOUT_MINUTES)
    }
}

impl TryFrom<u32> for IdleTimeout {
    type Error = InvalidIdleTimeout;

    fn try_from(minutes: u32) -> Result<Self, Self::Error> {
        if (MIN_IDLE_TIMEOUT_MINUTES..=MAX_IDLE_TIMEOUT_MINUTES).contains(&minutes) {
            Ok(Self(minutes))
        } else {
            Err(InvalidIdleTimeout)
        }
    }
}

/// What the server asks an agent to mount.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MountRequest {
    /// Identifies the mount from here on.
    pub request_id: String,
    /// The repository to mount from.
    pub repo_id: RepoId,
    /// The archive to mount, or `None` for every archive of the repository,
    /// each in a directory of its own.
    #[serde(default)]
    pub archive_name: Option<String>,
    /// The directory to mount on, or `None` for one the agent makes below
    /// [`DEFAULT_MOUNT_BASE`].
    #[serde(default)]
    pub mount_point: Option<String>,
    /// Minutes without a read after which the agent unmounts it.
    pub idle_timeout_minutes: u32,
}

/// A mount an agent holds, as it lists them each time it connects.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentMount {
    /// Identifies the mount.
    pub request_id: String,
    /// The repository mounted from.
    pub repo_id: RepoId,
    /// The mounted archive, or `None` for the whole repository.
    #[serde(default)]
    pub archive_name: Option<String>,
    /// Where it is mounted, or `None` while borg is still mounting it.
    #[serde(default)]
    pub mount_point: Option<String>,
    /// Minutes without a read after which the agent unmounts it.
    pub idle_timeout_minutes: u32,
}

/// Why a mount ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum UnmountReason {
    /// Someone asked for it in the web UI or over the API.
    Requested,
    /// Nobody read from it for its idle timeout.
    Idle,
    /// It reached [`MAX_MOUNT_LIFETIME`].
    Expired,
    /// The agent was without a connection to the server for too long.
    ConnectionLost,
    /// The agent stopped.
    AgentStopped,
    /// It was unmounted on the host, or borg ended by itself.
    Ended,
}

/// Where a mount stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum MountStatus {
    /// The agent is mounting it.
    Mounting,
    /// Its files can be read.
    Mounted,
    /// The agent was asked to unmount it.
    Unmounting,
    /// It could not be mounted.
    Failed,
}

impl MountStatus {
    /// Whether the mount occupies its repository.
    #[must_use]
    pub fn is_active(self) -> bool {
        match self {
            Self::Mounting | Self::Mounted | Self::Unmounting => true,
            Self::Failed => false,
        }
    }
}

/// An archive, or a whole repository, mounted on an agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[ts(export)]
pub struct ArchiveMount {
    /// Identifies the mount.
    pub id: String,
    /// The repository mounted from.
    #[ts(type = "number")]
    pub repo_id: i64,
    /// That repository's name.
    pub repo_name: String,
    /// The agent it is mounted on.
    #[ts(type = "number")]
    pub agent_id: i64,
    /// That agent's hostname.
    pub hostname: String,
    /// The mounted archive, or `None` for every archive of the repository.
    pub archive_name: Option<String>,
    /// The directory on the agent its files are in, once it is mounted.
    pub mount_point: Option<String>,
    /// Where the mount stands.
    pub status: MountStatus,
    /// Why it failed, if it did.
    pub error_message: Option<String>,
    /// Minutes without a read after which the agent unmounts it.
    pub idle_timeout_minutes: u32,
    /// Who asked for it. Unknown for a mount that outlived a server restart.
    pub requested_by: Option<String>,
    /// When it was asked for, or when the server learned of it.
    pub requested_at: Timestamp,
}

/// Request to mount an archive on an agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[ts(export)]
pub struct MountArchiveRequest {
    /// The agent to mount it on; one that backs up into the repository.
    #[ts(type = "number")]
    pub agent_id: i64,
    /// The archive to mount. Left out, every archive of the repository is
    /// mounted, each in a directory of its own.
    #[serde(default)]
    #[ts(optional)]
    pub archive_name: Option<String>,
    /// An absolute path of an empty or missing directory to mount on, admins
    /// only. Left out, the agent makes one below `/run/assimilate/mounts`.
    #[serde(default)]
    #[ts(optional)]
    pub mount_point: Option<String>,
    /// Minutes without a read after which the agent unmounts it, from 5 to
    /// 240. Left out, 30.
    #[serde(default)]
    #[ts(optional)]
    pub idle_timeout_minutes: Option<u32>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_idle_timeout_is_kept_within_its_limits() {
        for minutes in [MIN_IDLE_TIMEOUT_MINUTES, 30, MAX_IDLE_TIMEOUT_MINUTES] {
            assert_eq!(
                IdleTimeout::try_from(minutes).map(IdleTimeout::minutes),
                Ok(minutes)
            );
        }
        for minutes in [0, 4, 241, u32::MAX] {
            let refused = IdleTimeout::try_from(minutes).unwrap_err();
            assert_eq!(
                refused.to_string(),
                "the idle timeout must be from 5 to 240 minutes"
            );
        }
        assert_eq!(IdleTimeout::default().duration(), Duration::from_mins(30));
    }

    #[test]
    fn only_a_failed_mount_leaves_its_repository_free() {
        assert!(MountStatus::Mounting.is_active());
        assert!(MountStatus::Mounted.is_active());
        assert!(MountStatus::Unmounting.is_active());
        assert!(!MountStatus::Failed.is_active());
    }

    #[test]
    fn a_request_needs_no_more_than_an_agent() {
        let request: MountArchiveRequest =
            serde_json::from_value(serde_json::json!({ "agent_id": 3 })).unwrap();
        assert_eq!(
            request,
            MountArchiveRequest {
                agent_id: 3,
                archive_name: None,
                mount_point: None,
                idle_timeout_minutes: None,
            }
        );
    }

    #[test]
    fn an_unmount_reason_has_a_stable_name() {
        let named = [
            (UnmountReason::Requested, "requested"),
            (UnmountReason::Idle, "idle"),
            (UnmountReason::Expired, "expired"),
            (UnmountReason::ConnectionLost, "connection_lost"),
            (UnmountReason::AgentStopped, "agent_stopped"),
            (UnmountReason::Ended, "ended"),
        ];
        for (reason, name) in named {
            assert_eq!(serde_json::to_value(reason).unwrap(), name);
        }
    }
}
