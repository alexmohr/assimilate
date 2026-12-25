// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Where a sync gets an archive's hostname and end time from without asking
//! `borg info` for each archive: the records it already has, and one
//! `borg list` for all the archives it does not have them for.

use std::{
    collections::{HashMap, HashSet},
    time::Duration,
};

use serde_json::Value;
use tracing::warn;

use super::{
    archive_metadata::{archive_metadata_missing, merge_missing_metadata, parse_borg_timestamp},
    borg_ops::extract_borg_error,
};
use crate::{api::archives::LOCK_WAIT_SECS, borg::Borg, db::ArchiveSpan, error::ApiError};

/// Fields a plain `borg list --json` leaves out. Borg reads each listed
/// archive's metadata for them, one small object per archive.
const METADATA_FORMAT: &str = "{hostname}{end}";

/// The archives whose hostname and end time are on record, each with the time
/// its run took.
pub(super) struct StoredArchives(HashMap<String, Vec<ArchiveSpan>>);

impl StoredArchives {
    pub(super) fn new(spans: Vec<ArchiveSpan>) -> Self {
        let mut by_name: HashMap<String, Vec<ArchiveSpan>> = HashMap::new();
        for span in spans {
            by_name
                .entry(span.archive_name.clone())
                .or_default()
                .push(span);
        }
        Self(by_name)
    }

    /// Whether the listed `archive` is one of these. It is not when it only
    /// shares its name with one, as an archive deleted and created again
    /// does: borg then started writing it outside the recorded time.
    pub(super) fn hold(&self, archive: &Value) -> bool {
        let start = archive["start"].as_str().and_then(parse_borg_timestamp);
        let spans = archive["name"].as_str().and_then(|name| self.0.get(name));
        start.zip(spans).is_some_and(|(start, spans)| {
            // Borg lists whole seconds, an agent reports fractions of them.
            let end_of_second = start.checked_add(shared::time::seconds(1)).unwrap_or(start);
            spans
                .iter()
                .any(|span| span.started_at < end_of_second && start <= span.finished_at)
        })
    }
}

/// The listing a sync works from, and how to ask borg for more about it.
pub(super) struct MetadataListing<'a> {
    pub(super) borg_repo: &'a str,
    pub(super) env: &'a HashMap<String, String>,
    pub(super) timeout: Duration,
    /// Every archive of the repository, oldest first, as borg lists them.
    pub(super) archives: &'a [Value],
    pub(super) task_registry: &'a shared::task_registry::TaskRegistry,
}

impl MetadataListing<'_> {
    /// Copies of `wanted` with the metadata they miss, as far as one more
    /// `borg list` supplies it. A failure is only logged: whatever is still
    /// missing afterwards is read archive by archive.
    pub(super) async fn fill_in(&self, wanted: &[&Value]) -> Vec<Value> {
        let mut filled: Vec<Value> = wanted.iter().map(|archive| (*archive).clone()).collect();
        let Some(newest) = self.newest_covering(wanted) else {
            return filled;
        };
        match self.read(newest).await {
            Ok(listed) => {
                let listed: HashMap<Option<&str>, &Value> = listed
                    .iter()
                    .map(|entry| (entry["name"].as_str(), entry))
                    .collect();
                for archive in &mut filled {
                    let entry = listed
                        .get(&archive["name"].as_str())
                        .filter(|entry| entry["id"] == archive["id"]);
                    if let Some(entry) = entry {
                        merge_missing_metadata(archive, entry);
                    }
                }
            }
            Err(e) => warn!(
                error = %e,
                "could not list archive metadata, reading it archive by archive"
            ),
        }
        filled
    }

    /// How many of the repository's newest archives have to be listed to see
    /// every one of `wanted` that misses metadata, `None` if none does.
    fn newest_covering(&self, wanted: &[&Value]) -> Option<usize> {
        let missing: HashSet<&str> = wanted
            .iter()
            .filter(|archive| archive_metadata_missing(archive))
            .filter_map(|archive| archive["name"].as_str())
            .filter(|name| !name.is_empty())
            .collect();
        let older = self.archives.iter().position(|archive| {
            archive["name"]
                .as_str()
                .is_some_and(|name| missing.contains(name))
        })?;
        Some(self.archives.len().saturating_sub(older))
    }

    async fn read(&self, newest: usize) -> Result<Vec<Value>, ApiError> {
        let newest = newest.to_string();
        let options = [
            "--json",
            "--format",
            METADATA_FORMAT,
            "--last",
            &newest,
            "--lock-wait",
            LOCK_WAIT_SECS,
            "--",
        ];
        let borg = Borg::new().with_registry(self.task_registry.clone());
        let listing = borg.run_built(
            |line| line.repo_list(&options, Some(self.borg_repo)),
            self.env,
        );
        let output = tokio::time::timeout(self.timeout, listing)
            .await
            .map_err(|_| {
                ApiError::Internal(format!("timed out after {}s", self.timeout.as_secs()))
            })?
            .map_err(|e| ApiError::Internal(format!("failed to execute borg: {e}")))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(ApiError::Internal(extract_borg_error(&stderr).to_owned()));
        }
        let mut listing: Value = serde_json::from_slice(&output.stdout)
            .map_err(|e| ApiError::Internal(format!("malformed JSON: {e}")))?;
        match listing.get_mut("archives").map(Value::take) {
            Some(Value::Array(archives)) => Ok(archives),
            _ => Err(ApiError::Internal("no archives in the listing".to_owned())),
        }
    }
}
