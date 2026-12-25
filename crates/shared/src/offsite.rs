// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Offsite copies: the API types for copying a repository's directory to
//! S3-compatible storage.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::time::Timestamp;

/// How the last offsite copy ended.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    TS,
    utoipa::ToSchema,
    strum_macros::Display,
    strum_macros::EnumString,
)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
#[ts(export)]
pub enum OffsiteCopyOutcome {
    /// The bucket holds the repository as it was when the copy ran.
    Ok,
    /// The repository changed in a way maintenance does not explain, so
    /// nothing was copied until an admin confirms it.
    NeedsConfirmation,
    /// The copy failed. The bucket still describes the last complete copy.
    Failed,
}

/// Where a repository is copied to and when.
#[derive(Clone, Deserialize, TS, utoipa::ToSchema)]
#[ts(export)]
pub struct UpdateOffsiteCopyRequest {
    /// Whether scheduled copies run.
    pub enabled: bool,
    /// The S3 endpoint, `https://s3.eu-central-1.amazonaws.com` for example.
    pub endpoint: String,
    /// The region requests are signed for.
    pub region: String,
    /// The bucket.
    pub bucket: String,
    /// The folder in the bucket, which belongs to this repository alone.
    pub prefix: String,
    /// The access key's ID.
    pub access_key_id: String,
    /// The secret access key. Left out, the stored one is kept, which a new
    /// endpoint does not allow.
    #[serde(default)]
    pub secret_access_key: Option<String>,
    /// Cron expression, in the server's timezone.
    pub cron_expression: String,
    /// Whether to copy after the server's own maintenance as well.
    pub after_maintenance: bool,
    /// Hours after which a copy counts as behind, or `None` to never alert.
    pub max_lag_hours: Option<i32>,
}

crate::redacted_debug!(struct UpdateOffsiteCopyRequest {
    enabled,
    endpoint,
    region,
    bucket,
    prefix,
    access_key_id,
    secret_access_key: _,
    cron_expression,
    after_maintenance,
    max_lag_hours,
});

/// Starts an offsite copy.
#[derive(Debug, Clone, Default, Deserialize, TS, utoipa::ToSchema)]
#[ts(export)]
pub struct RunOffsiteCopyRequest {
    /// Copies the repository as it is now even if it lost data since the last
    /// copy, which also removes that data from the bucket.
    #[serde(default)]
    pub accept_changes: bool,
}

/// A repository's offsite copy: its settings and where it stands. The secret
/// access key is never part of it.
#[derive(Debug, Clone, Serialize, TS, utoipa::ToSchema)]
#[ts(export)]
pub struct OffsiteCopyResponse {
    /// Whether scheduled copies run.
    pub enabled: bool,
    /// The S3 endpoint.
    pub endpoint: String,
    /// The region requests are signed for.
    pub region: String,
    /// The bucket.
    pub bucket: String,
    /// The folder in the bucket.
    pub prefix: String,
    /// The access key's ID.
    pub access_key_id: String,
    /// Cron expression, in the server's timezone.
    pub cron_expression: String,
    /// Whether the server's own maintenance is followed by a copy.
    pub after_maintenance: bool,
    /// Hours after which a copy counts as behind.
    pub max_lag_hours: Option<i32>,
    /// When the next copy runs.
    pub next_run_at: Option<Timestamp>,
    /// When the last copy ended, whatever its outcome.
    pub last_run_at: Option<Timestamp>,
    /// How the last copy ended.
    pub last_outcome: Option<OffsiteCopyOutcome>,
    /// Why the last copy did not succeed.
    pub last_error: Option<String>,
    /// When the copy in the bucket was taken.
    pub last_synced_at: Option<Timestamp>,
    #[ts(type = "number | null")]
    /// Seconds since the copy in the bucket was taken.
    pub lag_secs: Option<i64>,
    /// Whether the copy is older than `max_lag_hours`.
    pub behind: bool,
    #[ts(type = "number | null")]
    /// Size of the copy, in bytes.
    pub synced_bytes: Option<i64>,
    #[ts(type = "number | null")]
    /// Files in the copy.
    pub synced_files: Option<i64>,
    #[ts(type = "number | null")]
    /// Bytes the last successful copy uploaded.
    pub uploaded_bytes: Option<i64>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_never_prints_the_secret_access_key() {
        let request: UpdateOffsiteCopyRequest = serde_json::from_value(serde_json::json!({
            "enabled": true,
            "endpoint": "https://s3.example.com",
            "region": "us-east-1",
            "bucket": "backups",
            "prefix": "web",
            "access_key_id": "AKID",
            "secret_access_key": "hunter2",
            "cron_expression": "0 5 * * *",
            "after_maintenance": true,
            "max_lag_hours": 48,
        }))
        .unwrap();
        let printed = format!("{request:?}");
        assert!(!printed.contains("hunter2"), "{printed}");
        assert!(printed.contains("AKID"), "{printed}");
    }

    #[test]
    fn changes_are_not_accepted_unless_asked_for() {
        let request: RunOffsiteCopyRequest = serde_json::from_str("{}").unwrap();
        assert!(!request.accept_changes);
    }
}
