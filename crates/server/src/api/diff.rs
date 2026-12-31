// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use std::{collections::BinaryHeap, time::Duration};

use axum::{
    Json,
    extract::{Path as AxumPath, Query, State},
};
use serde::{Deserialize, Serialize};

use super::{
    auth::AuthUser,
    helpers::{PageLimit, ResultOffset},
    permissions::check_repo_permission,
};
use crate::{
    AppState, api::archives::get_repo_env, archive_index::read_borg_lines, borg::command_line,
    error::ApiError,
};

const DIFF_TIMEOUT: Duration = Duration::from_mins(1);
const LOCK_WAIT_SECS: &str = "60";

/// Result of a borg diff between two archives.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct DiffResponse {
    /// Files added in archive2.
    pub added: Vec<String>,
    /// Files removed from archive2.
    pub removed: Vec<String>,
    /// Files modified in archive2.
    pub modified: Vec<String>,
    /// Total number of changes found.
    pub total_changes: usize,
    /// Max entries returned per category.
    pub limit: usize,
    /// Number of changes skipped.
    pub offset: usize,
}

/// Query parameters for diffing two archives.
#[derive(Debug, Deserialize)]
pub struct DiffQuery {
    /// First archive name (base).
    pub archive1: String,
    /// Second archive name (comparison).
    pub archive2: String,
    /// Max entries to return per category (default: 100).
    pub limit: Option<PageLimit>,
    /// Offset into the combined sorted change list (default: 0).
    pub offset: Option<ResultOffset>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum ChangeCategory {
    Added,
    Removed,
    Modified,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum BorgDiffChangeType {
    Added,
    Removed,
    Modified,
    ModeChanged,
    OwnerChanged,
    LinkTargetChanged,
    TimeChanged,
    Unknown(String),
}

/// Borg names what an added or removed entry is, except for a regular file.
impl From<&str> for BorgDiffChangeType {
    fn from(value: &str) -> Self {
        match value {
            "added" | "added directory" | "added link" | "added fifo" | "added chrdev"
            | "added blkdev" => Self::Added,
            "removed" | "removed directory" | "removed link" | "removed fifo"
            | "removed chrdev" | "removed blkdev" => Self::Removed,
            "modified" => Self::Modified,
            "mode" | "mode changed" => Self::ModeChanged,
            "owner" | "owner changed" => Self::OwnerChanged,
            "changed link" | "link target changed" => Self::LinkTargetChanged,
            "ctime" | "mtime" | "time changed" => Self::TimeChanged,
            other => Self::Unknown(other.to_string()),
        }
    }
}

fn classify_change(change_type: &BorgDiffChangeType) -> ChangeCategory {
    match change_type {
        BorgDiffChangeType::Added => ChangeCategory::Added,
        BorgDiffChangeType::Removed => ChangeCategory::Removed,
        BorgDiffChangeType::Modified
        | BorgDiffChangeType::ModeChanged
        | BorgDiffChangeType::OwnerChanged
        | BorgDiffChangeType::LinkTargetChanged
        | BorgDiffChangeType::TimeChanged
        | BorgDiffChangeType::Unknown(_) => ChangeCategory::Modified,
    }
}

/// Parses one line of `borg diff --json-lines` output into a `(path, category)` pair,
/// logging and skipping (rather than failing the whole diff) a line that isn't valid
/// JSON or has no `path`.
pub(super) fn parse_diff_line(line: &str) -> Option<(String, ChangeCategory)> {
    let v: serde_json::Value = serde_json::from_str(line)
        .inspect_err(|e| {
            tracing::trace!(error = %e, "skipping unparseable borg diff line");
        })
        .ok()?;
    let path = v
        .get("path")
        .and_then(serde_json::Value::as_str)?
        .to_string();
    let category = v
        .get("changes")
        .and_then(serde_json::Value::as_array)
        .and_then(|changes| changes.first())
        .and_then(|c| c.get("type"))
        .and_then(serde_json::Value::as_str)
        .map_or(ChangeCategory::Modified, |change_type| {
            classify_change(&BorgDiffChangeType::from(change_type))
        });
    Some((path, category))
}

/// The changes a page is cut from: every change is counted, but only the
/// first ones by path, as many as the page reaches, are kept in memory.
struct FirstChanges {
    keep: usize,
    total: usize,
    first: BinaryHeap<(String, ChangeCategory)>,
}

impl FirstChanges {
    fn new(keep: usize) -> Self {
        Self {
            keep,
            total: 0,
            first: BinaryHeap::new(),
        }
    }

    fn add(&mut self, change: (String, ChangeCategory)) {
        self.total = self.total.saturating_add(1);
        self.first.push(change);
        if self.first.len() > self.keep {
            self.first.pop();
        }
    }
}

#[utoipa::path(
    get,
    path = "/api/repos/{repo_id}/archives/diff",
    tag = "Archives",
    operation_id = "diffArchives",
    params(
        ("repo_id" = i64, Path, description = "Repository ID"),
        ("archive1" = String, Query, description = "First archive name"),
        ("archive2" = String, Query, description = "Second archive name"),
        ("limit" = Option<i64>, Query,
            description = "Max entries to return, 1 to 1000 (default: 100)"),
        ("offset" = Option<i64>, Query,
            description = "Offset into combined sorted change list, at most 10000 (default: 0)"),
    ),
    responses(
        (status = 200, description = "Diff result", body = DiffResponse),
        (status = 400, description = "archive1 and archive2 are the same, or limit or offset is \
            out of range"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden"),
        (status = 404, description = "Archive not found"),
        (status = 429, description = "Too many archive reads are running already"),
        (status = 502, description = "Borg command failed"),
    )
)]
/// Diff two archives in a repository.
///
/// # Errors
///
/// Returns an error if:
/// - [`ApiError::BadRequest`]: the request is invalid
/// - [`ApiError::TooManyRequests`]: too many archive reads are running
/// - [`ApiError::Internal`]: an internal error occurs
pub async fn diff_archives(
    State(state): State<AppState>,
    auth: AuthUser,
    AxumPath(repo_id): AxumPath<i64>,
    Query(query): Query<DiffQuery>,
) -> Result<Json<DiffResponse>, ApiError> {
    check_repo_permission(&state.pool, &auth, repo_id, |p| p.can_view).await?;

    if query.archive1 == query.archive2 {
        return Err(ApiError::BadRequest(
            "archive1 and archive2 must be different".to_string(),
        ));
    }

    let limit = query.limit.map_or(100, PageLimit::count);
    let offset = query.offset.map_or(0, ResultOffset::count);

    let read = state.archive_reads.admit(auth.user_id, repo_id)?;
    let (borg_repo, env) = get_repo_env(&state.pool, &state.encryption_key, repo_id).await?;

    let line = command_line(&env);
    let [archive1, archive2] = line.two_archives(&borg_repo, &query.archive1, &query.archive2);

    let args = line.args([
        "diff",
        "--json-lines",
        "--lock-wait",
        LOCK_WAIT_SECS,
        "--",
        archive1.as_str(),
        archive2.as_str(),
    ]);
    let mut changes = FirstChanges::new(offset.saturating_add(limit));
    let diff = read.scope(read_borg_lines(
        &args,
        &env,
        &state.task_registry,
        DIFF_TIMEOUT,
        |line| {
            if let Some(change) = parse_diff_line(line) {
                changes.add(change);
            }
        },
    ));
    tokio::time::timeout(DIFF_TIMEOUT, diff)
        .await
        .map_err(|_| ApiError::Internal("borg diff timed out".to_string()))??;

    let total_changes = changes.total;
    let page = changes.first.into_sorted_vec().into_iter().skip(offset);

    let mut added = Vec::new();
    let mut removed = Vec::new();
    let mut modified = Vec::new();

    for (path, category) in page {
        match category {
            ChangeCategory::Added => added.push(path),
            ChangeCategory::Removed => removed.push(path),
            ChangeCategory::Modified => modified.push(path),
        }
    }

    Ok(Json(DiffResponse {
        added,
        removed,
        modified,
        total_changes,
        limit,
        offset,
    }))
}

#[cfg(test)]
mod tests {
    use sqlx::PgPool;

    use super::*;
    use crate::test_support::{
        build_test_state, grant_repo_view, insert_auth_user, insert_test_repo, install_fake_borg,
    };

    /// A borg whose `diff` prints one removed, one added and one modified
    /// path, out of order and with a blank line, and fails on anything else.
    const FAKE_BORG: &str = r#"#!/bin/sh
[ "$1" = diff ] && [ "$2" = --json-lines ] && [ "$5" = -- ] && [ "$7" = tuesday ] \
  || { echo "unexpected arguments: $*" >&2; exit 2; }
case "$6" in
  *storage.local*/backups/nightly::monday) ;;
  *) echo "unexpected archive: $6" >&2; exit 2 ;;
esac
printf '%s\n' \
  '{"path": "var/log/old.log", "changes": [{"type": "removed"}]}' \
  '' \
  '{"path": "etc/new.conf", "changes": [{"type": "added"}]}' \
  '{"path": "etc/hosts", "changes": [{"type": "modified"}]}'
"#;

    async fn diff_monday_against_tuesday(
        pool: PgPool,
        limit: Option<i64>,
        offset: Option<i64>,
    ) -> DiffResponse {
        diff_with_borg(pool, FAKE_BORG, limit, offset).await
    }

    /// Diffs `monday` against `tuesday` of a repository whose borg is `script`.
    async fn diff_with_borg(
        pool: PgPool,
        script: &str,
        limit: Option<i64>,
        offset: Option<i64>,
    ) -> DiffResponse {
        let state = build_test_state(pool, b"archive-diff-test-key");
        let repo_id = insert_test_repo(&state, "nightly").await;
        let viewer = insert_auth_user(&state.pool, "archive-diff-viewer").await;
        grant_repo_view(&state.pool, viewer.user_id, repo_id).await;

        let _gate = crate::borg::acquire_test_binary_gate().await;
        let (_borg_dir, _guard) = install_fake_borg(script).await;
        let Json(response) = diff_archives(
            State(state),
            viewer,
            AxumPath(repo_id),
            Query(DiffQuery {
                archive1: "monday".to_owned(),
                archive2: "tuesday".to_owned(),
                limit: limit.map(|limit| PageLimit::try_from(limit).unwrap()),
                offset: offset.map(|offset| ResultOffset::try_from(offset).unwrap()),
            }),
        )
        .await
        .unwrap();
        response
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires DATABASE_URL"]
    async fn a_diff_sorts_every_change_into_its_category(pool: PgPool) {
        let response = diff_monday_against_tuesday(pool, None, None).await;

        assert_eq!(response.added, ["etc/new.conf"]);
        assert_eq!(response.removed, ["var/log/old.log"]);
        assert_eq!(response.modified, ["etc/hosts"]);
        assert_eq!(response.total_changes, 3);
        assert_eq!((response.limit, response.offset), (100, 0));
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires DATABASE_URL"]
    async fn borg_diff_does_not_see_the_servers_environment(pool: PgPool) {
        assert!(
            std::env::var("DATABASE_URL").is_ok(),
            "the server's own DATABASE_URL is set while this test runs"
        );
        let response = diff_with_borg(
            pool,
            "#!/bin/sh\nprintf '{\"path\": \"db=%s pass=%s\", \"changes\": [{\"type\": \
             \"added\"}]}\\n' \"${DATABASE_URL:-unset}\" \"${BORG_PASSPHRASE:-unset}\"\n",
            None,
            None,
        )
        .await;

        assert_eq!(response.added, ["db=unset pass=secret"]);
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires DATABASE_URL"]
    async fn a_page_is_cut_from_the_path_sorted_changes(pool: PgPool) {
        let response = diff_monday_against_tuesday(pool, Some(1), Some(1)).await;

        assert_eq!(response.added, ["etc/new.conf"]);
        assert!(response.removed.is_empty(), "got {response:?}");
        assert!(response.modified.is_empty(), "got {response:?}");
        assert_eq!(response.total_changes, 3);
        assert_eq!((response.limit, response.offset), (1, 1));
    }

    /// A page holds the first changes by path whatever order borg prints them
    /// in, and keeps no more than those in memory while counting them all.
    #[test]
    fn only_the_changes_a_page_reaches_are_kept() {
        let mut changes = FirstChanges::new(2);
        for path in ["d", "a", "c", "b"] {
            changes.add((path.to_owned(), ChangeCategory::Added));
            assert!(changes.first.len() <= 2);
        }

        assert_eq!(changes.total, 4);
        let kept: Vec<String> = changes
            .first
            .into_sorted_vec()
            .into_iter()
            .map(|(path, _)| path)
            .collect();
        assert_eq!(kept, ["a", "b"]);
    }

    #[test]
    fn classify_known_types() {
        assert_eq!(
            classify_change(&BorgDiffChangeType::from("added")),
            ChangeCategory::Added
        );
        assert_eq!(
            classify_change(&BorgDiffChangeType::from("removed")),
            ChangeCategory::Removed
        );
        assert_eq!(
            classify_change(&BorgDiffChangeType::from("modified")),
            ChangeCategory::Modified
        );
        assert_eq!(
            classify_change(&BorgDiffChangeType::from("mode changed")),
            ChangeCategory::Modified
        );
        assert_eq!(
            classify_change(&BorgDiffChangeType::from("owner changed")),
            ChangeCategory::Modified
        );
        assert_eq!(
            classify_change(&BorgDiffChangeType::from("link target changed")),
            ChangeCategory::Modified
        );
        assert_eq!(
            classify_change(&BorgDiffChangeType::from("time changed")),
            ChangeCategory::Modified
        );
        assert_eq!(
            classify_change(&BorgDiffChangeType::from("unknown type")),
            ChangeCategory::Modified
        );
    }

    /// Lines as borg 1.4.5 prints them.
    #[test]
    fn added_and_removed_entries_of_every_kind_are_told_from_modified_ones() {
        use ChangeCategory::{Added, Modified, Removed};
        for (changes, category) in [
            (r#"{"size": 2, "type": "added"}"#, Added),
            (r#"{"type": "added directory"}"#, Added),
            (r#"{"type": "added link"}"#, Added),
            (r#"{"type": "added fifo"}"#, Added),
            (r#"{"type": "added chrdev"}"#, Added),
            (r#"{"type": "added blkdev"}"#, Added),
            (r#"{"size": 2, "type": "removed"}"#, Removed),
            (r#"{"type": "removed directory"}"#, Removed),
            (r#"{"type": "removed link"}"#, Removed),
            (r#"{"type": "removed fifo"}"#, Removed),
            (r#"{"type": "removed chrdev"}"#, Removed),
            (r#"{"type": "removed blkdev"}"#, Removed),
            (
                r#"{"added": 7, "removed": 2, "type": "modified"}"#,
                Modified,
            ),
            (r#"{"type": "changed link"}, {"type": "mtime"}"#, Modified),
            (r#"{"type": "mode"}, {"type": "ctime"}"#, Modified),
            (r#"{"type": "owner"}"#, Modified),
            (r#"{"type": "ctime"}"#, Modified),
        ] {
            let line = format!(r#"{{"changes": [{changes}], "path": "etc/x"}}"#);
            assert_eq!(
                parse_diff_line(&line),
                Some(("etc/x".to_owned(), category)),
                "{line}"
            );
        }
    }

    #[test]
    fn parse_diff_lines() {
        let lines = [
            r#"{"path": "etc/hosts", "changes": [{"type": "modified"}]}"#,
            r#"{"path": "etc/new-file", "changes": [{"type": "added"}]}"#,
            r#"{"path": "etc/old-file", "changes": [{"type": "removed"}]}"#,
        ];

        let mut entries: Vec<(String, ChangeCategory)> =
            lines.iter().copied().filter_map(parse_diff_line).collect();

        entries.sort_by(|a, b| a.0.cmp(&b.0));

        let [hosts, new_file, old_file] = entries.as_slice() else {
            panic!("expected exactly 3 entries, got {entries:?}");
        };
        assert_eq!(hosts, &("etc/hosts".to_string(), ChangeCategory::Modified));
        assert_eq!(
            new_file,
            &("etc/new-file".to_string(), ChangeCategory::Added)
        );
        assert_eq!(
            old_file,
            &("etc/old-file".to_string(), ChangeCategory::Removed)
        );
    }
}
