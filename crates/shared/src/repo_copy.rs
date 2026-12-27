// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The API types for copying a repository's archives to another repository.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::{offsite::OffsiteCopyOutcome, time::Timestamp};

/// Which repository gets the archives and when.
#[derive(Debug, Clone, Deserialize, TS, utoipa::ToSchema)]
#[ts(export)]
pub struct UpdateRepoCopyRequest {
    /// The repository the archives are copied to.
    #[ts(type = "number")]
    pub target_repo_id: i64,
    /// Whether copies run by themselves.
    pub enabled: bool,
    /// Whether to copy after each backup to the repository as well.
    pub after_backup: bool,
    /// Cron expression, in the server's timezone.
    pub cron_expression: String,
    /// Hours after which a copy counts as behind, or `None` to never alert.
    pub max_lag_hours: Option<i32>,
}

/// What a repository's copy is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum RepoCopyActivity {
    /// Nothing until the next copy.
    Idle,
    /// Archives are being copied, or wait for one of the repositories.
    Running,
}

/// A repository's copy in another repository: its settings and where it
/// stands.
#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
pub struct RepoCopyResponse {
    /// The repository the archives are copied to.
    #[ts(type = "number")]
    pub target_repo_id: i64,
    /// Its name.
    pub target_repo_name: String,
    /// Whether copies run by themselves.
    pub enabled: bool,
    /// Whether each backup to the repository is followed by a copy.
    pub after_backup: bool,
    /// Cron expression, in the server's timezone.
    pub cron_expression: String,
    /// Hours after which a copy counts as behind.
    pub max_lag_hours: Option<i32>,
    /// Whether archives are being copied now.
    pub activity: RepoCopyActivity,
    /// When the next scheduled copy runs.
    pub next_run_at: Option<Timestamp>,
    /// When the last copy ended, whatever its outcome.
    pub last_run_at: Option<Timestamp>,
    /// How the last copy ended.
    pub last_outcome: Option<OffsiteCopyOutcome>,
    /// Why the last copy did not succeed.
    pub last_error: Option<String>,
    /// When the target last had every archive of the repository.
    pub last_synced_at: Option<Timestamp>,
    /// Seconds since then.
    #[ts(type = "number | null")]
    pub lag_secs: Option<i64>,
    /// Whether the copy is older than `max_lag_hours`.
    pub behind: bool,
    /// Archives that made it to the target so far.
    #[ts(type = "number")]
    pub copied_archives: i64,
    /// Size of the target repository, everything in it included.
    #[ts(type = "number | null")]
    pub target_bytes: Option<i64>,
}
