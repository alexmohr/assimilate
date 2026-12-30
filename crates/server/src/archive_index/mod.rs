// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

pub mod codec;
pub mod eviction;
pub mod links;
pub mod tree;

use std::{
    collections::{HashMap, HashSet},
    panic::AssertUnwindSafe,
    time::Duration,
};

use futures_util::FutureExt as _;
use shared::{borg::BorgArgs, types::IndexStatus};
use sqlx::PgPool;
use tokio::io::{AsyncBufReadExt, BufReader};

use crate::{
    RepoLock,
    api::archives::{
        CappedListing, ContentEntry, LOCK_WAIT_SECS, classify_borg_error,
        content_entry_from_borg_json, get_repo_env, read_stderr_tail,
    },
    archive_index::codec::DirEntry,
    background_tasks::BackgroundTaskTracker,
    borg::{Borg, command_line},
    error::ApiError,
};

/// Returns the `archives.id` for the given `(repo_id, archive_name)`, creating the row if absent.
pub(crate) async fn get_or_create_archive_id(
    pool: &PgPool,
    repo_id: i64,
    archive_name: &str,
) -> Result<i64, ApiError> {
    sqlx::query_scalar!(
        "INSERT INTO archives (repo_id, name) VALUES ($1, $2) ON CONFLICT (repo_id, name) DO \
         UPDATE SET name = EXCLUDED.name RETURNING id",
        repo_id,
        archive_name,
    )
    .fetch_one(pool)
    .await
    .map_err(ApiError::Database)
}

/// The id of archive `archive_name` in `repo_id`, or `None` when the server
/// has no row for it.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub(crate) async fn archive_id(
    pool: &PgPool,
    repo_id: i64,
    archive_name: &str,
) -> Result<Option<i64>, ApiError> {
    sqlx::query_scalar!(
        "SELECT id FROM archives WHERE repo_id = $1 AND name = $2",
        repo_id,
        archive_name,
    )
    .fetch_optional(pool)
    .await
    .map_err(ApiError::Database)
}

/// Fails unless the server knows archive `archive_name` of `repo_id`: it has
/// a row in `archives`, or a backup or a sync reported it, which is also what
/// the archive list shows. Checked before a request may have an archive
/// indexed, so a made-up name never gets a row or a borg run.
///
/// # Errors
///
/// Returns [`ApiError::NotFound`] for any other name, or
/// [`ApiError::Database`] if the database query fails.
pub(crate) async fn ensure_known(
    pool: &PgPool,
    repo_id: i64,
    archive_name: &str,
) -> Result<(), ApiError> {
    let known = sqlx::query_scalar!(
        "SELECT EXISTS (SELECT 1 FROM archives WHERE repo_id = $1 AND name = $2) OR EXISTS \
         (SELECT 1 FROM backup_reports WHERE repo_id = $1 AND archive_name = $2) AS \"known!\"",
        repo_id,
        archive_name,
    )
    .fetch_one(pool)
    .await
    .map_err(ApiError::Database)?;
    if known {
        Ok(())
    } else {
        Err(ApiError::NotFound(format!(
            "archive {archive_name} not found"
        )))
    }
}

/// One stored directory blob's entries.
///
/// # Errors
///
/// Returns [`ApiError::Internal`] if the blob cannot be decoded.
pub(crate) fn decode_dir_blob(blob: &[u8]) -> Result<Vec<DirEntry>, ApiError> {
    codec::decode(blob)
        .map_err(|e| ApiError::Internal(format!("corrupt archive directory index: {e}")))
}

/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn get_index_status(
    pool: &PgPool,
    repo_id: i64,
    archive_name: &str,
) -> Result<Option<IndexStatus>, ApiError> {
    let row = sqlx::query_scalar!(
        "SELECT j.status FROM archive_index_jobs j JOIN archives a ON a.id = j.archive_id WHERE \
         a.repo_id = $1 AND a.name = $2",
        repo_id,
        archive_name,
    )
    .fetch_optional(pool)
    .await
    .map_err(ApiError::Database)?;

    row.map(|s: String| {
        s.parse()
            .map_err(|_| ApiError::Internal(format!("invalid index status: {s}")))
    })
    .transpose()
}

/// The archive's index status, read for someone about to use the index.
///
/// Records the access first, so a concurrent eviction either sees it or has
/// already removed the job row - see [`eviction::record_index_access`].
///
/// # Errors
///
/// Returns [`ApiError::Database`] if a database query fails.
pub async fn read_index_status_for_use(
    pool: &PgPool,
    repo_id: i64,
    archive_name: &str,
) -> Result<Option<IndexStatus>, ApiError> {
    eviction::record_index_access(pool, repo_id, archive_name).await?;
    get_index_status(pool, repo_id, archive_name).await
}

/// Rows inserted per statement. Large archives are written in chunks so a single
/// statement never grows big enough to trip slow-statement alerts or timeouts.
const INSERT_CHUNK: usize = 5000;

#[derive(sqlx::FromRow)]
struct ArchivePathRow {
    id: i64,
    path: String,
}

pub(crate) async fn ensure_archive_paths(
    pool: &PgPool,
    repo_id: i64,
    paths: &[String],
) -> Result<HashMap<String, i64>, ApiError> {
    let mut unique_paths = paths.to_vec();
    unique_paths.sort_unstable();
    unique_paths.dedup();

    let mut map = HashMap::with_capacity(unique_paths.len());
    for chunk in unique_paths.chunks(INSERT_CHUNK) {
        sqlx::query!(
            "INSERT INTO archive_paths (repo_id, path) SELECT $1, unnest($2::text[]) ON CONFLICT \
             DO NOTHING",
            repo_id,
            chunk,
        )
        .execute(pool)
        .await
        .map_err(ApiError::Database)?;

        let rows = sqlx::query_as!(
            ArchivePathRow,
            "SELECT id, path FROM archive_paths WHERE repo_id = $1 AND path = ANY($2::text[])",
            repo_id,
            chunk,
        )
        .fetch_all(pool)
        .await
        .map_err(ApiError::Database)?;

        map.extend(rows.into_iter().map(|row| (row.path, row.id)));
    }

    Ok(map)
}

/// Atomically claim the indexing job and spawn a background task if we won the race.
/// Returns the current status after the claim attempt.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn ensure_indexed(
    pool: PgPool,
    encryption_key: [u8; 32],
    repo_id: i64,
    archive_name: String,
    repo_lock: RepoLock,
    background_task_tracker: &BackgroundTaskTracker,
    task_registry: shared::task_registry::TaskRegistry,
) -> Result<IndexStatus, ApiError> {
    let archive_id = get_or_create_archive_id(&pool, repo_id, &archive_name).await?;

    let result = sqlx::query!(
        "INSERT INTO archive_index_jobs (archive_id, status) VALUES ($1, 'pending') ON CONFLICT \
         DO NOTHING",
        archive_id,
    )
    .execute(&pool)
    .await
    .map_err(ApiError::Database)?;

    if result.rows_affected() == 1 {
        // We claimed the job - spawn background indexing.
        let pool_bg = pool.clone();
        let archive_name_bg = archive_name.clone();
        background_task_tracker.spawn_tracked(async move {
            let mut ignore_progress = |_: u64, _: Option<&str>| {};
            let indexing = run_indexing(
                &pool_bg,
                &encryption_key,
                repo_id,
                &archive_name_bg,
                &repo_lock,
                &mut ignore_progress,
                &task_registry,
            );
            supervise_index_job(&pool_bg, archive_id, &archive_name_bg, indexing).await;
        });
        return Ok(IndexStatus::Pending);
    }

    // Another task already claimed it - return current status.
    get_index_status(&pool, repo_id, &archive_name)
        .await
        .map(Option::unwrap_or_default)
}

/// Runs a claimed indexing job and makes sure its row never outlives it in
/// `pending` or `indexing`. `run_indexing` records its own outcome, but if the
/// job panics, or the write of that outcome fails, the row would stay claimed
/// and every later [`ensure_indexed`] would report it as still in progress.
/// Every caller that runs an indexing job goes through here, so a panic also
/// never escapes into the caller (such as an import working through a batch of
/// archives).
pub async fn supervise_index_job<Fut>(pool: &PgPool, archive_id: i64, archive_name: &str, job: Fut)
where
    Fut: Future<Output = Result<(), ApiError>>,
{
    let record_failure = |error: String| async move {
        sqlx::query!(
            "UPDATE archive_index_jobs SET status = 'failed', finished_at = NOW(), error_message \
             = $2 WHERE archive_id = $1 AND status IN ('pending', 'indexing')",
            archive_id,
            error,
        )
        .execute(pool)
        .await
        .map(drop)
    };
    supervise_job(archive_id, archive_name, panic_reason, job, record_failure).await;
}

/// Runs a background job on one archive and, if it returns an error or
/// panics, logs why and hands the reason to `record_failure`, which marks the
/// job's own row failed. A panic never escapes into the caller.
pub(crate) async fn supervise_job<Fut, Record, Recorded>(
    archive_id: i64,
    archive_name: &str,
    describe_panic: fn(&(dyn std::any::Any + Send)) -> String,
    job: Fut,
    record_failure: Record,
) where
    Fut: Future<Output = Result<(), ApiError>>,
    Record: FnOnce(String) -> Recorded,
    Recorded: Future<Output = Result<(), sqlx::Error>>,
{
    let error = match AssertUnwindSafe(job).catch_unwind().await {
        Ok(Ok(())) => return,
        Ok(Err(e)) => e.to_string(),
        Err(payload) => describe_panic(payload.as_ref()),
    };
    tracing::error!(archive_id, archive_name, error = %error, "background archive job failed");
    if let Err(e) = record_failure(error).await {
        tracing::error!(archive_id, error = %e, "failed to record a background archive job's failure");
    }
}

/// Describes a caught panic, keeping its message when it carries one (as
/// `panic!`, `unwrap` and `expect` do), so the job's recorded failure says why.
pub(crate) fn panic_reason(payload: &(dyn std::any::Any + Send)) -> String {
    panic_description("indexing task", payload)
}

/// Describes a caught panic of `task`, as [`panic_reason`] does for indexing.
pub(crate) fn panic_description(task: &str, payload: &(dyn std::any::Any + Send)) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|message| (*message).to_owned())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .map_or_else(
            || format!("{task} panicked"),
            |message| format!("{task} panicked: {message}"),
        )
}

/// Removes the content-index jobs an earlier server process left unfinished,
/// see [`release_interrupted_jobs`].
///
/// Logs how many were removed, or why removing them did not work: the server
/// starts either way.
pub async fn release_interrupted(pool: &PgPool) {
    match release_interrupted_jobs(pool).await {
        Ok(0) => {}
        Ok(released) => tracing::info!(released, "released interrupted archive index jobs"),
        Err(e) => tracing::warn!("failed to release interrupted archive index jobs: {e}"),
    }
}

/// Removes content-index jobs that an earlier server process left `pending`
/// or `indexing`. Indexing only ever runs inside the server process, so at
/// startup nothing can still be working on them, yet their rows would keep
/// [`ensure_indexed`] from claiming the archive again and leave it reading as
/// "indexing" forever. With the row gone, the next browse, sync or backup
/// claims the archive and indexes it from scratch.
///
/// Returns the number of jobs removed.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn release_interrupted_jobs(pool: &PgPool) -> Result<u64, ApiError> {
    sqlx::query!("DELETE FROM archive_index_jobs WHERE status IN ('pending', 'indexing')")
        .execute(pool)
        .await
        .map(|result| result.rows_affected())
        .map_err(ApiError::Database)
}

/// Archive names in this repository whose content index is already complete.
/// A full resync skips these: borg archives are immutable, so a finished
/// index never needs to be rebuilt.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn list_indexed_archive_names(
    pool: &PgPool,
    repo_id: i64,
) -> Result<HashSet<String>, ApiError> {
    let names = sqlx::query_scalar!(
        "SELECT a.name FROM archive_index_jobs j JOIN archives a ON a.id = j.archive_id WHERE \
         a.repo_id = $1 AND j.status = 'done'",
        repo_id,
    )
    .fetch_all(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(names.into_iter().collect())
}

/// Ensure an index job row exists so `run_indexing` can transition it.
/// Returns the archive's id, which [`supervise_index_job`] needs.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn ensure_index_job(
    pool: &PgPool,
    repo_id: i64,
    archive_name: &str,
) -> Result<i64, ApiError> {
    let archive_id = get_or_create_archive_id(pool, repo_id, archive_name).await?;
    sqlx::query!(
        "INSERT INTO archive_index_jobs (archive_id, status) VALUES ($1, 'pending') ON CONFLICT \
         DO NOTHING",
        archive_id,
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?;
    Ok(archive_id)
}

/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn run_indexing<F: FnMut(u64, Option<&str>)>(
    pool: &PgPool,
    encryption_key: &[u8; 32],
    repo_id: i64,
    archive_name: &str,
    repo_lock: &RepoLock,
    on_progress: &mut F,
    task_registry: &shared::task_registry::TaskRegistry,
) -> Result<(), ApiError> {
    let archive_id = get_or_create_archive_id(pool, repo_id, archive_name).await?;
    // Serialise the borg `list` with every other borg operation on this repo so
    // indexing, deletes, syncs and backups never contend for the repository lock.
    let _repo_guard = repo_lock.acquire(repo_id).await;

    run_indexing_impl(
        pool,
        encryption_key,
        repo_id,
        archive_id,
        archive_name,
        on_progress,
        task_registry,
    )
    .await
}

/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn run_indexing_with_lock_held<F: FnMut(u64, Option<&str>)>(
    pool: &PgPool,
    encryption_key: &[u8; 32],
    repo_id: i64,
    archive_name: &str,
    on_progress: &mut F,
    task_registry: &shared::task_registry::TaskRegistry,
) -> Result<(), ApiError> {
    let archive_id = get_or_create_archive_id(pool, repo_id, archive_name).await?;

    run_indexing_impl(
        pool,
        encryption_key,
        repo_id,
        archive_id,
        archive_name,
        on_progress,
        task_registry,
    )
    .await
}

async fn run_indexing_impl<F: FnMut(u64, Option<&str>)>(
    pool: &PgPool,
    encryption_key: &[u8; 32],
    repo_id: i64,
    archive_id: i64,
    archive_name: &str,
    on_progress: &mut F,
    task_registry: &shared::task_registry::TaskRegistry,
) -> Result<(), ApiError> {
    sqlx::query!(
        "UPDATE archive_index_jobs SET status = 'indexing', started_at = NOW() WHERE archive_id = \
         $1",
        archive_id,
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?;

    match index_archive(
        pool,
        encryption_key,
        repo_id,
        archive_id,
        archive_name,
        on_progress,
        task_registry,
    )
    .await
    {
        Ok(file_count) => {
            sqlx::query!(
                "UPDATE archive_index_jobs SET status = 'done', finished_at = NOW(), file_count = \
                 $2 WHERE archive_id = $1",
                archive_id,
                file_count,
            )
            .execute(pool)
            .await
            .map_err(ApiError::Database)?;
            Ok(())
        }
        Err(e) => {
            let msg = e.to_string();
            sqlx::query!(
                "UPDATE archive_index_jobs SET status = 'failed', finished_at = NOW(), \
                 error_message = $2 WHERE archive_id = $1",
                archive_id,
                msg,
            )
            .execute(pool)
            .await
            .map_err(ApiError::Database)?;
            Err(e)
        }
    }
}

/// Runs `borg list --json-lines` for the archive, parsing each output line
/// into a [`ContentEntry`] and reporting progress via `on_progress` every
/// ~300ms.
async fn borg_list_archive_entries<F: FnMut(u64, Option<&str>)>(
    borg_repo: &str,
    env: &std::collections::HashMap<String, String>,
    archive_name: &str,
    on_progress: &mut F,
    task_registry: &shared::task_registry::TaskRegistry,
) -> Result<Vec<ContentEntry>, ApiError> {
    const LINE_READ_TIMEOUT: Duration = Duration::from_secs(30);

    let line = command_line(env);
    let repo_archive = line.archive(borg_repo, archive_name);
    let mut raw: Vec<ContentEntry> = Vec::new();
    let mut last_emit = std::time::Instant::now();
    let listed = read_borg_lines(
        &line.args([
            "list",
            "--json-lines",
            "--lock-wait",
            LOCK_WAIT_SECS,
            &repo_archive,
        ]),
        env,
        task_registry,
        LINE_READ_TIMEOUT,
        |line| {
            let Ok(v) = serde_json::from_str::<serde_json::Value>(line).inspect_err(|e| {
                tracing::trace!(error = %e, "skipping unparseable borg output line");
            }) else {
                return;
            };
            raw.push(content_entry_from_borg_json(&v));
            if last_emit.elapsed() >= std::time::Duration::from_millis(300) {
                let current = raw.last().map(|entry| entry.path.as_str());
                on_progress(u64::try_from(raw.len()).unwrap_or(u64::MAX), current);
                last_emit = std::time::Instant::now();
            }
        },
    )
    .await;
    // The count read so far stands even when borg then exits with an error.
    on_progress(
        u64::try_from(raw.len()).unwrap_or(u64::MAX),
        raw.last().map(|entry| entry.path.as_str()),
    );
    listed?;
    Ok(raw)
}

/// Runs borg with `args` and hands each non-empty line it prints to
/// `on_line`, giving up when borg stays silent for `line_timeout`. Drains
/// stderr concurrently with stdout: borg writes lock-wait notices and
/// warnings to stderr, and if that pipe fills (~64 KiB) while stdout is
/// still being read, borg blocks on the write, stdout stalls, and
/// `child.wait()` deadlocks with the repository lock held.
///
/// # Errors
///
/// Returns an error if borg cannot be started, its output cannot be read in
/// time, or it exits unsuccessfully (classified from its stderr).
pub(crate) async fn read_borg_lines(
    args: &(impl BorgArgs + ?Sized),
    env: &std::collections::HashMap<String, String>,
    task_registry: &shared::task_registry::TaskRegistry,
    line_timeout: Duration,
    mut on_line: impl FnMut(&str),
) -> Result<(), ApiError> {
    let mut child = Borg::new()
        .with_registry(task_registry.clone())
        .spawn(args, env)
        .map_err(ApiError::borg_not_started("failed to spawn borg"))?;
    // Borg::spawn always pipes both; a missing one is a bug in it.
    let missing_pipe = || ApiError::Internal("borg was spawned without piped output".to_owned());
    let stdout = child.take_stdout().ok_or_else(missing_pipe)?;
    let stderr = child.take_stderr().ok_or_else(missing_pipe)?;
    let stderr_task = tokio::spawn(read_stderr_tail(Some(stderr)));

    let mut lines = BufReader::new(stdout).lines();
    while let Some(line) = tokio::time::timeout(line_timeout, lines.next_line())
        .await
        .map_err(|_| ApiError::Internal("timed out reading borg output".to_string()))?
        .map_err(|e| ApiError::Internal(format!("reading borg output: {e}")))?
    {
        if !line.is_empty() {
            on_line(&line);
        }
    }

    let status = tokio::time::timeout(Duration::from_secs(10), child.wait())
        .await
        .map_err(|_| ApiError::Internal("borg wait timed out".to_string()))?
        .map_err(|e| ApiError::Internal(format!("borg wait failed: {e}")))?;
    let stderr = stderr_task.await.unwrap_or_default();
    if !status.success() {
        return Err(classify_borg_error(status.code().unwrap_or(1), &stderr));
    }
    Ok(())
}

/// Directory children grouped by their parent directory path, ready to be
/// encoded into one blob per directory.
struct ExpandedArchiveEntries {
    /// `(directory path, children in listing order)` for every directory that
    /// has at least one child.
    dirs: Vec<(String, Vec<DirEntry>)>,
    /// Number of distinct entries seen, including synthesised ancestors.
    entry_count: i64,
}

/// Splits a normalised path into its parent directory and final segment.
fn split_parent(path: &str) -> (&str, &str) {
    path.rfind('/')
        .map_or(("", path), |i| (&path[..i], &path[i.saturating_add(1)..]))
}

/// Groups the raw `borg list` entries under their parent directories,
/// synthesising any missing ancestor directories along the way (borg only lists
/// the leaf entries actually present in the archive) and sorting each
/// directory's children into listing order.
fn expand_entries_with_ancestors(raw: Vec<ContentEntry>) -> ExpandedArchiveEntries {
    let mut children: HashMap<String, Vec<DirEntry>> = HashMap::new();
    let mut seen: HashSet<String> = HashSet::new();

    let mut add = |path: &str, entry: DirEntry| {
        if !seen.insert(path.to_owned()) {
            return;
        }
        let (parent, name) = split_parent(path);
        children
            .entry(parent.to_owned())
            .or_default()
            .push(DirEntry {
                name: name.to_owned(),
                ..entry
            });
    };

    raw.into_iter()
        .filter(|entry| !entry.path.is_empty())
        .for_each(|entry| {
            // Ensure all ancestor directories are present.
            entry.path.match_indices('/').for_each(|(index, _)| {
                add(
                    entry.path.get(..index).unwrap_or_default(),
                    DirEntry {
                        name: String::new(),
                        entry_type: "d".to_owned(),
                        size: 0,
                        mtime: String::new(),
                        mode: String::new(),
                        link_target: None,
                    },
                );
            });

            add(
                &entry.path,
                DirEntry {
                    name: String::new(),
                    entry_type: entry.entry_type,
                    size: entry.size,
                    mtime: entry.mtime,
                    mode: entry.mode,
                    link_target: entry.link.and_then(|link| link.target),
                },
            );
        });

    let entry_count = i64::try_from(seen.len()).unwrap_or(i64::MAX);
    let dirs = children
        .into_iter()
        .map(|(dir, mut entries)| {
            codec::sort_for_listing(&mut entries);
            (dir, entries)
        })
        .collect();

    ExpandedArchiveEntries { dirs, entry_count }
}

/// Maximum number of entries packed into a single `archive_dirs` row. A
/// directory with more children than this spills into further chunks, so no
/// single row grows unbounded and a limited listing only reads the chunks it
/// needs.
const CHUNK_ENTRIES: usize = 2000;

/// One encoded chunk, ready for insertion.
struct DirChunk {
    dir_path_id: i64,
    chunk_no: i32,
    entries: Vec<u8>,
}

/// Encodes each directory's children into [`CHUNK_ENTRIES`]-sized compressed
/// chunks.
fn encode_dir_chunks(dir_path_id: i64, entries: &[DirEntry]) -> Vec<DirChunk> {
    entries
        .chunks(CHUNK_ENTRIES)
        .enumerate()
        .map(|(index, chunk)| DirChunk {
            dir_path_id,
            chunk_no: i32::try_from(index).unwrap_or(i32::MAX),
            entries: codec::encode(chunk),
        })
        .collect()
}

/// Replaces every stored directory blob for `archive_id`.
///
/// Indexing an archive is a *replace*, not a merge. A re-index is a supported
/// path - a `failed` or interrupted job is picked up again by a later full
/// resync - and simply upserting would leave behind chunk rows that the new pass
/// no longer produces. A directory that previously spanned more chunks than it
/// does now (which happens when [`CHUNK_ENTRIES`] changes between deploys, the
/// same skew [`fetch_dir_entries`] is written to tolerate on the read side)
/// would keep its trailing rows, and a read has no way to tell a stale chunk
/// from a live one: it would append the leftovers to the end of the listing.
/// Clearing the archive's rows first makes that impossible.
///
/// The delete and the inserts are deliberately not wrapped in one transaction:
/// an archive with millions of entries would hold it open for the whole indexing
/// run. It does not need to be atomic, because `run_indexing_impl` holds the job
/// in `indexing` for the duration and the API only serves the stored index for
/// archives whose job reached `done` - anything else falls back to reading the
/// archive live from borg, so a half-written index is never observable.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn replace_archive_dirs(
    pool: &PgPool,
    archive_id: i64,
    dirs: &[(i64, Vec<DirEntry>)],
) -> Result<(), ApiError> {
    sqlx::query!("DELETE FROM archive_dirs WHERE archive_id = $1", archive_id)
        .execute(pool)
        .await
        .map_err(ApiError::Database)?;

    let chunks: Vec<DirChunk> = dirs
        .iter()
        .flat_map(|(dir_path_id, entries)| encode_dir_chunks(*dir_path_id, entries))
        .collect();

    insert_archive_dirs_chunked(pool, archive_id, &chunks).await
}

/// Inserts the encoded directory blobs in chunks rather than one giant
/// statement: archives with millions of files would otherwise build a
/// single query large enough to trip slow-statement alerts and statement
/// timeouts.
async fn insert_archive_dirs_chunked(
    pool: &PgPool,
    archive_id: i64,
    chunks: &[DirChunk],
) -> Result<(), ApiError> {
    for batch in chunks.chunks(INSERT_CHUNK) {
        let dir_path_ids: Vec<i64> = batch.iter().map(|chunk| chunk.dir_path_id).collect();
        let chunk_nos: Vec<i32> = batch.iter().map(|chunk| chunk.chunk_no).collect();
        let entries: Vec<Vec<u8>> = batch.iter().map(|chunk| chunk.entries.clone()).collect();

        sqlx::query!(
            "INSERT INTO archive_dirs (archive_id, dir_path_id, chunk_no, entries) SELECT $1, \
             unnest($2::bigint[]), unnest($3::int[]), unnest($4::bytea[]) ON CONFLICT \
             (archive_id, dir_path_id, chunk_no) DO UPDATE SET entries = EXCLUDED.entries",
            archive_id,
            &dir_path_ids,
            &chunk_nos,
            &entries,
        )
        .execute(pool)
        .await
        .map_err(ApiError::Database)?;
    }
    Ok(())
}

async fn index_archive<F: FnMut(u64, Option<&str>)>(
    pool: &PgPool,
    encryption_key: &[u8; 32],
    repo_id: i64,
    archive_id: i64,
    archive_name: &str,
    on_progress: &mut F,
    task_registry: &shared::task_registry::TaskRegistry,
) -> Result<i64, ApiError> {
    let (borg_repo, env) = get_repo_env(pool, encryption_key, repo_id).await?;
    let raw = borg_list_archive_entries(&borg_repo, &env, archive_name, on_progress, task_registry)
        .await?;

    let ExpandedArchiveEntries { dirs, entry_count } = expand_entries_with_ancestors(raw);

    // Only directory paths need an id: a file's name lives inside its parent's blob.
    let dir_paths: Vec<String> = dirs.iter().map(|(dir, _)| dir.clone()).collect();
    let path_id_map = ensure_archive_paths(pool, repo_id, &dir_paths).await?;

    let resolved: Vec<(i64, Vec<DirEntry>)> = dirs
        .into_iter()
        .map(|(dir, entries)| {
            path_id_map
                .get(&dir)
                .copied()
                .ok_or_else(|| ApiError::Internal(format!("missing archive path id for {dir}")))
                .map(|dir_path_id| (dir_path_id, entries))
        })
        .collect::<Result<_, _>>()?;

    replace_archive_dirs(pool, archive_id, &resolved).await?;

    Ok(entry_count)
}

/// Fetches the stored chunks for one directory in listing order, stopping as
/// soon as `limit` entries have been collected.
///
/// Chunks are read in batches sized from [`CHUNK_ENTRIES`], so the common case
/// of a directory that fits in one chunk costs exactly one round trip. The loop
/// keeps going if a batch turns out to hold fewer entries than expected, which
/// keeps the read correct for rows written when [`CHUNK_ENTRIES`] had a
/// different value.
async fn fetch_dir_entries(
    pool: &PgPool,
    archive_id: i64,
    dir_path_id: i64,
    limit: usize,
) -> Result<Vec<DirEntry>, ApiError> {
    let mut entries: Vec<DirEntry> = Vec::new();
    let mut offset: i64 = 0;

    while entries.len() < limit {
        let remaining = limit.saturating_sub(entries.len());
        let wanted = remaining.div_ceil(CHUNK_ENTRIES).max(1);
        let batch = i64::try_from(wanted).unwrap_or(i64::MAX);

        let blobs = sqlx::query_scalar!(
            "SELECT entries FROM archive_dirs WHERE archive_id = $1 AND dir_path_id = $2 ORDER BY \
             chunk_no OFFSET $3 LIMIT $4",
            archive_id,
            dir_path_id,
            offset,
            batch,
        )
        .fetch_all(pool)
        .await
        .map_err(ApiError::Database)?;

        let fetched = i64::try_from(blobs.len()).unwrap_or(i64::MAX);

        entries.extend(
            blobs
                .iter()
                .map(|blob| decode_dir_blob(blob))
                .collect::<Result<Vec<_>, _>>()?
                .into_iter()
                .flatten(),
        );

        if fetched < batch {
            break;
        }
        offset = offset.saturating_add(fetched);
    }

    entries.truncate(limit);
    Ok(entries)
}

/// The first `limit` entries of the directory `parent_path`.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails, or
/// [`ApiError::Internal`] if a stored directory blob cannot be decoded.
pub async fn query_dir(
    pool: &PgPool,
    repo_id: i64,
    archive_name: &str,
    parent_path: &str,
    limit: i64,
) -> Result<Vec<ContentEntry>, ApiError> {
    let limit = usize::try_from(limit).unwrap_or(0);
    query_dir_page(pool, repo_id, archive_name, parent_path, 0, limit)
        .await
        .map(|page| page.entries)
}

/// The entries of the directory `parent_path` after its first `offset`, at
/// most `limit` of them, and whether it holds more after those. The index
/// stores a directory in listing order, so pages neither overlap nor skip an
/// entry.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails, or
/// [`ApiError::Internal`] if a stored directory blob cannot be decoded.
pub(crate) async fn query_dir_page(
    pool: &PgPool,
    repo_id: i64,
    archive_name: &str,
    parent_path: &str,
    offset: usize,
    limit: usize,
) -> Result<CappedListing<ContentEntry>, ApiError> {
    let nothing = || CappedListing {
        entries: Vec::new(),
        truncated: false,
    };
    let Some(archive_id) = archive_id(pool, repo_id, archive_name).await? else {
        return Ok(nothing());
    };

    let dir_path_id = sqlx::query_scalar!(
        "SELECT id FROM archive_paths WHERE repo_id = $1 AND path = $2",
        repo_id,
        parent_path,
    )
    .fetch_optional(pool)
    .await
    .map_err(ApiError::Database)?;

    let Some(dir_path_id) = dir_path_id else {
        return Ok(nothing());
    };

    let page_end = offset.saturating_add(limit);
    // One past the page's end says whether there is anything after it.
    let entries =
        fetch_dir_entries(pool, archive_id, dir_path_id, page_end.saturating_add(1)).await?;
    let truncated = entries.len() > page_end;

    let mut entries: Vec<ContentEntry> = entries
        .into_iter()
        .skip(offset)
        .take(limit)
        .map(|entry| ContentEntry {
            link: links::link_of(&entry.entry_type, entry.link_target),
            path: if parent_path.is_empty() {
                entry.name
            } else {
                format!("{parent_path}/{}", entry.name)
            },
            entry_type: entry.entry_type,
            size: entry.size,
            mtime: entry.mtime,
            mode: entry.mode,
        })
        .collect();
    links::resolve_links(pool, repo_id, archive_id, &mut entries).await?;
    Ok(CappedListing { entries, truncated })
}

/// The entry named `name` in the directory `parent_path`, in each of
/// `archive_names` (of `repo_id`) whose index holds it. An archive missing
/// from the result has no such entry, or its index is not there to say.
///
/// One query streams the directory's chunks of every archive, so the cost
/// is one round trip however many archives there are, and only the match is
/// kept from each decoded chunk.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if a query fails, or
/// [`ApiError::Internal`] if a stored directory blob cannot be decoded.
pub async fn find_entries(
    pool: &PgPool,
    repo_id: i64,
    archive_names: &[String],
    parent_path: &str,
    name: &str,
) -> Result<HashMap<String, DirEntry>, ApiError> {
    use futures_util::TryStreamExt as _;

    let dir_path_id = sqlx::query_scalar!(
        "SELECT id FROM archive_paths WHERE repo_id = $1 AND path = $2",
        repo_id,
        parent_path,
    )
    .fetch_optional(pool)
    .await
    .map_err(ApiError::Database)?;
    let Some(dir_path_id) = dir_path_id else {
        return Ok(HashMap::new());
    };

    let mut rows = sqlx::query!(
        "SELECT a.name, d.entries FROM archive_dirs d JOIN archives a ON a.id = d.archive_id \
         WHERE a.repo_id = $1 AND a.name = ANY($2) AND d.dir_path_id = $3 ORDER BY a.name, \
         d.chunk_no",
        repo_id,
        archive_names,
        dir_path_id,
    )
    .fetch(pool);

    let mut found = HashMap::new();
    while let Some(row) = rows.try_next().await.map_err(ApiError::Database)? {
        if found.contains_key(&row.name) {
            continue;
        }
        let entry = decode_dir_blob(&row.entries)?
            .into_iter()
            .find(|entry| entry.name == name);
        if let Some(entry) = entry {
            found.insert(row.name, entry);
        }
    }
    Ok(found)
}

/// The index status of each of `archive_names` that has an index job.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails, or
/// [`ApiError::Internal`] for a status the database should not hold.
pub async fn index_statuses(
    pool: &PgPool,
    repo_id: i64,
    archive_names: &[String],
) -> Result<HashMap<String, IndexStatus>, ApiError> {
    sqlx::query!(
        "SELECT a.name, j.status FROM archive_index_jobs j JOIN archives a ON a.id = j.archive_id \
         WHERE a.repo_id = $1 AND a.name = ANY($2)",
        repo_id,
        archive_names,
    )
    .fetch_all(pool)
    .await
    .map_err(ApiError::Database)?
    .into_iter()
    .map(|row| {
        row.status
            .parse()
            .map(|status| (row.name, status))
            .map_err(|_| ApiError::Internal(format!("invalid index status: {}", row.status)))
    })
    .collect()
}

#[cfg(test)]
mod tests {
    use shared::types::IndexStatus;

    use super::*;

    fn content_entry(path: &str, entry_type: &str) -> ContentEntry {
        ContentEntry {
            entry_type: entry_type.to_owned(),
            path: path.to_owned(),
            size: 10,
            mtime: "2026-06-05T12:00:00.000000".to_owned(),
            mode: "-rw-r--r--".to_owned(),
            link: None,
        }
    }

    fn dir_names(expanded: &ExpandedArchiveEntries, dir: &str) -> Vec<String> {
        expanded
            .dirs
            .iter()
            .find(|(path, _)| path == dir)
            .map(|(_, entries)| entries.iter().map(|e| e.name.clone()).collect())
            .unwrap_or_default()
    }

    /// The entry stored for `name` inside `dir`, so a test can assert on the
    /// metadata that was kept and not just on which paths survived.
    fn dir_entry_named(expanded: &ExpandedArchiveEntries, dir: &str, name: &str) -> DirEntry {
        expanded
            .dirs
            .iter()
            .find(|(path, _)| path == dir)
            .and_then(|(_, entries)| entries.iter().find(|entry| entry.name == name))
            .cloned()
            .unwrap()
    }

    #[test]
    fn index_status_parses_known_values() {
        assert_eq!("indexing".parse(), Ok(IndexStatus::Indexing));
        assert_eq!("done".parse(), Ok(IndexStatus::Done));
        assert_eq!("failed".parse(), Ok(IndexStatus::Failed));
    }

    #[test]
    fn index_status_returns_error_for_unknown_values() {
        assert!("".parse::<IndexStatus>().is_err());
        assert!("bogus".parse::<IndexStatus>().is_err());
    }

    #[test]
    fn parent_path_for_root_file() {
        assert_eq!(split_parent("README.md"), ("", "README.md"));
    }

    #[test]
    fn parent_path_for_nested_file() {
        assert_eq!(
            split_parent("home/user/docs/file.txt"),
            ("home/user/docs", "file.txt")
        );
    }

    #[test]
    fn ancestor_synthesis_produces_all_dirs() {
        // A single deep file should produce 3 synthetic directory entries.
        let expanded = expand_entries_with_ancestors(vec![content_entry("a/b/c/file.txt", "-")]);

        let mut dirs: Vec<&str> = expanded.dirs.iter().map(|(dir, _)| dir.as_str()).collect();
        dirs.sort_unstable();

        assert_eq!(dirs, ["", "a", "a/b", "a/b/c"]);
        assert_eq!(dir_names(&expanded, ""), ["a"]);
        assert_eq!(dir_names(&expanded, "a"), ["b"]);
        assert_eq!(dir_names(&expanded, "a/b"), ["c"]);
        assert_eq!(dir_names(&expanded, "a/b/c"), ["file.txt"]);
        assert_eq!(expanded.entry_count, 4);
    }

    #[test]
    fn empty_path_skipped() {
        // The archive root "." normalises to "" and must not produce a DB row.
        let expanded = expand_entries_with_ancestors(vec![content_entry("", "d")]);

        assert_eq!(expanded.dirs.len(), 0);
        assert_eq!(expanded.entry_count, 0);
    }

    #[test]
    fn duplicate_paths_are_indexed_once() {
        let expanded = expand_entries_with_ancestors(vec![
            content_entry("dir/file.txt", "-"),
            content_entry("dir/file.txt", "-"),
        ]);

        assert_eq!(dir_names(&expanded, "dir"), ["file.txt"]);
        assert_eq!(expanded.entry_count, 2);
    }

    #[test]
    fn borg_listing_a_directory_before_its_contents_keeps_the_real_metadata() {
        // The normal ordering: borg lists "a" itself, then what is inside it, so the
        // placeholder synthesised while expanding "a/f" loses to the entry already
        // recorded and the directory keeps borg's own metadata.
        let expanded =
            expand_entries_with_ancestors(vec![content_entry("a", "d"), content_entry("a/f", "-")]);

        let stored = dir_entry_named(&expanded, "", "a");
        assert_eq!(stored.mtime, "2026-06-05T12:00:00.000000");
        assert_eq!(stored.mode, "-rw-r--r--");
        assert_eq!(stored.size, 10);
        assert_eq!(expanded.entry_count, 2);
    }

    #[test]
    fn a_synthesised_ancestor_wins_when_it_is_recorded_first() {
        // The reverse ordering: "a" is synthesised as a placeholder while expanding
        // "a/f", so borg's own later entry for "a" is dropped entirely - metadata
        // included - because `add` keeps the first write for a path. Such a directory
        // lists with a blank mtime/mode instead of borg's values.
        //
        // This precedence predates the per-directory blob layout: the old code had the
        // same `seen` short-circuit, and its insert used ON CONFLICT DO NOTHING. It is
        // pinned here rather than changed.
        let expanded =
            expand_entries_with_ancestors(vec![content_entry("a/f", "-"), content_entry("a", "d")]);

        let stored = dir_entry_named(&expanded, "", "a");
        assert_eq!(stored.entry_type, "d");
        assert_eq!(stored.mtime, "");
        assert_eq!(stored.mode, "");
        assert_eq!(stored.size, 0);

        // Either way the path is recorded exactly once.
        assert_eq!(dir_names(&expanded, ""), ["a"]);
        assert_eq!(expanded.entry_count, 2);
    }

    #[test]
    fn children_are_sorted_directories_first_then_by_name() {
        let expanded = expand_entries_with_ancestors(vec![
            content_entry("top/zebra.txt", "-"),
            content_entry("top/alpha.txt", "-"),
            content_entry("top/sub/nested.txt", "-"),
        ]);

        assert_eq!(
            dir_names(&expanded, "top"),
            ["sub", "alpha.txt", "zebra.txt"]
        );
    }

    #[test]
    fn a_links_target_is_kept_in_its_directory_entry() {
        let mut current = content_entry("srv/app/current", "l");
        current.link = links::link_of("l", Some("releases/1".to_owned()));

        let expanded = expand_entries_with_ancestors(vec![current]);

        assert_eq!(
            dir_entry_named(&expanded, "srv/app", "current").link_target,
            Some("releases/1".to_owned())
        );
    }

    #[test]
    fn entries_are_split_into_bounded_chunks() {
        let entries: Vec<DirEntry> = (0..CHUNK_ENTRIES.saturating_mul(2).saturating_add(1))
            .map(|i| DirEntry {
                name: format!("file_{i}"),
                entry_type: "-".to_owned(),
                size: 0,
                mtime: String::new(),
                mode: String::new(),
                link_target: None,
            })
            .collect();

        let chunks = encode_dir_chunks(7, &entries);

        assert_eq!(chunks.len(), 3);
        assert_eq!(
            chunks.iter().map(|c| c.chunk_no).collect::<Vec<_>>(),
            [0, 1, 2]
        );
        assert!(chunks.iter().all(|c| c.dir_path_id == 7));
        assert_eq!(
            chunks
                .iter()
                .map(|c| codec::decode(&c.entries).unwrap().len())
                .sum::<usize>(),
            entries.len()
        );
    }

    #[test]
    fn a_directory_that_fits_produces_one_chunk() {
        let entries = vec![DirEntry {
            name: "only".to_owned(),
            entry_type: "-".to_owned(),
            size: 1,
            mtime: String::new(),
            mode: String::new(),
            link_target: None,
        }];

        assert_eq!(encode_dir_chunks(1, &entries).len(), 1);
    }

    #[test]
    fn a_panic_reason_keeps_the_panic_message_when_there_is_one() {
        assert_eq!(
            panic_reason(&"index out of bounds"),
            "indexing task panicked: index out of bounds"
        );
        assert_eq!(
            panic_reason(&String::from("called `Option::unwrap()` on a `None` value")),
            "indexing task panicked: called `Option::unwrap()` on a `None` value"
        );
        assert_eq!(panic_reason(&42u8), "indexing task panicked");
    }

    /// Seeds a repo, an archive and its claimed index job, returning the archive id.
    async fn claimed_job(pool: &PgPool, status: &str, error_message: Option<&str>) -> i64 {
        let repo = crate::db::insert_repo(
            pool,
            &crate::db::InsertRepoParams {
                name: "index-repo",
                repo_path: "/backups/index",
                ssh_user: "backup",
                ssh_host: "storage.local",
                ssh_port: 22,
                passphrase_encrypted: b"encrypted_data",
                compression: "lz4",
                encryption: "repokey",
                owner_id: None,
                sync_schedule: None,
            },
        )
        .await
        .unwrap();
        let archive_id = get_or_create_archive_id(pool, repo.id, "daily-1")
            .await
            .unwrap();
        sqlx::query!(
            "INSERT INTO archive_index_jobs (archive_id, status, error_message) VALUES ($1, $2, \
             $3)",
            archive_id,
            status,
            error_message,
        )
        .execute(pool)
        .await
        .unwrap();
        archive_id
    }

    async fn job_outcome(pool: &PgPool, archive_id: i64) -> (String, Option<String>) {
        let row = sqlx::query!(
            "SELECT status, error_message FROM archive_index_jobs WHERE archive_id = $1",
            archive_id,
        )
        .fetch_one(pool)
        .await
        .unwrap();
        (row.status, row.error_message)
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_panicked_indexing_job_is_marked_failed(pool: PgPool) {
        let archive_id = claimed_job(&pool, "indexing", None).await;

        supervise_index_job(&pool, archive_id, "daily-1", async {
            panic!("borg output broke the parser")
        })
        .await;

        assert_eq!(
            job_outcome(&pool, archive_id).await,
            (
                "failed".to_owned(),
                Some("indexing task panicked: borg output broke the parser".to_owned())
            )
        );
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_failed_job_whose_outcome_was_not_recorded_is_marked_failed(pool: PgPool) {
        let archive_id = claimed_job(&pool, "pending", None).await;

        supervise_index_job(&pool, archive_id, "daily-1", async {
            Err(ApiError::Internal("database went away".to_owned()))
        })
        .await;

        let (status, error_message) = job_outcome(&pool, archive_id).await;
        assert_eq!(status, "failed");
        assert!(
            error_message.is_some_and(|message| message.contains("database went away")),
            "the failure reason must be kept for the UI"
        );
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_starting_server_logs_what_it_released(pool: PgPool) {
        let released = async || {
            let ((), logs) =
                crate::test_support::formatted_logs_while(release_interrupted(&pool)).await;
            logs
        };
        claimed_job(&pool, "indexing", None).await;
        let logs = released().await;
        assert!(
            logs.contains("released interrupted archive index jobs"),
            "{logs}"
        );
        assert!(!released().await.contains("archive index jobs"));

        pool.close().await;
        let logs = released().await;
        assert!(
            logs.contains("failed to release interrupted archive index jobs"),
            "{logs}"
        );
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_recorded_job_outcome_is_left_untouched(pool: PgPool) {
        let archive_id = claimed_job(&pool, "failed", Some("borg: repository locked")).await;

        supervise_index_job(&pool, archive_id, "daily-1", async {
            Err(ApiError::Internal("repository locked".to_owned()))
        })
        .await;

        assert_eq!(
            job_outcome(&pool, archive_id).await,
            (
                "failed".to_owned(),
                Some("borg: repository locked".to_owned())
            )
        );
    }
}
