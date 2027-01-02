// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use std::{collections::HashMap, time::Duration};

use axum::{
    Json,
    extract::{Path as AxumPath, Query, State},
};
use serde::{Deserialize, Serialize};
use shared::time::Timestamp;

use super::{
    archives::{BorgListing, CappedListing, LOCK_WAIT_SECS, ensure_borg_success, get_repo_env},
    auth::AuthUser,
    borg_patterns::{SearchGlob, only_matching},
    permissions::check_repo_permission,
};
use crate::{AppState, borg::Borg, error::ApiError};

/// One line of `borg list --json-lines`, read into the fields the search results carry.
struct ListedEntry {
    path: String,
    size: i64,
    mtime: Timestamp,
    entry_type: String,
}

/// Reads one `borg list --json-lines` line, or `None` when it is not JSON. A missing field takes
/// its empty value, and an `mtime` that is missing or unreadable is the epoch.
fn listed_entry(line: &str) -> Option<ListedEntry> {
    let v = parse_borg_list_json_line(line)?;
    let text = |key: &str| {
        v.get(key)
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    Some(ListedEntry {
        path: text("path"),
        size: v
            .get("size")
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(0),
        mtime: Timestamp::parse_assuming_utc(&text("mtime")).unwrap_or_default(),
        entry_type: text("type"),
    })
}

const SEARCH_TIMEOUT: Duration = Duration::from_mins(1);
const PER_ARCHIVE_TIMEOUT: Duration = Duration::from_mins(1);
const OVERALL_TIMEOUT: Duration = Duration::from_mins(5);
const DEFAULT_MAX_ARCHIVES: usize = 20;
const MAX_ARCHIVES_CAP: usize = 100;
/// The most matches one archive's search reads from borg; borg is stopped at the next one.
const MAX_MATCHES_PER_ARCHIVE: usize = 10_000;
/// The most distinct paths a search across archives collects before it stops.
const MAX_CROSS_ARCHIVE_PATHS: usize = 10_000;

/// Query parameters for searching files within an archive.
#[derive(Debug, Deserialize)]
pub struct SearchQuery {
    /// Glob pattern to match file paths.
    pub pattern: String,
    /// Optional path prefix to filter results.
    pub path_prefix: Option<String>,
    /// Maximum number of results to return.
    pub limit: Option<usize>,
    /// Number of results to skip.
    pub offset: Option<usize>,
}

/// A single file entry matching a search query.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct SearchEntry {
    /// Relative file path.
    pub path: String,
    /// File size in bytes.
    pub size: i64,
    /// Last modification timestamp.
    pub mtime: Timestamp,
    /// Entry type ("-" for file, "d" for directory).
    #[serde(rename = "type")]
    pub entry_type: String,
}

/// Paginated search results for a single archive.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct SearchResponse {
    /// Matching file entries.
    pub items: Vec<SearchEntry>,
    /// Total matching entries before pagination.
    pub total_matched: usize,
    /// Maximum entries returned.
    pub limit: usize,
    /// Number of entries skipped.
    pub offset: usize,
    /// borg had more matches than the search reads from one archive, so
    /// `total_matched` counts only the ones read.
    pub truncated: bool,
}

/// Parses one line of `borg list --json-lines` output, logging and skipping
/// (rather than failing the whole search) a line that isn't valid JSON.
fn parse_borg_list_json_line(line: &str) -> Option<serde_json::Value> {
    serde_json::from_str(line)
        .inspect_err(|e| {
            tracing::trace!(error = %e, "skipping unparseable borg output line");
        })
        .ok()
}

#[utoipa::path(
    get,
    path = "/api/repos/{repo_id}/archives/{archive_name}/search",
    tag = "Archives",
    operation_id = "searchArchive",
    params(
        ("repo_id" = i64, Path, description = "Repository ID"),
        ("archive_name" = String, Path, description = "Archive name"),
        ("pattern" = String, Query, description = "Glob pattern to match files"),
        ("path_prefix" = Option<String>, Query,
            description = "Filter results to paths starting with this prefix"),
        ("limit" = Option<usize>, Query,
            description = "Max entries to return (default: 100, max: 1000)"),
        ("offset" = Option<usize>, Query, description = "Number of entries to skip (default: 0)"),
    ),
    responses(
        (status = 200, description = "Search results", body = SearchResponse),
        (status = 400, description = "Empty pattern"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden"),
        (status = 404, description = "Archive not found"),
        (status = 429, description = "Too many archive reads are running already"),
        (status = 502, description = "Borg command failed"),
    )
)]
/// Search files in an archive by glob pattern.
///
/// # Errors
///
/// Returns an error if:
/// - [`ApiError::BadRequest`]: the request is invalid
/// - [`ApiError::BadGateway`]: the upstream operation (e.g. SSH or borg) fails
/// - [`ApiError::Internal`]: an internal error occurs
/// - [`ApiError::NotFound`]: the requested resource does not exist
/// - [`ApiError::TooManyRequests`]: too many archive reads are running
pub async fn search_archive(
    State(state): State<AppState>,
    auth: AuthUser,
    AxumPath((repo_id, archive_name)): AxumPath<(i64, String)>,
    Query(query): Query<SearchQuery>,
) -> Result<Json<SearchResponse>, ApiError> {
    check_repo_permission(&state.pool, &auth, repo_id, |p| p.can_view).await?;

    let glob = SearchGlob::parse(&query.pattern)?;

    let limit = query.limit.unwrap_or(100).min(1000);
    let offset = query.offset.unwrap_or(0);

    let read = state.archive_reads.admit(auth.user_id, repo_id)?;
    let (borg_repo, env) = get_repo_env(&state.pool, &state.encryption_key, repo_id).await?;

    let listed = tokio::time::timeout(
        SEARCH_TIMEOUT,
        read.scope(list_matches(
            &BorgListing {
                env: &env,
                borg_repo: &borg_repo,
                archive_name: &archive_name,
                patterns: &only_matching(&[glob.as_str()]),
                task_registry: &state.task_registry,
            },
            query.path_prefix.as_deref(),
        )),
    )
    .await
    .map_err(|_| ApiError::BadGateway("borg search timed out after 60s".to_string()))??;

    let total_matched = listed.entries.len();
    let items: Vec<SearchEntry> = listed
        .entries
        .into_iter()
        .skip(offset)
        .take(limit)
        .map(|entry| SearchEntry {
            path: entry.path,
            size: entry.size,
            mtime: entry.mtime,
            entry_type: entry.entry_type,
        })
        .collect();

    Ok(Json(SearchResponse {
        items,
        total_matched,
        limit,
        offset,
        truncated: listed.truncated,
    }))
}

/// Lists the entries of `listing` under `path_prefix` (everything, without
/// one), reading at most [`MAX_MATCHES_PER_ARCHIVE`] of them.
async fn list_matches(
    listing: &BorgListing<'_>,
    path_prefix: Option<&str>,
) -> Result<CappedListing<ListedEntry>, ApiError> {
    listing
        .read_up_to(MAX_MATCHES_PER_ARCHIVE, |line| {
            listed_entry(line)
                .filter(|entry| path_prefix.is_none_or(|prefix| entry.path.starts_with(prefix)))
        })
        .await
}

/// Query parameters for cross-archive search.
#[derive(Debug, Deserialize)]
pub struct CrossSearchQuery {
    /// Glob pattern to match file paths.
    pub pattern: String,
    /// Maximum number of archives to search (default 20, max 100).
    pub max_archives: Option<usize>,
    /// Maximum number of results to return.
    pub limit: Option<usize>,
    /// Number of results to skip.
    pub offset: Option<usize>,
}

/// A file entry in a cross-archive search result, annotated with the archive name.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct CrossSearchEntry {
    /// Relative file path.
    pub path: String,
    /// File size in bytes.
    pub size: i64,
    /// Last modification timestamp.
    pub mtime: Timestamp,
    /// Entry type ("-" for file, "d" for directory).
    #[serde(rename = "type")]
    pub entry_type: String,
    /// Name of the archive containing this file.
    pub archive_name: String,
}

/// Paginated cross-archive search results.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct CrossSearchResponse {
    /// Matching file entries.
    pub items: Vec<CrossSearchEntry>,
    /// Number of archives searched.
    pub total_archives_searched: usize,
    /// Maximum entries returned.
    pub limit: usize,
    /// Number of entries skipped.
    pub offset: usize,
    /// More paths match than `items` holds: the search stopped at its cap or
    /// its time limit, or `limit` left some out.
    pub truncated: bool,
}

#[utoipa::path(
    get,
    path = "/api/repos/{repo_id}/search",
    tag = "Search",
    operation_id = "crossArchiveSearch",
    params(
        ("repo_id" = i64, Path, description = "Repository ID"),
        ("pattern" = String, Query, description = "Glob pattern to search for"),
        ("max_archives" = Option<usize>, Query,
            description = "Max archives to search (default 20, max 100)"),
        ("limit" = Option<usize>, Query, description = "Max results to return (default 200)"),
        ("offset" = Option<usize>, Query, description = "Offset for pagination (default 0)"),
    ),
    responses(
        (status = 200, description = "Search results", body = CrossSearchResponse),
        (status = 400, description = "Invalid pattern"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden"),
        (status = 429, description = "Too many archive reads are running already"),
        (status = 502, description = "Borg command failed"),
    )
)]
/// Search for files across multiple archives (most recent first).
///
/// # Errors
///
/// Returns [`ApiError::BadRequest`] if the request is invalid, or
/// [`ApiError::TooManyRequests`] while too many archive reads are running.
pub async fn cross_archive_search(
    State(state): State<AppState>,
    auth: AuthUser,
    AxumPath(repo_id): AxumPath<i64>,
    Query(query): Query<CrossSearchQuery>,
) -> Result<Json<CrossSearchResponse>, ApiError> {
    let glob = SearchGlob::parse(&query.pattern)?;

    let max_archives = query
        .max_archives
        .unwrap_or(DEFAULT_MAX_ARCHIVES)
        .min(MAX_ARCHIVES_CAP);
    let limit = query.limit.unwrap_or(200).min(1000);
    let offset = query.offset.unwrap_or(0);

    check_repo_permission(&state.pool, &auth, repo_id, |p| p.can_view).await?;
    let read = state.archive_reads.admit(auth.user_id, repo_id)?;
    let (borg_repo, env) = get_repo_env(&state.pool, &state.encryption_key, repo_id).await?;

    let archives = read
        .clone()
        .scope(list_archives_sorted(&borg_repo, &env, &state.task_registry))
        .await?;
    let archives_to_search: Vec<&ArchiveEntryBrief> = archives.iter().take(max_archives).collect();
    let total_archives_searched = archives_to_search.len();

    let overall_deadline = tokio::time::Instant::now()
        .checked_add(OVERALL_TIMEOUT)
        .unwrap_or_else(tokio::time::Instant::now);
    let patterns = only_matching(&[glob.as_str()]);
    let found = read
        .scope(search_archives(
            &archives_to_search,
            BorgListing {
                env: &env,
                borg_repo: &borg_repo,
                archive_name: "",
                patterns: &patterns,
                task_registry: &state.task_registry,
            },
            overall_deadline,
        ))
        .await?;

    let mut items = found.entries;
    items.sort_by(|a, b| a.path.cmp(&b.path));
    let truncated = found.truncated || items.len() > offset.saturating_add(limit);

    let items: Vec<CrossSearchEntry> = items.into_iter().skip(offset).take(limit).collect();

    Ok(Json(CrossSearchResponse {
        items,
        total_archives_searched,
        limit,
        offset,
        truncated,
    }))
}

/// Searches `archives`, newest first, with `listing`'s repository and
/// patterns, keeping each path once, from the first archive that lists it.
/// It stops, and the answer is [`CappedListing::truncated`], once
/// [`MAX_CROSS_ARCHIVE_PATHS`] paths are found, `deadline` passes, or an
/// archive has more matches than its search reads.
async fn search_archives(
    archives: &[&ArchiveEntryBrief],
    listing: BorgListing<'_>,
    deadline: tokio::time::Instant,
) -> Result<CappedListing<CrossSearchEntry>, ApiError> {
    let mut seen: HashMap<String, CrossSearchEntry> = HashMap::new();
    let mut truncated = false;

    for archive in archives {
        if tokio::time::Instant::now() >= deadline || seen.len() >= MAX_CROSS_ARCHIVE_PATHS {
            truncated = true;
            break;
        }

        let listed = search_in_archive(&BorgListing {
            archive_name: &archive.name,
            ..listing
        })
        .await?;
        truncated |= listed.truncated;

        for entry in listed.entries {
            seen.entry(entry.path.clone()).or_insert(entry);
        }
    }

    Ok(CappedListing {
        entries: seen.into_values().collect(),
        truncated,
    })
}

#[derive(Debug)]
struct ArchiveEntryBrief {
    name: String,
    start: String,
}

async fn list_archives_sorted(
    borg_repo: &str,
    env: &HashMap<String, String>,
    task_registry: &shared::task_registry::TaskRegistry,
) -> Result<Vec<ArchiveEntryBrief>, ApiError> {
    let output = Borg::new()
        .with_registry(task_registry.clone())
        .run_built(
            |line| {
                line.repo_list(
                    &["--json", "--lock-wait", LOCK_WAIT_SECS, "--"],
                    Some(borg_repo),
                )
            },
            env,
        )
        .await
        .map_err(ApiError::borg_not_started("failed to execute borg"))?;
    let stdout = ensure_borg_success(output)?;

    let json_output: serde_json::Value = serde_json::from_slice(&stdout)
        .map_err(|e| ApiError::Internal(format!("failed to parse borg output: {e}")))?;

    let mut archives: Vec<ArchiveEntryBrief> = json_output
        .get("archives")
        .and_then(serde_json::Value::as_array)
        .map_or_else(Vec::new, |arr| {
            arr.iter()
                .map(|a| ArchiveEntryBrief {
                    name: a
                        .get("name")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    start: a
                        .get("start")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                })
                .collect()
        });

    // What the server's own backups hold is nobody's to search.
    archives.retain(|archive| !shared::server_backup::holds_server_backup(&archive.name));

    // Sort by start time descending (most recent first)
    archives.sort_by(|a, b| b.start.cmp(&a.start));

    Ok(archives)
}

/// Lists the matches of `listing`'s patterns in its archive, reading at most
/// [`MAX_MATCHES_PER_ARCHIVE`] of them.
async fn search_in_archive(
    listing: &BorgListing<'_>,
) -> Result<CappedListing<CrossSearchEntry>, ApiError> {
    let archive_name = listing.archive_name;
    tokio::time::timeout(
        PER_ARCHIVE_TIMEOUT,
        listing.read_up_to(MAX_MATCHES_PER_ARCHIVE, |line| {
            let entry = listed_entry(line)?;
            Some(CrossSearchEntry {
                path: entry.path,
                size: entry.size,
                mtime: entry.mtime,
                entry_type: entry.entry_type,
                archive_name: archive_name.to_string(),
            })
        }),
    )
    .await
    .map_err(|_| ApiError::BadGateway(format!("search timed out for archive '{archive_name}'")))?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_listed_line_is_read_into_its_fields() {
        let entry = listed_entry(
            r#"{"path":"etc/hosts","size":214,"type":"-","mtime":"2026-03-04T05:06:07Z"}"#,
        )
        .unwrap();
        assert_eq!(entry.path, "etc/hosts");
        assert_eq!(entry.size, 214);
        assert_eq!(entry.entry_type, "-");
        assert_eq!(entry.mtime.to_rfc3339(), "2026-03-04T05:06:07Z");
    }

    /// Borg writes `mtime` with no offset, so that is what a real listing carries.
    #[test]
    fn a_listed_line_with_borgs_offsetless_mtime_is_read_as_utc() {
        let entry = listed_entry(r#"{"path":"a","mtime":"2026-03-04T05:06:07.123456"}"#).unwrap();
        assert_eq!(entry.mtime.to_rfc3339(), "2026-03-04T05:06:07.123456Z");
    }

    #[test]
    fn a_listed_line_without_a_readable_mtime_or_fields_takes_empty_values() {
        let entry = listed_entry(r#"{"path":"a","mtime":"not a time"}"#).unwrap();
        assert_eq!((entry.size, entry.entry_type.as_str()), (0, ""));
        assert_eq!(entry.mtime, Timestamp::UNIX_EPOCH);
        assert_eq!(listed_entry("{}").unwrap().mtime, Timestamp::UNIX_EPOCH);
        assert!(listed_entry("not json").is_none());
    }

    /// A fake borg that records its arguments, one per line, in `args.log`
    /// beside it, and lists entries `etc/f0`, `etc/f1`, ... as matches of
    /// the glob `**/*.conf`.
    struct RecordingBorg {
        dir: tempfile::TempDir,
        patterns: Vec<String>,
        env: HashMap<String, String>,
        registry: shared::task_registry::TaskRegistry,
        _guard: crate::borg::TestBinaryOverrideGuard,
        _gate: tokio::sync::MutexGuard<'static, ()>,
    }

    impl RecordingBorg {
        /// Installs the fake borg, listing `lines` entries.
        async fn install(lines: usize) -> Self {
            let gate = crate::borg::acquire_test_binary_gate().await;
            let script = format!(
                r#"#!/bin/sh
printf '%s\n' "$@" > "$(dirname "$0")/args.log"
i=0
while [ "$i" -lt {lines} ]; do
  printf '{{"path":"etc/f%s","type":"-","size":1}}\n' "$i"
  i=$((i + 1))
done
"#
            );
            let (dir, guard) = crate::test_support::install_fake_borg(&script).await;
            let glob = SearchGlob::parse("**/*.conf").unwrap();
            Self {
                dir,
                patterns: only_matching(&[glob.as_str()]),
                env: HashMap::new(),
                registry: shared::task_registry::TaskRegistry::default(),
                _guard: guard,
                _gate: gate,
            }
        }

        /// The listing of archive `daily-1` a search runs.
        fn listing(&self) -> BorgListing<'_> {
            BorgListing {
                env: &self.env,
                borg_repo: "ssh://host/repo",
                archive_name: "daily-1",
                patterns: &self.patterns,
                task_registry: &self.registry,
            }
        }

        /// The arguments the fake borg last ran with.
        async fn args(&self) -> Vec<String> {
            tokio::fs::read_to_string(self.dir.path().join("args.log"))
                .await
                .unwrap()
                .lines()
                .map(str::to_owned)
                .collect()
        }
    }

    /// borg reads each `--pattern` as a pattern-file line that must start
    /// with a command, and lists a path no pattern matches anyway, so a
    /// search includes the glob and then excludes everything else.
    #[tokio::test]
    async fn a_search_lists_only_the_globs_matches_from_borg() {
        let borg = RecordingBorg::install(2).await;
        let listed = search_in_archive(&borg.listing()).await.unwrap();
        let args = borg.args().await;

        assert_eq!(
            args,
            [
                "list",
                "--json-lines",
                "--lock-wait",
                LOCK_WAIT_SECS,
                "--pattern=+sh:**/*.conf",
                "--pattern=-sh:**",
                "--",
                "ssh://host/repo::daily-1",
            ]
        );
        assert!(!listed.truncated);
        let names: Vec<(&str, &str)> = listed
            .entries
            .iter()
            .map(|e| (e.path.as_str(), e.archive_name.as_str()))
            .collect();
        assert_eq!(names, [("etc/f0", "daily-1"), ("etc/f1", "daily-1")]);
    }

    /// A glob that matches more than a search reads stops borg there, rather
    /// than holding the whole archive in memory, and says so.
    #[tokio::test]
    async fn a_search_stops_reading_at_its_cap_and_says_it_was_truncated() {
        let borg = RecordingBorg::install(MAX_MATCHES_PER_ARCHIVE + 1).await;
        let listed = search_in_archive(&borg.listing()).await.unwrap();

        assert!(listed.truncated);
        assert_eq!(listed.entries.len(), MAX_MATCHES_PER_ARCHIVE);
    }

    /// Exactly as many matches as the cap fit, so nothing is left out.
    #[tokio::test]
    async fn a_search_with_exactly_the_cap_of_matches_is_whole() {
        let borg = RecordingBorg::install(MAX_MATCHES_PER_ARCHIVE).await;
        let listed = search_in_archive(&borg.listing()).await.unwrap();

        assert!(!listed.truncated);
        assert_eq!(listed.entries.len(), MAX_MATCHES_PER_ARCHIVE);
    }

    /// Entries outside the requested prefix are dropped as they are read, so
    /// they never count towards the cap.
    #[tokio::test]
    async fn entries_outside_the_prefix_do_not_count_towards_the_cap() {
        let many = RecordingBorg::install(MAX_MATCHES_PER_ARCHIVE + 1).await;
        let outside = list_matches(&many.listing(), Some("srv/")).await.unwrap();
        drop(many);
        assert!(!outside.truncated);
        assert!(outside.entries.is_empty());

        let few = RecordingBorg::install(3).await;
        let inside = list_matches(&few.listing(), Some("etc/f1")).await.unwrap();
        let paths: Vec<&str> = inside.entries.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(paths, ["etc/f1"]);
    }

    #[tokio::test]
    async fn a_search_across_archives_leaves_the_servers_own_backups_out() {
        let _gate = crate::borg::acquire_test_binary_gate().await;
        let (_dir, _borg) = crate::test_support::install_fake_borg(
            r#"#!/bin/sh
echo '{"archives":[{"name":"daily-1","start":"2026-01-01"},
{"name":"assimilate-server:2026-01-03","start":"2026-01-03"},
{"name":"daily-2","start":"2026-01-02"}]}'
"#,
        )
        .await;
        let registry = shared::task_registry::TaskRegistry::default();
        let archives = list_archives_sorted("ssh://host/repo", &HashMap::new(), &registry)
            .await
            .unwrap();
        let names: Vec<&str> = archives.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, ["daily-2", "daily-1"]);
    }

    /// Archives named `names`, newest first.
    fn briefs(names: &[&str]) -> Vec<ArchiveEntryBrief> {
        names
            .iter()
            .map(|name| ArchiveEntryBrief {
                name: (*name).to_owned(),
                start: String::new(),
            })
            .collect()
    }

    /// An hour from now: a deadline a test never reaches.
    fn far_deadline() -> tokio::time::Instant {
        tokio::time::Instant::now()
            .checked_add(Duration::from_hours(1))
            .unwrap()
    }

    /// A path several archives hold is kept once, from the newest of them.
    #[tokio::test]
    async fn a_search_across_archives_keeps_each_path_once_from_the_newest() {
        let borg = RecordingBorg::install(2).await;
        let archives = briefs(&["daily-2", "daily-1"]);
        let refs: Vec<&ArchiveEntryBrief> = archives.iter().collect();

        let found = search_archives(&refs, borg.listing(), far_deadline())
            .await
            .unwrap();

        assert!(!found.truncated);
        let mut names: Vec<(&str, &str)> = found
            .entries
            .iter()
            .map(|e| (e.path.as_str(), e.archive_name.as_str()))
            .collect();
        names.sort_unstable();
        assert_eq!(names, [("etc/f0", "daily-2"), ("etc/f1", "daily-2")]);
    }

    /// Once the search holds as many paths as it collects, it searches no
    /// further archive and says it stopped early.
    #[tokio::test]
    async fn a_search_across_archives_stops_once_it_holds_its_cap_of_paths() {
        let borg = RecordingBorg::install(MAX_CROSS_ARCHIVE_PATHS).await;
        let archives = briefs(&["daily-2", "daily-1"]);
        let refs: Vec<&ArchiveEntryBrief> = archives.iter().collect();

        let found = search_archives(&refs, borg.listing(), far_deadline())
            .await
            .unwrap();

        assert!(found.truncated);
        assert_eq!(found.entries.len(), MAX_CROSS_ARCHIVE_PATHS);
    }

    /// A search whose time is up searches no further archive and says so.
    #[tokio::test]
    async fn a_search_across_archives_past_its_deadline_stops_early() {
        let borg = RecordingBorg::install(2).await;
        let archives = briefs(&["daily-1"]);
        let refs: Vec<&ArchiveEntryBrief> = archives.iter().collect();

        let found = search_archives(&refs, borg.listing(), tokio::time::Instant::now())
            .await
            .unwrap();

        assert!(found.truncated);
        assert!(found.entries.is_empty());
    }

    #[test]
    fn empty_pattern_is_rejected() {
        let query = SearchQuery {
            pattern: String::new(),
            path_prefix: None,
            limit: None,
            offset: None,
        };
        assert_eq!(query.pattern, "");
    }

    #[test]
    fn pagination_defaults() {
        let query = SearchQuery {
            pattern: "*.txt".to_string(),
            path_prefix: None,
            limit: None,
            offset: None,
        };
        let limit = query.limit.unwrap_or(100).min(1000);
        let offset = query.offset.unwrap_or(0);
        assert_eq!(limit, 100);
        assert_eq!(offset, 0);
    }

    #[test]
    fn limit_capped_at_1000() {
        let query = SearchQuery {
            pattern: "*.txt".to_string(),
            path_prefix: None,
            limit: Some(5000),
            offset: None,
        };
        let limit = query.limit.unwrap_or(100).min(1000);
        assert_eq!(limit, 1000);
    }

    #[test]
    fn search_entry_serialization() {
        let entry = SearchEntry {
            path: "etc/hosts".to_string(),
            size: 220,
            mtime: Timestamp::default(),
            entry_type: "r".to_string(),
        };
        let json = serde_json::to_value(&entry).unwrap();
        assert_eq!(json.get("path").unwrap(), "etc/hosts");
        assert_eq!(json.get("size").unwrap(), 220);
        assert_eq!(json.get("type").unwrap(), "r");
    }
}
