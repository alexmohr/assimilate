// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use std::{
    collections::{HashMap, HashSet},
    path::Path,
    time::Duration,
};

use axum::{
    Json,
    body::{Body, Bytes},
    extract::{Path as AxumPath, Query, State},
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use futures_util::{StreamExt as _, TryStreamExt as _, stream::BoxStream};
use lz4_flex::frame::FrameEncoder;
use serde::{Deserialize, Serialize};
use shared::{
    audit::AuditEvent,
    borg::{Borg1Feature, CommandLine, GracefulChild, WrittenArgs, item_metadata},
    responses::{
        ArchiveEntryResponse, ArchiveIndexStatusResponse, ArchiveInfoResponse,
        DeleteArchiveResponse as SharedDeleteArchiveResponse,
    },
    time::Timestamp,
    types::{IndexStatus, SystemEventType},
};
use sqlx::PgPool;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, BufReader, DuplexStream},
    process::{ChildStderr, ChildStdout},
    sync::oneshot,
    task::JoinHandle,
};
use tokio_util::io::{ReaderStream, SyncIoBridge};

use super::{
    audit_trail::{self, Actor, AuditTarget, ClientIp},
    auth::{AuthUser, require_admin},
    helpers::{ListingLimit, ListingOffset},
    permissions::{administers_every_repo, check_repo_permission},
};
use crate::{
    AppState,
    borg::{Borg, command_line},
    borg_2,
    borg_failure::{self, BorgFailure},
    db,
    error::ApiError,
    maintenance::deletion,
};

/// Number of seconds to wait for a lock before timing out.
pub const LOCK_WAIT_SECS: &str = "60";

/// # Errors
///
/// Returns [`ApiError::BadRequest`] if the request is invalid.
pub fn validate_path(path: &str) -> Result<(), ApiError> {
    if path.is_empty() {
        return Err(ApiError::BadRequest("path must not be empty".to_string()));
    }
    if path.starts_with('-') {
        return Err(ApiError::BadRequest(
            "paths must not start with '-'".to_string(),
        ));
    }
    if path.starts_with('/') {
        return Err(ApiError::BadRequest(
            "absolute paths not allowed".to_string(),
        ));
    }
    if path.contains('\0') {
        return Err(ApiError::BadRequest(
            "null bytes not allowed in path".to_string(),
        ));
    }
    // Borg on Windows may take a backslash for a separator too.
    let leaves_the_archive = std::path::Path::new(&path.replace('\\', "/"))
        .components()
        .any(|c| {
            matches!(
                c,
                std::path::Component::ParentDir | std::path::Component::RootDir
            )
        });
    if leaves_the_archive {
        return Err(ApiError::BadRequest(
            "path traversal not allowed".to_string(),
        ));
    }
    Ok(())
}

/// Like [`validate_path`], also rejecting a path that names a directory.
///
/// # Errors
///
/// Returns [`ApiError::BadRequest`] if the path is invalid or ends in `/`.
pub(crate) fn validate_extract_path(path: &str) -> Result<(), ApiError> {
    validate_path(path)?;
    if path.ends_with('/') {
        return Err(ApiError::BadRequest(
            "cannot extract directories".to_string(),
        ));
    }
    Ok(())
}

/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn get_repo_env(
    pool: &PgPool,
    encryption_key: &[u8; 32],
    repo_id: i64,
) -> Result<(String, HashMap<String, String>), ApiError> {
    let (borg_repo, mut env) = repo_env(pool, encryption_key, repo_id).await?;
    let certificate = crate::repo_certificates::authorize(pool, encryption_key, repo_id, &mut env);
    // Boxed: signing makes every future that builds an environment large.
    Box::pin(certificate).await?;
    Ok((borg_repo, env))
}

/// [`get_repo_env`] without the certificate its login may need.
async fn repo_env(
    pool: &PgPool,
    encryption_key: &[u8; 32],
    repo_id: i64,
) -> Result<(String, HashMap<String, String>), ApiError> {
    let repo = db::get_repo_with_passphrase(pool, repo_id).await?;

    let passphrase =
        shared::crypto::decrypt_passphrase(&repo.passphrase_encrypted, encryption_key)?;

    let version = repo.encryption.borg_version();
    let ssh_port = u16::try_from(repo.ssh_port).unwrap_or(22);
    let borg_repo = version.repo_url(&repo.ssh_user, &repo.ssh_host, ssh_port, &repo.repo_path);

    let mut env = super::helpers::borg_env_for_repo(
        &passphrase,
        repo_id,
        &repo.ssh_host,
        ssh_port,
        repo.ssh_host_key.as_deref(),
        repo.provider,
    )
    .await?;
    super::helpers::add_repo_version(&mut env, version, repo.provider, &borg_repo, ssh_port);

    if repo.relocation_pending {
        env.insert(
            "BORG_RELOCATED_REPO_ACCESS_IS_OK".to_string(),
            "yes".to_string(),
        );
    }

    Ok((borg_repo, env))
}

/// Like [`get_repo_env`], but for an operation that deletes: on an append-only
/// repository the server connects with its maintenance key and without the SSH
/// agent, whose key the host restricts to `borg serve --append-only` and so
/// would only pretend to delete. Any other repository is reached the usual way.
///
/// # Errors
///
/// Returns an error if the repository or its credentials cannot be read, or if
/// the maintenance key cannot be used.
pub async fn get_repo_env_privileged(
    pool: &PgPool,
    encryption_key: &[u8; 32],
    repo_id: i64,
) -> Result<(String, HashMap<String, String>), ApiError> {
    if !db::append_only::is_repo_append_only(pool, repo_id).await? {
        return get_repo_env(pool, encryption_key, repo_id).await;
    }
    let (borg_repo, mut env) = repo_env(pool, encryption_key, repo_id).await?;

    crate::ssh::keys::ensure_maintenance_key()
        .await
        .map_err(|e| ApiError::Internal(format!("the maintenance key is not usable: {e}")))?;
    // Only the maintenance key may be offered; the agent also holds the
    // restricted key. The child inherits the server's own SSH_AUTH_SOCK, so
    // the variable is blanked rather than left out, and ssh is told not to
    // use an agent at all.
    env.insert("SSH_AUTH_SOCK".to_owned(), String::new());
    let rsh = env.remove("BORG_RSH").unwrap_or_else(shared::ssh::borg_rsh);
    env.insert(
        "BORG_RSH".to_owned(),
        maintenance_rsh(&rsh, &crate::ssh::keys::maintenance_key_path()),
    );
    Ok((borg_repo, env))
}

/// `rsh` with the maintenance key as its only identity and no SSH agent.
fn maintenance_rsh(rsh: &str, key_path: &std::path::Path) -> String {
    format!(
        "{rsh} -o IdentityAgent=none -o IdentitiesOnly=yes -i {}",
        crate::ssh::shell_escape(&key_path.to_string_lossy())
    )
}

/// Classify a borg exit code and stderr into an [`ApiError`]. A known cause
/// becomes an error whose response never repeats `stderr`.
#[must_use]
pub fn classify_borg_error(exit_code: i32, stderr: &str) -> ApiError {
    let locked = || {
        (exit_code == 1 && stderr.to_lowercase().contains("lock")).then_some(BorgFailure::Locked)
    };
    BorgFailure::from_stderr(stderr)
        .or_else(locked)
        .map_or_else(
            || ApiError::Internal(format!("borg command failed (exit {exit_code}): {stderr}")),
            |cause| cause.into_error(stderr),
        )
}

/// Fails with a [`classify_borg_error`]-derived [`ApiError`] if `output`'s exit status
/// wasn't successful; otherwise returns its stdout.
///
/// # Errors
///
/// Returns the [`ApiError`] classified from `output`'s exit code and stderr if it failed.
pub fn ensure_borg_success(output: std::process::Output) -> Result<Vec<u8>, ApiError> {
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let code = output.status.code().unwrap_or(1);
        return Err(classify_borg_error(code, &stderr));
    }
    Ok(output.stdout)
}

/// How much of borg's stderr a failed download keeps for its error message. borg prints a
/// warning per unreadable file, so only the tail - where the fatal error lands - is kept.
const EXPORT_STDERR_TAIL_BYTES: usize = 64 * 1024;
/// How long a download waits for borg to exit once borg has closed its stdout.
const EXPORT_EXIT_WAIT: Duration = Duration::from_secs(30);
/// How long a failed download waits for the rest of borg's stderr after borg exited.
const EXPORT_STDERR_WAIT: Duration = Duration::from_secs(5);
/// How long a file download waits for borg's outcome once borg has closed its stdout:
/// borg's exit plus the rest of its stderr if it failed.
const EXTRACT_OUTCOME_WAIT: Duration = EXPORT_EXIT_WAIT.saturating_add(EXPORT_STDERR_WAIT);
/// Output a download holds back before it sends anything, so that a borg failure early
/// in the download is still reported as an error response.
const EXPORT_HOLD_BACK_BYTES: usize = 64 * 1024;

/// A running borg command whose output hasn't been handed to the client yet.
///
/// The chunks end with an error item when borg fails, so a failure is never mistaken for
/// a complete download. Turn it into a response body with [`BorgDownload::into_body`].
pub(crate) struct BorgDownload {
    chunks: BoxStream<'static, Result<Bytes, ApiError>>,
}

impl BorgDownload {
    /// Waits for the first [`EXPORT_HOLD_BACK_BYTES`] of output (or its end) and returns the
    /// body that streams them followed by the rest.
    ///
    /// Holding that output back means a borg failure before that point (wrong passphrase,
    /// lock timeout, missing archive or path) arrives here and becomes an error response
    /// rather than a `200 OK` with an empty or truncated body. A failure after streaming
    /// began ends the body with an error, which aborts the transfer instead of closing it
    /// cleanly.
    ///
    /// # Errors
    ///
    /// Returns the [`classify_borg_error`]-derived error if borg failed before the held-back
    /// output was complete, or [`ApiError::Internal`] if the download pipeline itself broke.
    pub(crate) async fn into_body(mut self) -> Result<Body, ApiError> {
        let mut held_back = Vec::new();
        while held_back.len() < EXPORT_HOLD_BACK_BYTES {
            let Some(chunk) = self.chunks.next().await else {
                return Ok(Body::from(held_back));
            };
            held_back.extend_from_slice(&chunk?);
        }
        let held_back = futures_util::stream::once(std::future::ready(Ok(Bytes::from(held_back))));
        // The response has started, so the log is the only place left to say why it broke off.
        let rest = self
            .chunks
            .inspect_err(|e| tracing::warn!(error = %e, "download broke off"));
        Ok(Body::from_stream(held_back.chain(rest)))
    }

    /// Reads the whole output into memory, unless it grows past `limit`
    /// bytes: then `None`, and borg is stopped. For small files only, so a
    /// hostile archive cannot make the server buffer an arbitrary amount.
    ///
    /// # Errors
    ///
    /// Returns the [`classify_borg_error`]-derived error if borg failed, or
    /// [`ApiError::Internal`] if reading its output broke.
    pub(crate) async fn read_capped(mut self, limit: usize) -> Result<Option<Vec<u8>>, ApiError> {
        let mut contents = Vec::new();
        while let Some(chunk) = self.chunks.next().await {
            let chunk = chunk?;
            if contents.len().saturating_add(chunk.len()) > limit {
                return Ok(None);
            }
            contents.extend_from_slice(&chunk);
        }
        Ok(Some(contents))
    }
}

/// Spawns `borg export-tar` for `repo_archive` (optionally limited to `positional` paths)
/// and returns its tar.lz4 output as a [`BorgDownload`].
///
/// Pipes borg's stdout through the lz4 encoder as it arrives, rather than buffering the
/// whole tar in memory first. Aborting the download (browser cancel, client disconnect)
/// drops the duplex reader returned as part of the stream, which makes writes into the
/// paired writer fail, so the copy running in the background returns early and the spawned
/// child is dropped (SIGTERM, escalating to SIGKILL + break-lock) instead of running to
/// completion regardless of the client.
///
/// The lz4 frame is only finished once borg has exited successfully. If borg fails, the
/// frame is left unterminated and the stream ends with the classified borg error.
///
/// The encode-and-wait task itself is registered with `task_registry` (the same registry
/// `borg` was given via `Borg::with_registry`), not just the `GracefulChild` reaper it may
/// spawn - so shutdown joins the whole pipeline instead of aborting a copy that's still
/// draining borg's output.
///
/// # Errors
///
/// Returns [`ApiError::Internal`] if borg fails to spawn or its stdout can't be captured.
pub(crate) fn stream_export_tar_lz4(
    borg: &Borg,
    repo_archive: &str,
    positional: &[String],
    env: &HashMap<String, String>,
    task_registry: &shared::task_registry::TaskRegistry,
) -> Result<BorgDownload, ApiError> {
    let args = Borg::args_with_positional(
        &[
            "export-tar",
            "--lock-wait",
            LOCK_WAIT_SECS,
            repo_archive,
            "-",
        ],
        positional,
    );

    let mut child = borg
        .spawn(&command_line(env).args(args), env)
        .map_err(ApiError::borg_not_started("failed to spawn borg"))?;

    let borg_stdout = child
        .take_stdout()
        .ok_or_else(|| ApiError::Internal("failed to capture borg stdout".to_string()))?;
    let borg_stderr = child.take_stderr();

    let (reader, writer) = tokio::io::duplex(64 * 1024);
    let (outcome_tx, outcome_rx) = oneshot::channel();

    let handle = tokio::spawn(async move {
        let outcome = pump_export(child, borg_stdout, writer, borg_stderr).await;
        if let Err(ref e) = outcome {
            tracing::warn!(error = %e, "archive export failed");
        }
        // The receiver is gone when the client already disconnected; nobody is left to tell.
        let _ = outcome_tx.send(outcome);
    });
    task_registry.register(handle);

    // Only a failure adds an item after the output. A pump that ended without reporting
    // (it panicked) counts as a failure too.
    let outcome = futures_util::stream::once(outcome_rx).filter_map(|outcome| {
        let outcome = outcome.unwrap_or_else(|e| Err(export_error("export task ended", e)));
        std::future::ready(outcome.err().map(Err))
    });
    let chunks = ReaderStream::new(reader)
        .map(|chunk| chunk.map_err(|e| export_error("reading archive export failed", e)))
        .chain(outcome)
        .boxed();

    Ok(BorgDownload { chunks })
}

fn export_error(context: &str, error: impl std::fmt::Display) -> ApiError {
    ApiError::Internal(format!("{context}: {error}"))
}

/// Compresses borg's stdout into `writer` while draining borg's stderr, and reports
/// whether the export succeeded. `writer` is always dropped before this returns, so the
/// reader sees the end of the output before the outcome.
async fn pump_export(
    child: GracefulChild,
    borg_stdout: ChildStdout,
    writer: DuplexStream,
    borg_stderr: Option<ChildStderr>,
) -> Result<(), ApiError> {
    let mut stderr_tail = tokio::spawn(read_stderr_tail(borg_stderr));
    let outcome = compress_until_exit(child, borg_stdout, writer, &mut stderr_tail).await;
    stderr_tail.abort();
    outcome
}

/// Compresses borg's stdout into `writer`, then finishes the lz4 frame only if borg
/// exited successfully. Otherwise returns the classified borg error.
async fn compress_until_exit(
    mut child: GracefulChild,
    borg_stdout: ChildStdout,
    writer: DuplexStream,
    stderr_tail: &mut JoinHandle<String>,
) -> Result<(), ApiError> {
    let encoder = tokio::task::spawn_blocking(move || {
        let mut stdout = SyncIoBridge::new(borg_stdout);
        let held_back =
            std::io::BufWriter::with_capacity(EXPORT_HOLD_BACK_BYTES, SyncIoBridge::new(writer));
        let mut encoder = FrameEncoder::new(held_back);
        std::io::copy(&mut stdout, &mut encoder).map(|_| encoder)
    })
    .await
    .unwrap_or_else(|e| Err(std::io::Error::other(e)))
    .map_err(|e| export_error("archive export stopped before borg finished", e))?;

    let status = tokio::time::timeout(EXPORT_EXIT_WAIT, child.wait())
        .await
        .unwrap_or_else(|_| Err(std::io::ErrorKind::TimedOut.into()))
        .map_err(|e| export_error("waiting for borg export-tar to exit failed", e))?;

    if !status.success() {
        // Discard the held-back output unflushed and leave the lz4 frame unterminated, so
        // the partial output can't pass as complete.
        drop(encoder.into_inner().into_parts());
        return Err(borg_failure(status, stderr_tail).await);
    }

    tokio::task::spawn_blocking(move || {
        encoder
            .finish()
            .map_err(std::io::Error::other)?
            .into_inner()
            .map_err(std::io::IntoInnerError::into_error)
            .map(drop)
    })
    .await
    .unwrap_or_else(|e| Err(std::io::Error::other(e)))
    .map_err(|e| export_error("finishing the lz4 stream failed", e))
}

/// Classifies a failed borg exit `status`, waiting up to [`EXPORT_STDERR_WAIT`] for the
/// rest of its stderr from `stderr_tail`.
async fn borg_failure(
    status: std::process::ExitStatus,
    stderr_tail: &mut JoinHandle<String>,
) -> ApiError {
    let stderr = tokio::time::timeout(EXPORT_STDERR_WAIT, stderr_tail)
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or_default();
    classify_borg_error(status.code().unwrap_or(-1), &stderr)
}

/// Reads `stderr` to its end, keeping at most the last [`EXPORT_STDERR_TAIL_BYTES`].
/// Draining it also keeps borg from blocking on a full stderr pipe mid-export.
pub(crate) async fn read_stderr_tail(stderr: Option<ChildStderr>) -> String {
    let mut tail = Vec::new();
    if let Some(mut stderr) = stderr {
        let mut chunk = vec![0u8; 8 * 1024];
        while let Ok(read @ 1..) = stderr.read(&mut chunk).await {
            tail.extend_from_slice(chunk.get(..read).unwrap_or_default());
            let excess = tail.len().saturating_sub(EXPORT_STDERR_TAIL_BYTES);
            tail.drain(..excess);
        }
    }
    String::from_utf8_lossy(&tail).into_owned()
}

/// Spawns `borg extract --stdout` for `path` in `repo_archive` and returns the file's
/// contents as a [`BorgDownload`].
///
/// borg's stdout is streamed as it arrives. Once it closes, the stream ends with borg's
/// outcome, so a failed extraction ends in the classified borg error rather than looking
/// like a complete (empty or truncated) file. The child itself is owned by
/// [`spawn_extract_cleanup`], which drains its stderr, reports its exit status, and drops it
/// as soon as the download stream is dropped (client disconnect).
///
/// # Errors
///
/// Returns [`ApiError::Internal`] if borg fails to spawn or its stdout can't be captured.
pub(crate) fn stream_extract(
    borg: &Borg,
    repo_archive: &str,
    path: &str,
    env: &HashMap<String, String>,
    task_registry: &shared::task_registry::TaskRegistry,
) -> Result<BorgDownload, ApiError> {
    let mut child = borg
        .spawn(
            &command_line(env).args([
                "extract",
                "--stdout",
                "--lock-wait",
                LOCK_WAIT_SECS,
                repo_archive,
                "--",
                path,
            ]),
            env,
        )
        .map_err(ApiError::borg_not_started("failed to spawn borg"))?;

    let stdout = child
        .take_stdout()
        .ok_or_else(|| ApiError::Internal("failed to capture borg stdout".to_string()))?;

    let (done_tx, done_rx) = oneshot::channel::<()>();
    let outcome_rx = spawn_extract_cleanup(child, done_rx, task_registry);

    // Only a failure adds an item after the output.
    let outcome = futures_util::stream::once(extract_outcome(outcome_rx))
        .filter_map(|outcome| std::future::ready(outcome.err().map(Err)));

    // `done_tx` lives as long as the stream, so dropping the stream (download finished or
    // client disconnected) signals `spawn_extract_cleanup` to drop the child.
    let chunks = ReaderStream::new(stdout)
        .map(|chunk| chunk.map_err(|e| export_error("reading extracted file failed", e)))
        .chain(outcome)
        .inspect(move |_| {
            let _ = &done_tx;
        })
        .boxed();

    Ok(BorgDownload { chunks })
}

/// Waits up to [`EXTRACT_OUTCOME_WAIT`] for borg's outcome. A cleanup task that ended without
/// reporting, or a borg that doesn't exit after closing its stdout, counts as a failure.
///
/// `tokio::time::timeout` counts from its creation, so it has to be created in here: this
/// runs only once the output has ended, however long the download took.
async fn extract_outcome(
    outcome_rx: oneshot::Receiver<Result<(), ApiError>>,
) -> Result<(), ApiError> {
    match tokio::time::timeout(EXTRACT_OUTCOME_WAIT, outcome_rx).await {
        Ok(Ok(outcome)) => outcome,
        Ok(Err(e)) => Err(export_error("extract task ended", e)),
        Err(e) => Err(export_error("waiting for borg extract to exit failed", e)),
    }
}

/// Spawns the task that holds `child` alive until `done_rx` fires (the download
/// stream finished or the client disconnected), then drops it. Dropping
/// `GracefulChild` sends SIGTERM first (graceful lock release), escalating to
/// SIGKILL + break-lock after `kill_escalation_delay()` if the process hasn't
/// already exited on its own.
///
/// Meanwhile the task drains the child's stderr, so borg never stalls on a full
/// stderr pipe, and waits for it to exit. The returned receiver gets `Ok(())` if
/// borg succeeded, or the [`classify_borg_error`]-derived error built from the tail
/// of its stderr if it failed. It gets nothing if `done_rx` fired first.
///
/// Registered with `task_registry` (mirroring `stream_export_tar_lz4` above) so
/// shutdown joins this wait-and-drop task itself, not just the `GracefulChild`
/// reaper `Borg::with_registry` already registered for the child process --
/// otherwise this task's completion races runtime/process shutdown untracked,
/// the same class of bug `BackgroundTaskTracker` exists to close for
/// request-scoped spawns.
fn spawn_extract_cleanup(
    mut child: GracefulChild,
    done_rx: oneshot::Receiver<()>,
    task_registry: &shared::task_registry::TaskRegistry,
) -> oneshot::Receiver<Result<(), ApiError>> {
    let (outcome_tx, outcome_rx) = oneshot::channel();
    let borg_stderr = child.take_stderr();
    let handle = tokio::spawn(async move {
        tokio::select! {
            _ = done_rx => {}
            outcome = wait_for_extract(&mut child, borg_stderr) => {
                if let Err(ref e) = outcome {
                    tracing::warn!(error = %e, "file extraction failed");
                }
                // The receiver is gone when the client already disconnected.
                let _ = outcome_tx.send(outcome);
            }
        }
        drop(child);
    });
    task_registry.register(handle);
    outcome_rx
}

/// Waits for `child` to exit while draining `borg_stderr`, and reports whether it succeeded.
async fn wait_for_extract(
    child: &mut GracefulChild,
    borg_stderr: Option<ChildStderr>,
) -> Result<(), ApiError> {
    let mut stderr_tail = tokio::spawn(read_stderr_tail(borg_stderr));
    let outcome = match child.wait().await {
        Ok(status) if status.success() => Ok(()),
        Ok(status) => Err(borg_failure(status, &mut stderr_tail).await),
        Err(e) => Err(export_error("waiting for borg extract to exit failed", e)),
    };
    stderr_tail.abort();
    outcome
}

/// MIME content type derived from a file extension.
#[derive(strum_macros::IntoStaticStr)]
enum ContentType {
    #[strum(serialize = "text/plain")]
    TextPlain,
    #[strum(serialize = "text/html")]
    TextHtml,
    #[strum(serialize = "text/css")]
    TextCss,
    #[strum(serialize = "application/javascript")]
    Javascript,
    #[strum(serialize = "application/json")]
    Json,
    #[strum(serialize = "application/xml")]
    Xml,
    #[strum(serialize = "application/pdf")]
    Pdf,
    #[strum(serialize = "application/zip")]
    Zip,
    #[strum(serialize = "application/gzip")]
    Gzip,
    #[strum(serialize = "application/x-tar")]
    Tar,
    #[strum(serialize = "image/png")]
    Png,
    #[strum(serialize = "image/jpeg")]
    Jpeg,
    #[strum(serialize = "image/gif")]
    Gif,
    #[strum(serialize = "image/svg+xml")]
    Svg,
    #[strum(serialize = "image/webp")]
    Webp,
    #[strum(serialize = "image/avif")]
    Avif,
    #[strum(serialize = "image/bmp")]
    Bmp,
    #[strum(serialize = "image/x-icon")]
    Icon,
    #[strum(serialize = "application/octet-stream")]
    OctetStream,
}

impl From<&str> for ContentType {
    fn from(ext: &str) -> Self {
        match ext {
            "txt" | "log" | "conf" | "cfg" | "ini" => Self::TextPlain,
            "html" | "htm" => Self::TextHtml,
            "css" => Self::TextCss,
            "js" => Self::Javascript,
            "json" => Self::Json,
            "xml" => Self::Xml,
            "pdf" => Self::Pdf,
            "zip" => Self::Zip,
            "gz" | "gzip" => Self::Gzip,
            "tar" => Self::Tar,
            "png" => Self::Png,
            "jpg" | "jpeg" => Self::Jpeg,
            "gif" => Self::Gif,
            "svg" => Self::Svg,
            // The image comparison shows these through `extract` too.
            "webp" => Self::Webp,
            "avif" => Self::Avif,
            "bmp" => Self::Bmp,
            "ico" => Self::Icon,
            _ => Self::OctetStream,
        }
    }
}

impl ContentType {
    fn as_str(&self) -> &'static str {
        self.into()
    }
}

fn content_type_for_extension(filename: &str) -> &'static str {
    let ext = Path::new(filename)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("");
    ContentType::from(ext).as_str()
}

fn ensure_utc_suffix(ts: &str) -> String {
    if ts.is_empty() {
        return String::new();
    }
    if ts.ends_with('Z') || ts.contains('+') {
        ts.to_string()
    } else {
        format!("{ts}Z")
    }
}

pub use shared::responses::ContentEntryResponse as ContentEntry;

/// Directory listing response for an archive.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct ContentsResponse {
    /// Status of the content index (pending, indexing, done, failed).
    pub index_status: IndexStatus,
    /// Immediate child entries at the requested path.
    pub entries: Vec<ContentEntry>,
    /// Whether the directory holds more entries after these: ask again with
    /// `offset` moved on by the number received to read them.
    pub truncated: bool,
}

/// Status of the content index for an archive.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct ArchiveIndexStatus {
    /// Current indexing status.
    pub status: IndexStatus,
    /// Number of files indexed (if done).
    pub file_count: Option<i64>,
    /// Error message if indexing failed.
    pub error: Option<String>,
}

/// Query parameters for listing archive contents.
#[derive(Debug, Deserialize)]
pub struct ContentsQuery {
    /// Directory path to list (default: root).
    pub path: Option<String>,
    /// Max entries to return (default: 1000).
    pub limit: Option<ListingLimit>,
    /// Entries of the directory to skip (default: 0).
    pub offset: Option<ListingOffset>,
}

/// How many entries of a directory a listing returns unless asked otherwise.
const DEFAULT_LISTING_LIMIT: usize = 1000;

/// Query parameters for extracting a file from an archive.
#[derive(Debug, Deserialize)]
pub struct ExtractQuery {
    /// File path within the archive to extract.
    pub path: String,
}

/// Query parameters for deleting an archive.
#[derive(Debug, Deserialize)]
pub struct DeleteArchiveQuery {
    /// Delete the archive even if borg cannot read its item metadata.
    #[serde(default)]
    pub force: bool,
}

/// Result of an archive deletion request.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct DeleteArchiveResponse {
    /// Whether the deletion was accepted.
    pub success: bool,
    /// Name of the archive being deleted.
    pub archive_name: String,
}

#[derive(sqlx::FromRow)]
struct ListArchivesRow {
    archive_name: Option<String>,
    started_at: Timestamp,
    original_size: i64,
    deduplicated_size: i64,
    matched: bool,
    agent_hostname: String,
    agent_domain: Option<String>,
    schedule_id: Option<i64>,
    incomplete: bool,
}

#[utoipa::path(
    get,
    path = "/api/repos/{repo_id}/archives",
    tag = "Archives",
    operation_id = "listArchives",
    params(
        ("repo_id" = i64, Path, description = "Repository ID"),
    ),
    responses(
        (status = 200, description = "List of archives", body = Vec<ArchiveEntryResponse>),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden"),
        (status = 404, description = "Not found"),
        (status = 502, description = "Borg command failed"),
    )
)]
/// List all archives in a repository.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn list_archives(
    State(state): State<AppState>,
    auth: AuthUser,
    AxumPath(repo_id): AxumPath<i64>,
) -> Result<Json<Vec<ArchiveEntryResponse>>, ApiError> {
    check_repo_permission(&state.pool, &auth, repo_id, |p| p.can_view).await?;

    let rows = sqlx::query_as!(
        ListArchivesRow,
        "WITH latest_archives AS (SELECT DISTINCT ON (br.archive_name) br.archive_name, \
         br.started_at, br.original_size, br.deduplicated_size, br.matched, c.hostname AS \
         agent_hostname, c.domain AS agent_domain, br.schedule_id, br.incomplete FROM \
         backup_reports br JOIN agents c ON c.id = br.agent_id WHERE br.repo_id = $1 AND \
         br.archive_name IS NOT NULL AND br.status IN ('success', 'warning') ORDER BY \
         br.archive_name, br.started_at DESC, br.id DESC) SELECT archive_name, started_at, \
         original_size, deduplicated_size, matched, agent_hostname, agent_domain, schedule_id, \
         incomplete FROM latest_archives ORDER BY started_at DESC",
        repo_id,
    )
    .fetch_all(&state.pool)
    .await
    .map_err(ApiError::Database)?;

    let archives = rows
        .into_iter()
        .map(|row| {
            let name = row.archive_name.unwrap_or_default();
            let start = row.started_at.strftime("%Y-%m-%dT%H:%M:%S%.6fZ");
            ArchiveEntryResponse {
                name,
                start,
                hostname: row.agent_hostname.clone(),
                comment: String::new(),
                original_size: row.original_size,
                deduplicated_size: row.deduplicated_size,
                matched: Some(row.matched),
                agent_hostname: Some(row.agent_hostname),
                agent_domain: row.agent_domain,
                schedule_id: row.schedule_id,
                incomplete: row.incomplete.then_some(true),
            }
        })
        .collect();

    Ok(Json(archives))
}

#[utoipa::path(
    get,
    path = "/api/repos/{repo_id}/archives/{archive_name}",
    tag = "Archives",
    operation_id = "archiveInfo",
    params(
        ("repo_id" = i64, Path, description = "Repository ID"),
        ("archive_name" = String, Path, description = "Archive name"),
    ),
    responses(
        (status = 200, description = "Archive info", body = ArchiveInfoResponse),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden"),
        (status = 404, description = "Not found"),
        (status = 429, description = "Too many archive reads are running already"),
        (status = 502, description = "Borg command failed"),
    )
)]
/// Get statistics for a specific archive.
///
/// # Errors
///
/// Returns an error if:
/// - [`ApiError::Internal`]: an internal error occurs
/// - [`ApiError::NotFound`]: the requested resource does not exist
/// - [`ApiError::TooManyRequests`]: too many archive reads are running
pub async fn archive_info(
    State(state): State<AppState>,
    auth: AuthUser,
    AxumPath((repo_id, archive_name)): AxumPath<(i64, String)>,
) -> Result<Json<ArchiveInfoResponse>, ApiError> {
    check_repo_permission(&state.pool, &auth, repo_id, |p| p.can_view).await?;
    let read = state.archive_reads.admit(auth.user_id, repo_id)?;
    let (borg_repo, env) = get_repo_env(&state.pool, &state.encryption_key, repo_id).await?;

    let line = command_line(&env);
    let repo_archive = line.archive(&borg_repo, &archive_name);

    let borg = Borg::new().with_registry(state.task_registry.clone());
    let output = read
        .scope(borg.run(
            &line.args([
                "info",
                "--json",
                "--lock-wait",
                LOCK_WAIT_SECS,
                repo_archive.as_str(),
            ]),
            &env,
        ))
        .await
        .map_err(ApiError::borg_not_started("failed to execute borg"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let code = output.status.code().unwrap_or(1);
        return Err(classify_borg_error(code, &stderr));
    }

    let json_output: serde_json::Value = serde_json::from_slice(&output.stdout)
        .map_err(|e| ApiError::Internal(format!("failed to parse borg output: {e}")))?;

    let archive = json_output
        .get("archives")
        .and_then(serde_json::Value::as_array)
        .and_then(|a| a.first())
        .ok_or_else(|| ApiError::NotFound(format!("archive '{archive_name}' not found")))?;

    let stats = archive.get("stats");

    let info = ArchiveInfoResponse {
        original_size: stats
            .and_then(|s| s.get("original_size"))
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(0),
        compressed_size: stats
            .and_then(|s| s.get("compressed_size"))
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(0),
        deduplicated_size: stats
            .and_then(|s| s.get("deduplicated_size"))
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(0),
        nfiles: stats
            .and_then(|s| s.get("nfiles"))
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(0),
        duration: archive
            .get("duration")
            .and_then(serde_json::Value::as_f64)
            .unwrap_or(0.0),
        start: ensure_utc_suffix(
            archive
                .get("start")
                .and_then(serde_json::Value::as_str)
                .unwrap_or(""),
        ),
        end: ensure_utc_suffix(
            archive
                .get("end")
                .and_then(serde_json::Value::as_str)
                .unwrap_or(""),
        ),
    };

    Ok(Json(info))
}

#[utoipa::path(
    delete,
    path = "/api/repos/{repo_id}/archives/{archive_name}",
    tag = "Archives",
    operation_id = "deleteArchive",
    params(
        ("repo_id" = i64, Path, description = "Repository ID"),
        ("archive_name" = String, Path, description = "Archive name"),
        ("force" = Option<bool>, Query, description = "Delete the archive even if borg cannot read \
            its item metadata (admin only)"),
    ),
    responses(
        (status = 202, description = "Archive deletion started",
            body = SharedDeleteArchiveResponse),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden"),
        (status = 404, description = "Archive not found"),
        (status = 409, description = "Another repository operation is in progress"),
    )
)]
/// Delete a single archive from a repository.
///
/// With `force=true` (admin only) borg skips item metadata it cannot read,
/// which is the only way to remove an archive whose metadata is corrupt. What
/// that archive alone used may stay in the repository as orphaned chunks.
///
/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn delete_archive(
    State(state): State<AppState>,
    auth: AuthUser,
    ip: ClientIp,
    AxumPath((repo_id, archive_name)): AxumPath<(i64, String)>,
    Query(DeleteArchiveQuery { force }): Query<DeleteArchiveQuery>,
) -> Result<(StatusCode, Json<SharedDeleteArchiveResponse>), ApiError> {
    check_repo_permission(&state.pool, &auth, repo_id, |p| p.can_delete).await?;
    if force {
        require_admin(&state.pool, &auth).await?;
        borg_2::check_feature(&state.pool, repo_id, Borg1Feature::ForcedDeletion).await?;
    }
    let requested = RequestedDeletion {
        archive_name,
        forced: force,
    };
    if db::append_only::is_repo_append_only(&state.pool, repo_id).await? {
        return queue_archive_deletion(&state, Actor::new(&auth, ip), repo_id, requested).await;
    }
    // Forced, borg asks for no confirmation even to delete a whole repository,
    // so it is only ever given the name of an archive known to be there.
    if force {
        ensure_archive_known(&state.pool, repo_id, &requested.archive_name).await?;
    }
    // Resolve credentials up front so authorisation/borg-config errors surface
    // synchronously; the slow `borg delete` itself runs in the background so the
    // UI is never blocked waiting for it.
    let (borg_repo, env) = get_repo_env(&state.pool, &state.encryption_key, repo_id).await?;

    // Queue the deletion rather than rejecting concurrent requests: every
    // server-side borg operation for a repository runs sequentially via the
    // per-repo lock, so deleting many archives at once just lines them up.
    enqueue_deletion(&state, repo_id).await;

    // Tracked for the same reason the manual schedule run is (see
    // api/schedules.rs): untracked, whether this task ran before a test's
    // tokio runtime was dropped was a race, and it showed up as
    // finalize_archive_deletion's post-delete refresh error path being
    // covered in one run and not the next.
    // The tracker is cloned up front because `state` itself is moved into the
    // deletion future.
    let background_task_tracker = state.background_task_tracker.clone();
    let archive_name = requested.archive_name.clone();
    let deletion = run_archive_deletion(state, repo_id, requested, borg_repo, env, auth, ip);
    background_task_tracker.spawn_tracked(deletion);

    Ok((
        StatusCode::ACCEPTED,
        Json(SharedDeleteArchiveResponse {
            success: true,
            archive_name,
            queued: false,
            due_at: None,
        }),
    ))
}

/// Counts a deletion as waiting for the repository, and says so to the UI.
pub(crate) async fn enqueue_deletion(state: &AppState, repo_id: i64) {
    state.repo_op_tracker.enqueue(repo_id).await;
    // Only broadcast here if something is already active: `enqueue` alone
    // never sets `active`, so when this is the first operation queued for
    // the repo, `get()` comes back `None` - indistinguishable from "nothing
    // happening here" to clients. The frontend treats any non-delete/compact
    // `op` as "the delete queue has fully drained" and clears its per-archive
    // in-flight tracking accordingly, so broadcasting that transient `None`
    // can race with (and clobber) a client's own just-set "deleting" state
    // for the very deletion this call just queued. The task the caller spawns
    // calls `begin()` and broadcasts the real `delete_archive` state moments
    // later regardless, so skipping this broadcast when nothing was already
    // active loses nothing - it only avoids the misleading intermediate one.
    // When something else is already active, this still fires immediately so
    // its displayed `queued` count reflects the new arrival without waiting.
    if let Some(op) = state.repo_op_tracker.get(repo_id).await {
        state
            .ui_broadcast
            .send(shared::protocol::ServerToUi::RepoOpChanged {
                repo_id,
                op: Some(op),
            });
    }
}

/// An archive a user asked to have deleted.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RequestedDeletion {
    archive_name: String,
    /// Whether borg skips item metadata it cannot read.
    forced: bool,
}

/// The arguments of the `borg delete` of one archive, which waits `lock_wait`
/// seconds for the repository. The archive follows `--` and the repository, so
/// its name is never read as an option.
pub(crate) fn delete_archive_args(
    borg_repo: &str,
    archive_name: &str,
    forced: bool,
    lock_wait: &str,
) -> Vec<String> {
    let mut args = vec![
        "delete".to_owned(),
        "--lock-wait".to_owned(),
        lock_wait.to_owned(),
    ];
    if forced {
        // Once, not twice: `--force --force` drops the archive from the
        // manifest without freeing anything it held.
        args.push("--force".to_owned());
    }
    args.push("--".to_owned());
    args.push(format!("{borg_repo}::{archive_name}"));
    args
}

/// [`delete_archive_args`] for a repository of either version. Borg 2 cannot
/// be forced, which [`Borg1Feature::ForcedDeletion`] refuses before it comes to this.
pub(crate) fn delete_archive_args_of(
    line: CommandLine,
    borg_repo: &str,
    archive_name: &str,
    forced: bool,
    lock_wait: &str,
) -> WrittenArgs<String> {
    line.args(match line {
        CommandLine::V1 => delete_archive_args(borg_repo, archive_name, forced, lock_wait),
        CommandLine::V2 => ["delete", "--lock-wait", lock_wait, "--"]
            .map(str::to_owned)
            .into_iter()
            .chain([line.archive(borg_repo, archive_name)])
            .collect(),
    })
}

/// Fails unless Assimilate has a record of the archive in this repository.
pub(super) async fn ensure_archive_known(
    pool: &sqlx::PgPool,
    repo_id: i64,
    archive_name: &str,
) -> Result<(), ApiError> {
    if db::list_archive_names_for_repo(pool, repo_id)
        .await?
        .contains(archive_name)
    {
        return Ok(());
    }
    Err(ApiError::NotFound(format!(
        "archive {archive_name} not found"
    )))
}

/// On an append-only repository the agents' key cannot delete, so a deletion
/// goes on the queue that the runs with the maintenance key work through. It
/// waits there for as long as the repository says, so that it can be taken back;
/// without a waiting time, a run is started for it at once.
async fn queue_archive_deletion(
    state: &AppState,
    actor: Actor<'_>,
    repo_id: i64,
    requested: RequestedDeletion,
) -> Result<(StatusCode, Json<SharedDeleteArchiveResponse>), ApiError> {
    ensure_archive_known(&state.pool, repo_id, &requested.archive_name).await?;
    let _login = super::append_only::lock_repo_login(state, repo_id).await?;
    // Append-only may have been turned off while this waited for the lock,
    // and then nothing would ever carry the deletion out.
    if !db::append_only::is_repo_append_only(&state.pool, repo_id).await? {
        return Err(ApiError::Conflict(
            "append-only was just turned off for this repository; delete the archive again"
                .to_owned(),
        ));
    }
    let due_at = db::append_only::queue_deletion(
        &state.pool,
        repo_id,
        &requested.archive_name,
        actor.username,
        requested.forced,
    )
    .await?;

    audit_archive_deletion(&state.pool, actor, &requested, repo_id).await;
    deletion::carry_out(state, repo_id, actor.username).await;
    let waits_until =
        report_deletion_requested(state, actor, repo_id, &requested.archive_name, due_at).await;
    let stopped = db::append_only::get_maintenance(&state.pool, repo_id)
        .await?
        .is_some_and(|maintenance| maintenance.stopped_at.is_some());
    state
        .ui_broadcast
        .send(shared::protocol::ServerToUi::DataChanged);
    Ok((
        StatusCode::ACCEPTED,
        Json(SharedDeleteArchiveResponse {
            success: true,
            archive_name: requested.archive_name,
            queued: stopped || waits_until.is_some(),
            due_at: waits_until,
        }),
    ))
}

/// Tells the notification channels about a deletion put on the queue. Returns
/// when it is due, if that is still to come.
async fn report_deletion_requested(
    state: &AppState,
    actor: Actor<'_>,
    repo_id: i64,
    archive_name: &str,
    due_at: Timestamp,
) -> Option<Timestamp> {
    let waits_until = Some(due_at).filter(|due_at| *due_at > Timestamp::now());
    deletion::report_requested(state, repo_id, archive_name, actor.username, waits_until).await;
    waits_until
}

/// Puts the deletion on the queue of deletions when the repository has become
/// append-only since it was requested, as [`queue_archive_deletion`] does for
/// one requested afterwards. Returns whether it did.
async fn queue_if_now_append_only(
    state: &AppState,
    repo_id: i64,
    requested: &RequestedDeletion,
    actor: Actor<'_>,
) -> bool {
    let Ok(_login) = super::append_only::lock_repo_login(state, repo_id).await else {
        return false;
    };
    if !matches!(
        db::append_only::is_repo_append_only(&state.pool, repo_id).await,
        Ok(true)
    ) {
        return false;
    }
    let due_at = match db::append_only::queue_deletion(
        &state.pool,
        repo_id,
        &requested.archive_name,
        actor.username,
        requested.forced,
    )
    .await
    {
        Ok(due_at) => due_at,
        Err(e) => {
            tracing::warn!(repo_id, error = %e, "could not queue a deletion for an append-only repository");
            return false;
        }
    };
    audit_archive_deletion(&state.pool, actor, requested, repo_id).await;
    report_deletion_requested(state, actor, repo_id, &requested.archive_name, due_at).await;
    true
}

async fn run_archive_deletion(
    state: AppState,
    repo_id: i64,
    requested: RequestedDeletion,
    borg_repo: String,
    env: HashMap<String, String>,
    requester: AuthUser,
    ip: ClientIp,
) {
    let actor = Actor::new(&requester, ip);
    let username = &requester.username;
    // Serialise with every other borg operation on this repository. While we
    // wait here the deletion stays counted as queued in the op tracker.
    let _repo_guard = state.repo_lock.acquire(repo_id).await;
    state
        .repo_op_tracker
        .begin(
            repo_id,
            shared::protocol::RepoOpKind::DeleteArchive,
            username.clone(),
            None,
        )
        .await;
    state
        .ui_broadcast
        .send(shared::protocol::ServerToUi::RepoOpChanged {
            repo_id,
            op: state.repo_op_tracker.get(repo_id).await,
        });

    // Append-only may have been turned on while this waited for the lock: the
    // agents' key can no longer delete, so leave it to a run with the
    // maintenance key instead of failing.
    let rerouted = queue_if_now_append_only(&state, repo_id, &requested, actor).await;
    let deleted =
        !rerouted && execute_borg_delete(&state, repo_id, &borg_repo, &requested, &env).await;

    if rerouted {
        deletion::carry_out(&state, repo_id, username).await;
    }
    if !deleted {
        state.repo_op_tracker.clear(repo_id).await;
        state
            .ui_broadcast
            .send(shared::protocol::ServerToUi::RepoOpChanged {
                repo_id,
                op: state.repo_op_tracker.get(repo_id).await,
            });
        state
            .ui_broadcast
            .send(shared::protocol::ServerToUi::DataChanged);
        return;
    }

    finalize_archive_deletion(&state, repo_id, &requested, actor).await;

    // Compacting reclaims the space this deletion just freed. Still holding
    // `_repo_guard` here means nothing else can start on this repo between
    // the delete finishing and compact beginning.
    //
    // This transitions straight from the delete phase to the compact phase
    // without an intermediate clear()+broadcast: a momentary `op: None`
    // here would read to clients as "this repo's delete queue has
    // drained", which isn't true while we're just switching phases of the
    // very deletion that's still running - and would wipe every archive's
    // client-side "deleting" state, including ones genuinely still queued
    // behind this one. `set()` (not `begin()`) reclaims the active slot
    // without touching `queued`, since this isn't dequeuing a new item.
    state
        .repo_op_tracker
        .set(
            repo_id,
            shared::protocol::RepoOpKind::CompactRepo,
            username.clone(),
            None,
        )
        .await;
    state
        .ui_broadcast
        .send(shared::protocol::ServerToUi::RepoOpChanged {
            repo_id,
            op: state.repo_op_tracker.get(repo_id).await,
        });

    execute_borg_compact(&state, repo_id, &borg_repo, &env).await;

    state.repo_op_tracker.clear(repo_id).await;
    state
        .ui_broadcast
        .send(shared::protocol::ServerToUi::RepoOpChanged {
            repo_id,
            op: state.repo_op_tracker.get(repo_id).await,
        });

    // Precise, before the generic refresh signal: a client tracking this
    // exact archive can react immediately, without waiting on a full list
    // refetch (triggered by DataChanged below) to notice it's gone.
    state
        .ui_broadcast
        .send(shared::protocol::ServerToUi::ArchiveDeleted {
            repo_id,
            archive_name: requested.archive_name,
        });
    state
        .ui_broadcast
        .send(shared::protocol::ServerToUi::DataChanged);
}

/// Runs `borg delete` for the given archive, logging and recording a system
/// event on failure. Returns `true` if the archive was actually deleted (or
/// borg reported it as already gone, exit code 1) and the caller should
/// proceed with local bookkeeping.
async fn execute_borg_delete(
    state: &AppState,
    repo_id: i64,
    borg_repo: &str,
    RequestedDeletion {
        archive_name,
        forced,
    }: &RequestedDeletion,
    env: &HashMap<String, String>,
) -> bool {
    let result = Borg::new()
        .with_registry(state.task_registry.clone())
        .run(
            &delete_archive_args_of(
                command_line(env),
                borg_repo,
                archive_name,
                *forced,
                LOCK_WAIT_SECS,
            ),
            env,
        )
        .await;

    let Some(err) = borg_run_failure(result) else {
        return true;
    };
    let err = with_metadata_advice(archive_name, err);
    tracing::error!(repo_id, archive = %archive_name, error = %err, "archive deletion failed");
    let msg = format!("failed to delete archive '{archive_name}' (repo {repo_id}): {err}");
    record_archive_failure(state, SystemEventType::ArchiveDeleteFailed, repo_id, &msg).await;
    false
}

/// The error of a failed `borg delete` of `archive_name`, preceded by what to
/// do about it when borg crashed on the archive's item metadata.
pub(crate) fn with_metadata_advice(archive_name: &str, error: String) -> String {
    if item_metadata::crashed_on(&error) {
        format!("{}\n{error}", item_metadata::advice(Some(archive_name)))
    } else {
        error
    }
}

/// Records that an archive was deleted (or queued for deletion) in the audit
/// log. A failure is logged, not returned: the deletion itself has happened.
async fn audit_archive_deletion(
    pool: &sqlx::PgPool,
    actor: Actor<'_>,
    deletion: &RequestedDeletion,
    repo_id: i64,
) {
    audit_trail::record(
        pool,
        actor,
        Some(AuditTarget::Repo(repo_id)),
        AuditEvent::DeleteArchive {
            archive: deletion.archive_name.clone(),
            forced: deletion.forced,
            unconfirmed: false,
        },
    )
    .await;
}

/// Deletes the local archive records, writes an audit log entry, and (once
/// the deletion queue for this repo has drained) reconciles the archive list
/// and repo stats. The archives that are left did not change, so nothing is
/// read about them.
async fn finalize_archive_deletion(
    state: &AppState,
    repo_id: i64,
    deletion: &RequestedDeletion,
    actor: Actor<'_>,
) {
    let archive_name = &deletion.archive_name;
    if let Err(e) = db::delete_archive_records_by_names(
        &state.pool,
        repo_id,
        std::slice::from_ref(archive_name),
    )
    .await
    {
        tracing::error!(
            repo_id,
            archive = %archive_name,
            error = %e,
            "failed to delete archive record"
        );
    }

    audit_archive_deletion(&state.pool, actor, deletion, repo_id).await;

    if state.repo_op_tracker.queued_count(repo_id).await == 0 {
        if let Err(e) = crate::api::repos::refresh_after_deletion(
            &state.pool,
            &state.encryption_key,
            repo_id,
            &state.ui_broadcast,
            &state.task_registry,
        )
        .await
        {
            tracing::warn!(repo_id, error = %e, "post-delete archive list refresh failed");
        }
        crate::api::repos::clear_import_progress_state(&state.pool, &state.ui_broadcast, repo_id)
            .await;
    }
}

/// Runs `borg compact` on the whole repository, reclaiming the space freed
/// by the archive deletion(s) that just completed. Failure is logged and
/// recorded as a system event but is otherwise non-fatal: the delete(s)
/// already succeeded, and an unreclaimed segment just waits for the next
/// compact (e.g. a scheduled backup's own compact step) to free it.
async fn execute_borg_compact(
    state: &AppState,
    repo_id: i64,
    borg_repo: &str,
    env: &HashMap<String, String>,
) {
    let result = Borg::new()
        .with_registry(state.task_registry.clone())
        .run_built(
            |line| line.compact(&["--lock-wait", LOCK_WAIT_SECS], borg_repo),
            env,
        )
        .await;

    let Some(err) = borg_run_failure(result) else {
        return;
    };
    tracing::error!(repo_id, error = %err, "post-delete repository compact failed");
    let msg =
        format!("failed to compact repository after archive deletion (repo {repo_id}): {err}");
    record_archive_failure(state, SystemEventType::ArchiveCompactFailed, repo_id, &msg).await;
}

/// What went wrong with a borg run, or `None` when it succeeded. Exit code 1
/// is borg's warning status and counts as success.
fn borg_run_failure(result: std::io::Result<std::process::Output>) -> Option<String> {
    let output = match result {
        Ok(output) => output,
        Err(e) => return Some(format!("could not run borg: {e}")),
    };
    let exit_code = output.status.code().unwrap_or(-1);
    if exit_code == 0 || exit_code == 1 {
        return None;
    }
    Some(classify_borg_error(exit_code, &String::from_utf8_lossy(&output.stderr)).to_string())
}

/// Records a failed archive operation as a system event about its repository.
pub(crate) async fn record_archive_failure(
    state: &AppState,
    event_type: SystemEventType,
    repo_id: i64,
    message: &str,
) {
    let _ = db::insert_repo_system_event(&state.pool, event_type, repo_id, message)
        .await
        .inspect_err(|e| tracing::warn!(error = %e, "could not record the failure"));
}

// Strip the leading "./" or bare "." that borg emits when archives are
// created with "borg create repo::name ." so the API always returns
// clean relative paths (e.g. "var/www" instead of "./var/www").
#[allow(
    unknown_lints,
    reason = "no_string_control_flow is a workspace-local dylint lint, unknown to plain \
              rustc/clippy"
)]
#[allow(
    no_string_control_flow,
    reason = "\".\" is borg's literal path-syntax token for the archive root, not domain state \
              with an enum representation"
)]
pub(crate) fn normalize_path(p: &str) -> String {
    if p == "." {
        String::new()
    } else {
        p.strip_prefix("./").unwrap_or(p).to_string()
    }
}

/// One line of `borg list --json-lines` output as a listing entry; a field
/// borg left out reads as empty.
pub(crate) fn content_entry_from_borg_json(v: &serde_json::Value) -> ContentEntry {
    let text = |key: &str| v.get(key).and_then(serde_json::Value::as_str);
    let entry_type = text("type").unwrap_or("").to_string();
    let link = crate::archive_index::links::link_of(
        &entry_type,
        text("linktarget")
            .or_else(|| text("target"))
            .map(str::to_owned),
    );
    ContentEntry {
        path: text("path").map_or_else(String::new, normalize_path),
        size: v
            .get("size")
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(0),
        mtime: text("mtime").unwrap_or("").to_string(),
        mode: text("mode").unwrap_or("").to_string(),
        entry_type,
        link,
    }
}

// Build subtree borg patterns for a directory listing request.
//
// We request the whole subtree (using `**` which crosses separators in borg
// 1.4+) and then fold the raw entries into immediate children ourselves via
// `ImmediateChildren`. This is more robust than depth-limited patterns
// because it synthesises directory entries for intermediate directories that
// borg may not have emitted (e.g. archives created with borg 1.2 or with
// unusual path styles).
fn list_patterns(path: Option<&str>) -> Vec<String> {
    match path {
        None => vec!["+sh:**".to_string()],
        Some(p) => {
            let p = p.trim_end_matches('/');
            super::borg_patterns::only_matching(&[
                p.to_owned(),
                format!("{p}/**"),
                format!("./{p}"),
                format!("./{p}/**"),
            ])
        }
    }
}

// Given a flat stream of borg entries for a subtree rooted at `prefix`
// (empty string = archive root), picks only the immediate children, holding
// no more than their paths in memory.
//
// For each normalised entry path:
// - If the path is exactly `prefix` (i.e. the directory entry itself) -> skip.
// - Strip `prefix/` to get the remainder.
// - Take the first path segment of the remainder as the child name.
// - If there are more segments (i.e. the entry is deeper than one level),
//   synthesise a directory `ContentEntry` for the child directory name.
// - Otherwise use the real entry.
//
// Directories are deduplicated by name; the first occurrence wins.
struct ImmediateChildren<'a> {
    prefix: &'a str,
    // Tracks the child paths already emitted (both real and synthesised),
    // preventing both duplicate synthetic dirs and synthetic dirs clobbering
    // a real immediate-child entry that was emitted first.
    emitted: HashSet<String>,
}

impl<'a> ImmediateChildren<'a> {
    fn of(prefix: &'a str) -> Self {
        Self {
            prefix,
            emitted: HashSet::new(),
        }
    }

    /// The child of the prefix that `entry` is or lies under, unless it was
    /// emitted before or `entry` is outside the prefix.
    fn next(&mut self, entry: ContentEntry) -> Option<ContentEntry> {
        // The remainder relative to the prefix; the directory entry for the
        // prefix itself has none.
        let remainder = if self.prefix.is_empty() {
            entry.path.as_str()
        } else {
            entry.path.strip_prefix(self.prefix)?.strip_prefix('/')?
        };
        if remainder.is_empty() {
            return None;
        }

        let child = match remainder.split_once('/') {
            // Deeper entry - synthesise a directory for the first segment.
            Some((dir_name, _)) => ContentEntry {
                entry_type: "d".to_string(),
                path: if self.prefix.is_empty() {
                    dir_name.to_string()
                } else {
                    format!("{}/{dir_name}", self.prefix)
                },
                size: 0,
                mtime: entry.mtime,
                mode: String::new(),
                link: None,
            },
            None => entry,
        };
        // Checked first: an archive holds far more entries than children.
        if self.emitted.contains(&child.path) {
            return None;
        }
        self.emitted.insert(child.path.clone());
        Some(child)
    }
}

#[utoipa::path(
    get,
    path = "/api/repos/{repo_id}/archives/{archive_name}/contents",
    tag = "Archives",
    operation_id = "listContents",
    params(
        ("repo_id" = i64, Path, description = "Repository ID"),
        ("archive_name" = String, Path, description = "Archive name"),
        ("path" = Option<String>, Query, description = "Directory path to list (default: /)"),
        ("limit" = Option<i64>, Query,
            description = "Max entries to return, 1 to 10000 (default: 1000)"),
        ("offset" = Option<i64>, Query,
            description = "Entries of the directory to skip, 0 to 10000000 (default: 0)"),
    ),
    responses(
        (status = 200, description = "Directory contents", body = ContentsResponse),
        (status = 400, description = "Invalid path, limit or offset"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden"),
        (status = 404, description = "Archive not known in the repository"),
        (status = 429, description = "Too many archive reads are running already"),
        (status = 502, description = "Borg command failed"),
    )
)]
/// List files in an archive at a given path.
///
/// Entries come in the same order on every read, so a directory with more of
/// them than one answer holds is read in pages by `offset`.
///
/// # Errors
///
/// Returns [`ApiError::NotFound`] for an archive the server does not know,
/// [`ApiError::TooManyRequests`] while too many archive reads are running, or
/// [`ApiError::Internal`] if an internal error occurs.
pub async fn list_contents(
    State(state): State<AppState>,
    auth: AuthUser,
    AxumPath((repo_id, archive_name)): AxumPath<(i64, String)>,
    Query(query): Query<ContentsQuery>,
) -> Result<Json<ContentsResponse>, ApiError> {
    use crate::archive_index;

    check_repo_permission(&state.pool, &auth, repo_id, |p| p.can_view).await?;
    let path = query.path.as_deref();
    let limit = query
        .limit
        .map_or(DEFAULT_LISTING_LIMIT, ListingLimit::count);
    let offset = query.offset.map_or(0, ListingOffset::count);

    if let Some(p) = path {
        validate_path(p)?;
    }

    let status =
        archive_index::read_index_status_for_use(&state.pool, repo_id, &archive_name).await?;

    match status {
        Some(IndexStatus::Done) => {
            let parent_path = path.map_or("", |p| p.trim_end_matches('/')).to_string();
            let page = archive_index::query_dir_page(
                &state.pool,
                repo_id,
                &archive_name,
                &parent_path,
                offset,
                limit,
            )
            .await?;
            return Ok(Json(ContentsResponse {
                index_status: IndexStatus::Done,
                entries: page.entries,
                truncated: page.truncated,
            }));
        }
        Some(IndexStatus::Failed) => {
            // Fall through to the borg-based path below so browsing still works.
        }
        Some(status @ (IndexStatus::Pending | IndexStatus::Indexing)) => {
            return Ok(Json(ContentsResponse {
                index_status: status,
                entries: vec![],
                truncated: false,
            }));
        }
        None => {
            // Not yet started - claim and launch background indexing.
            archive_index::ensure_known(&state.pool, repo_id, &archive_name).await?;
            let triggered = archive_index::ensure_indexed(
                state.pool.clone(),
                state.encryption_key,
                repo_id,
                archive_name.clone(),
                state.repo_lock.clone(),
                &state.background_task_tracker,
                state.task_registry.clone(),
            )
            .await?;
            crate::archive_growth::queue(&state, repo_id, &archive_name).await;
            return Ok(Json(ContentsResponse {
                index_status: triggered,
                entries: vec![],
                truncated: false,
            }));
        }
    }

    // Fallback: borg-based listing (used when index is in 'failed' state).
    let read = state.archive_reads.admit(auth.user_id, repo_id)?;
    let (borg_repo, env) = get_repo_env(&state.pool, &state.encryption_key, repo_id).await?;
    let patterns = list_patterns(path);
    let listing = BorgListing {
        env: &env,
        borg_repo: &borg_repo,
        archive_name: &archive_name,
        patterns: &patterns,
        task_registry: &state.task_registry,
    };
    // borg lists the whole subtree; only the children to return are kept.
    let mut children = ImmediateChildren::of(path.map_or("", |p| p.trim_end_matches('/')));
    // borg lists an archive in the order it is stored, so the entries skipped
    // here are the ones the pages before this one returned.
    let mut to_skip = offset;
    let listed = read
        .scope(listing.read_up_to(limit, |line| {
            let child = children.next(content_entry_from_borg_line(line)?)?;
            if to_skip > 0 {
                to_skip = to_skip.saturating_sub(1);
                return None;
            }
            Some(child)
        }))
        .await?;

    Ok(Json(ContentsResponse {
        index_status: IndexStatus::Failed,
        entries: listed.entries,
        truncated: listed.truncated,
    }))
}

/// One line of `borg list --json-lines` output, or `None` for a line that is
/// not JSON, which is skipped rather than failing the listing.
fn content_entry_from_borg_line(line: &str) -> Option<ContentEntry> {
    serde_json::from_str::<serde_json::Value>(line)
        .inspect_err(|e| tracing::trace!(error = %e, "skipping unparseable borg line"))
        .ok()
        .map(|v| content_entry_from_borg_json(&v))
}

/// Runs `borg list --json-lines` for the archive, limited by the borg
/// `patterns`, and parses each line into a [`ContentEntry`], tolerating and
/// skipping unparseable lines. Reads at most `max_entries`. Used to find
/// database manifests.
pub(crate) async fn borg_list_raw_entries(
    env: &HashMap<String, String>,
    borg_repo: &str,
    archive_name: &str,
    patterns: &[String],
    max_entries: usize,
    task_registry: &shared::task_registry::TaskRegistry,
) -> Result<CappedListing<ContentEntry>, ApiError> {
    let listing = BorgListing {
        env,
        borg_repo,
        archive_name,
        patterns,
        task_registry,
    };
    listing
        .read_up_to(max_entries, content_entry_from_borg_line)
        .await
}

/// One archive's `borg list --json-lines`, limited by the borg `patterns`.
#[derive(Clone, Copy)]
pub(crate) struct BorgListing<'a> {
    /// The repository's borg environment.
    pub(crate) env: &'a HashMap<String, String>,
    /// The repository borg lists from.
    pub(crate) borg_repo: &'a str,
    /// The archive to list.
    pub(crate) archive_name: &'a str,
    /// The `--pattern` values, e.g. from [`super::borg_patterns::only_matching`].
    pub(crate) patterns: &'a [String],
    /// Where the running borg is registered.
    pub(crate) task_registry: &'a shared::task_registry::TaskRegistry,
}

/// The entries a [`BorgListing`] read, at most as many as it was asked for.
pub(crate) struct CappedListing<T> {
    /// The entries, in the order borg listed them.
    pub(crate) entries: Vec<T>,
    /// borg had more to list than the cap let in, and was stopped there.
    pub(crate) truncated: bool,
}

impl BorgListing<'_> {
    /// Runs the listing and reads each non-empty line with `parse`, which
    /// skips a line by answering `None`. Once `max_entries` entries are read
    /// and borg lists another, borg is stopped and the listing is
    /// [`CappedListing::truncated`], so a broad pattern never holds the whole
    /// archive in memory.
    ///
    /// # Errors
    ///
    /// Returns an [`ApiError`] if borg cannot be started, its output cannot
    /// be read in time, or it fails.
    pub(crate) async fn read_up_to<T>(
        &self,
        max_entries: usize,
        mut parse: impl FnMut(&str) -> Option<T>,
    ) -> Result<CappedListing<T>, ApiError> {
        const LINE_READ_TIMEOUT: Duration = Duration::from_secs(30);

        let line = command_line(self.env);
        let repo_archive = line.archive(self.borg_repo, self.archive_name);

        // One argument each: on its own, a value such as `-sh:**` reads as
        // another option, and borg refuses the command.
        let patterns: Vec<String> = self
            .patterns
            .iter()
            .map(|pattern| format!("--pattern={pattern}"))
            .collect();

        let mut args: Vec<&str> = vec!["list", "--json-lines", "--lock-wait", LOCK_WAIT_SECS];
        args.extend(patterns.iter().map(String::as_str));
        args.extend_from_slice(&["--", repo_archive.as_str()]);

        let mut child = Borg::new()
            .with_registry(self.task_registry.clone())
            .spawn(&line.args(args), self.env)
            .map_err(ApiError::borg_not_started("failed to spawn borg"))?;

        let no_stdout = || ApiError::Internal("no stdout from borg".to_string());
        let stdout = child.take_stdout().ok_or_else(no_stdout)?;

        let mut lines = BufReader::new(stdout).lines();
        let mut entries: Vec<T> = Vec::new();

        loop {
            let line = tokio::time::timeout(LINE_READ_TIMEOUT, lines.next_line())
                .await
                .map_err(|_| ApiError::Internal("timed out reading borg output".to_string()))?
                .map_err(|e| ApiError::Internal(format!("reading borg output: {e}")))?;

            let Some(line) = line else { break };

            if line.is_empty() {
                continue;
            }
            let Some(entry) = parse(&line) else {
                continue;
            };
            if entries.len() >= max_entries {
                // Dropping the child stops borg; what it has not listed yet
                // is never read.
                return Ok(CappedListing {
                    entries,
                    truncated: true,
                });
            }
            entries.push(entry);
        }

        let status = tokio::time::timeout(Duration::from_secs(10), child.wait())
            .await
            .map_err(|_| ApiError::Internal("borg wait timed out".to_string()))?
            .map_err(|e| ApiError::Internal(format!("borg wait failed: {e}")))?;
        if !status.success() {
            // The fatal error lands at the end of stderr, so the tail the export
            // and extract paths keep is what this needs too.
            let stderr_str = read_stderr_tail(child.take_stderr()).await;
            let code = status.code().unwrap_or(1);
            return Err(classify_borg_error(code, &stderr_str));
        }

        Ok(CappedListing {
            entries,
            truncated: false,
        })
    }
}

#[derive(sqlx::FromRow)]
struct ArchiveIndexStatusRow {
    status: String,
    file_count: Option<i64>,
    error_message: Option<String>,
}

#[utoipa::path(
    get,
    path = "/api/repos/{repo_id}/archives/{archive_name}/index-status",
    tag = "Archives",
    operation_id = "getArchiveIndexStatus",
    params(
        ("repo_id" = i64, Path, description = "Repository ID"),
        ("archive_name" = String, Path, description = "Archive name"),
    ),
    responses(
        (status = 200, description = "Index status", body = ArchiveIndexStatusResponse),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden"),
    )
)]
/// Get the index status for an archive. Why indexing failed is told in full
/// to a user who administers the repositories, and as a known cause without
/// borg's output to anyone else.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn get_archive_index_status(
    State(state): State<AppState>,
    auth: AuthUser,
    AxumPath((repo_id, archive_name)): AxumPath<(i64, String)>,
) -> Result<Json<ArchiveIndexStatusResponse>, ApiError> {
    check_repo_permission(&state.pool, &auth, repo_id, |p| p.can_view).await?;

    let row = sqlx::query_as!(
        ArchiveIndexStatusRow,
        "SELECT j.status, j.file_count, j.error_message FROM archive_index_jobs j JOIN archives a \
         ON a.id = j.archive_id WHERE a.repo_id = $1 AND a.name = $2",
        repo_id,
        archive_name,
    )
    .fetch_optional(&state.pool)
    .await
    .map_err(ApiError::Database)?;

    let sees_detail = administers_every_repo(&state.pool, &auth).await?;
    let response = match row {
        None => ArchiveIndexStatusResponse {
            status: IndexStatus::Pending,
            file_count: None,
            error: None,
        },
        Some(r) => ArchiveIndexStatusResponse {
            status: r
                .status
                .parse()
                .map_err(|_| ApiError::Internal(format!("invalid index status: {}", r.status)))?,
            file_count: r.file_count,
            error: r
                .error_message
                .map(|error| borg_failure::for_reader(error, sees_detail)),
        },
    };

    Ok(Json(response))
}

#[utoipa::path(
    get,
    path = "/api/repos/{repo_id}/archives/{archive_name}/extract",
    tag = "Archives",
    operation_id = "extractFile",
    params(
        ("repo_id" = i64, Path, description = "Repository ID"),
        ("archive_name" = String, Path, description = "Archive name"),
        ("path" = String, Query, description = "File path within the archive to extract"),
    ),
    responses(
        (status = 200, description = "File content stream",
            content_type = "application/octet-stream"),
        (status = 400, description = "Invalid path"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden"),
        (status = 404, description = "Archive not found"),
        (status = 409, description = "Repository is locked by another operation"),
        (status = 429, description = "Too many archive reads are running already"),
        (status = 502, description = "Borg command failed"),
    )
)]
/// Stream a file from an archive as a binary download.
///
/// A borg failure before the first [`EXPORT_HOLD_BACK_BYTES`] of the file were read is
/// returned as the classified borg error; a failure after that aborts the transfer.
///
/// # Errors
///
/// Returns [`ApiError::TooManyRequests`] while too many archive reads are
/// running, or [`ApiError::Internal`] if an internal error occurs.
pub async fn extract_file(
    State(state): State<AppState>,
    auth: AuthUser,
    ip: ClientIp,
    AxumPath((repo_id, archive_name)): AxumPath<(i64, String)>,
    Query(query): Query<ExtractQuery>,
) -> Result<Response, ApiError> {
    check_repo_permission(&state.pool, &auth, repo_id, |p| p.can_extract).await?;
    validate_extract_path(&query.path)?;
    let read = state.archive_reads.admit(auth.user_id, repo_id)?;

    let (borg_repo, env) = get_repo_env(&state.pool, &state.encryption_key, repo_id).await?;

    let repo_archive = command_line(&env).archive(&borg_repo, &archive_name);

    let basename = Path::new(&query.path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("download");
    let content_type = content_type_for_extension(basename);
    // Built before borg starts, from a name the archive supplies.
    let disposition = super::helpers::attachment_disposition(basename);

    // borg keeps the read counted until it has written the whole file.
    let extract = read
        .scope(async {
            stream_extract(
                &Borg::new().with_registry(state.task_registry.clone()),
                &repo_archive,
                &query.path,
                &env,
                &state.task_registry,
            )
        })
        .await?;
    // Recorded before waiting on borg, as a download is: the file is the
    // same data a download of its path returns.
    audit_trail::record(
        &state.pool,
        Actor::new(&auth, ip),
        Some(AuditTarget::Repo(repo_id)),
        AuditEvent::DownloadFiles {
            archive: archive_name,
            paths: vec![query.path.clone()],
            path_count: Some(1),
        },
    )
    .await;
    let body = extract.into_body().await?;

    Ok((
        [
            (header::CONTENT_TYPE, HeaderValue::from_static(content_type)),
            (header::CONTENT_DISPOSITION, disposition),
        ],
        body,
    )
        .into_response())
}

#[cfg(test)]
mod tests {
    use shared::provider::HostProvider;

    use super::*;

    /// The requester of the deletions these tests run.
    const ADMIN: Actor<'static> = Actor {
        user_id: 1,
        username: "admin",
        ip: None,
    };

    /// A deletion that is not forced.
    fn ordinary(archive_name: &str) -> RequestedDeletion {
        RequestedDeletion {
            archive_name: archive_name.to_owned(),
            forced: false,
        }
    }

    #[test]
    fn an_archive_name_is_never_read_as_an_option() {
        assert_eq!(
            delete_archive_args("ssh://b@h/./r", "--repair", false, "60"),
            [
                "delete",
                "--lock-wait",
                "60",
                "--",
                "ssh://b@h/./r::--repair"
            ]
        );
    }

    #[test]
    fn a_forced_deletion_passes_force_once_ahead_of_the_archive() {
        assert_eq!(
            delete_archive_args("ssh://b@h/./r", "a-1", true, "600"),
            [
                "delete",
                "--lock-wait",
                "600",
                "--force",
                "--",
                "ssh://b@h/./r::a-1"
            ]
        );
    }

    #[test]
    fn only_a_crash_on_item_metadata_gets_the_advice() {
        let crash = "line 1109, in delete\nUnpackException: unhashable type: 'dict'".to_owned();
        let advised = with_metadata_advice("a-1", crash.clone());
        assert!(advised.contains("the archive 'a-1'"), "{advised}");
        assert!(advised.ends_with(&crash), "{advised}");

        let locked = "Failed to create/acquire the lock".to_owned();
        assert_eq!(with_metadata_advice("a-1", locked.clone()), locked);
    }

    async fn repo_on(
        pool: &sqlx::PgPool,
        key: &[u8; 32],
        ssh_host: &str,
        provider: Option<HostProvider>,
    ) -> i64 {
        let passphrase = shared::crypto::encrypt_passphrase("pw", key).unwrap();
        db::insert_repo_for_provider(
            pool,
            &db::InsertRepoParams {
                name: ssh_host,
                repo_path: "backups/r",
                ssh_user: "u",
                ssh_host,
                ssh_port: 22,
                passphrase_encrypted: &passphrase,
                compression: "lz4",
                encryption: "repokey",
                owner_id: None,
                sync_schedule: None,
            },
            provider,
        )
        .await
        .unwrap()
        .id
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_provider_host_runs_its_own_borg_and_a_generic_host_runs_plain_borg(
        pool: sqlx::PgPool,
    ) {
        let key = [7u8; 32];
        let rsync = repo_on(&pool, &key, "ab1.rsync.net", Some(HostProvider::RsyncNet)).await;
        let plain = repo_on(&pool, &key, "nas.lan", None).await;

        let (_, env) = get_repo_env(&pool, &key, rsync).await.unwrap();
        assert_eq!(
            env.get("BORG_REMOTE_PATH").map(String::as_str),
            Some("borg14")
        );
        assert_eq!(env.get("BORG_PASSPHRASE").map(String::as_str), Some("pw"));

        let (_, env) = get_repo_env(&pool, &key, plain).await.unwrap();
        assert!(!env.contains_key("BORG_REMOTE_PATH"));
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_deletion_waiting_for_a_repository_that_became_append_only_is_queued(
        pool: sqlx::PgPool,
    ) {
        let repo = db::insert_repo(
            &pool,
            &db::InsertRepoParams {
                name: "turned-append-only",
                repo_path: "/srv/borg/late",
                ssh_user: "late-user",
                ssh_host: "127.0.0.1",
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
        let state =
            crate::test_support::build_test_state(pool.clone(), b"archives-test-key-material");

        // Not append-only yet: the deletion is left for borg to carry out.
        assert!(!queue_if_now_append_only(&state, repo.id, &ordinary("a-1"), ADMIN).await);
        assert_eq!(
            db::append_only::list_pending_deletions(&pool, repo.id)
                .await
                .unwrap()
                .len(),
            0
        );

        // Turned on while it waited for the repository lock.
        db::append_only::upsert_login(&pool, repo.repo_host_id, "late-user")
            .await
            .unwrap();
        assert!(queue_if_now_append_only(&state, repo.id, &ordinary("a-1"), ADMIN).await);
        let queued = db::append_only::list_pending_deletions(&pool, repo.id)
            .await
            .unwrap();
        let [only] = queued.as_slice() else {
            panic!("exactly one deletion is queued: {queued:?}");
        };
        assert_eq!(only.archive_name, "a-1");
        assert_eq!(only.requested_by.as_deref(), Some("admin"));

        // A repository that is gone, or a name the database refuses, leaves the
        // deletion to borg instead of queueing it.
        assert!(
            !queue_if_now_append_only(
                &state,
                repo.id.saturating_add(10_000),
                &ordinary("a-3"),
                ADMIN
            )
            .await
        );
        assert!(!queue_if_now_append_only(&state, repo.id, &ordinary("bad\0name"), ADMIN).await);
        let after: Vec<String> = db::append_only::list_pending_deletions(&pool, repo.id)
            .await
            .unwrap()
            .into_iter()
            .map(|d| d.archive_name)
            .collect();
        assert_eq!(after, vec!["a-1".to_owned()]);

        // And the whole task takes that way out without running borg.
        run_archive_deletion(
            state.clone(),
            repo.id,
            ordinary("a-2"),
            "ssh://unused".to_owned(),
            HashMap::new(),
            AuthUser {
                user_id: 1,
                username: "admin".to_owned(),
                session_id: None,
                token: None,
            },
            ClientIp::default(),
        )
        .await;
        let names: Vec<String> = db::append_only::list_pending_deletions(&pool, repo.id)
            .await
            .unwrap()
            .into_iter()
            .map(|d| d.archive_name)
            .collect();
        assert!(names.contains(&"a-2".to_owned()), "{names:?}");
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn finishing_a_deletion_survives_a_database_that_cannot_be_written(pool: sqlx::PgPool) {
        let state =
            crate::test_support::build_test_state(pool.clone(), b"archives-test-key-material");
        pool.close().await;

        // The deletion has happened on the host; none of the bookkeeping
        // after it may stop the rest, or panic.
        finalize_archive_deletion(&state, 1, &ordinary("a-1"), ADMIN).await;
    }

    #[test]
    fn the_maintenance_rsh_offers_only_the_maintenance_key() {
        let rsh = maintenance_rsh(
            "ssh -o BatchMode=yes",
            std::path::Path::new("/ssh-keys/id_ed25519_maintenance"),
        );
        assert_eq!(
            rsh,
            "ssh -o BatchMode=yes -o IdentityAgent=none -o IdentitiesOnly=yes -i \
             '/ssh-keys/id_ed25519_maintenance'"
        );
    }

    #[test]
    fn the_maintenance_rsh_quotes_a_key_path_with_a_space() {
        let rsh = maintenance_rsh("ssh", std::path::Path::new("/my keys/id"));
        assert!(rsh.ends_with("-i '/my keys/id'"), "{rsh}");
    }

    #[tokio::test]
    async fn stream_export_tar_lz4_registers_its_pump_task_with_the_given_registry() {
        let _gate = crate::borg::acquire_test_binary_gate().await;
        let _guard = crate::borg::override_binary_for_tests(std::path::PathBuf::from("true"));
        let task_registry = shared::task_registry::TaskRegistry::default();
        let borg = Borg::new().with_registry(task_registry.clone());

        let _body = stream_export_tar_lz4(
            &borg,
            "test-repo::archive",
            &[],
            &HashMap::new(),
            &task_registry,
        )
        .expect("stream_export_tar_lz4 failed to spawn");

        assert_eq!(
            task_registry.pending_count(),
            1,
            "the encode-and-wait pump task must be registered synchronously before returning, not \
             just the GracefulChild reaper it may spawn later"
        );
    }

    #[tokio::test]
    async fn spawn_extract_cleanup_registers_its_wait_and_drop_task() {
        let _gate = crate::borg::acquire_test_binary_gate().await;
        let _guard = crate::borg::override_binary_for_tests(std::path::PathBuf::from("true"));
        // A default (unshared) registry backs the child's own `GracefulChild`
        // reaper, isolating that registration from the one under test below.
        let child = Borg::new().spawn(&[] as &[&str], &HashMap::new()).unwrap();
        let (_done_tx, done_rx) = oneshot::channel::<()>();
        let task_registry = shared::task_registry::TaskRegistry::default();

        spawn_extract_cleanup(child, done_rx, &task_registry);

        assert_eq!(
            task_registry.pending_count(),
            1,
            "the wait-and-drop task must be registered synchronously before returning, so \
             shutdown joins it instead of racing its completion untracked"
        );
    }

    /// Runs `stream_export_tar_lz4` against a fake borg that executes `script`.
    async fn export_with_fake_borg(script: &str) -> Result<Body, ApiError> {
        start_fake_export(script).await.0
    }

    /// Like [`export_with_fake_borg`], also returning the registry the export's pump task
    /// is registered with. borg's own `GracefulChild` reaper gets a separate registry, so
    /// joining the returned one doesn't wait out the reaper's kill-escalation delay.
    async fn start_fake_export(
        script: &str,
    ) -> (Result<Body, ApiError>, shared::task_registry::TaskRegistry) {
        let _gate = crate::borg::acquire_test_binary_gate().await;
        let (_borg_dir, _guard) = crate::test_support::install_fake_borg(script).await;

        let task_registry = shared::task_registry::TaskRegistry::default();
        let body = stream_export_tar_lz4(
            &Borg::new(),
            "test-repo::archive",
            &[],
            &HashMap::new(),
            &task_registry,
        )
        .unwrap()
        .into_body()
        .await;
        (body, task_registry)
    }

    fn decompress(compressed: &[u8]) -> Vec<u8> {
        use std::io::Read as _;

        let mut plain = Vec::new();
        lz4_flex::frame::FrameDecoder::new(compressed)
            .read_to_end(&mut plain)
            .unwrap();
        plain
    }

    /// Lists an archive through a fake borg running `script`.
    async fn list_with_fake_borg(script: &str) -> Result<Vec<ContentEntry>, ApiError> {
        let _gate = crate::borg::acquire_test_binary_gate().await;
        let (_borg_dir, _guard) = crate::test_support::install_fake_borg(script).await;
        borg_list_raw_entries(
            &HashMap::new(),
            "test-repo",
            "archive",
            &[],
            usize::MAX,
            &shared::task_registry::TaskRegistry::default(),
        )
        .await
        .map(|listed| listed.entries)
    }

    /// borg separates nothing with blank lines, but a line that is empty
    /// carries no entry, so it is skipped rather than counted as unparseable.
    #[tokio::test]
    async fn blank_lines_in_a_listing_are_skipped() {
        let entries = list_with_fake_borg(concat!(
            "#!/bin/sh\n",
            "echo '{\"type\":\"-\",\"path\":\"etc/hosts\",\"size\":3}'\n",
            "echo\n",
            "echo '{\"type\":\"-\",\"path\":\"etc/fstab\",\"size\":5}'\n",
        ))
        .await
        .unwrap();

        let paths: Vec<&str> = entries.iter().map(|entry| entry.path.as_str()).collect();
        assert_eq!(paths, ["etc/hosts", "etc/fstab"]);
    }

    /// A line that is not JSON is left out; the entries around it are still
    /// listed.
    #[tokio::test]
    async fn an_unreadable_line_in_a_listing_is_skipped() {
        let entries = list_with_fake_borg(concat!(
            "#!/bin/sh\n",
            "echo '{\"type\":\"-\",\"path\":\"etc/hosts\"}'\n",
            "echo 'not json'\n",
            "echo '{\"type\":\"-\",\"path\":\"etc/fstab\"}'\n",
        ))
        .await
        .unwrap();

        let paths: Vec<&str> = entries.iter().map(|entry| entry.path.as_str()).collect();
        assert_eq!(paths, ["etc/hosts", "etc/fstab"]);
    }

    /// A child spawned without a stderr pipe has nothing to report, which
    /// reads as an empty message rather than an error of its own.
    #[tokio::test]
    async fn no_stderr_pipe_reads_as_an_empty_tail() {
        assert_eq!(read_stderr_tail(None).await, "");
    }

    /// A listing borg fails is reported with what borg said on stderr, which
    /// is what tells a missing archive from a broken connection.
    #[tokio::test]
    async fn a_failed_listing_is_classified_by_what_borg_said() {
        let result = list_with_fake_borg(concat!(
            "#!/bin/sh\n",
            "echo 'Archive archive does not exist' >&2\n",
            "exit 2\n",
        ))
        .await;

        assert!(
            matches!(
                result,
                Err(ApiError::NotFound(ref message)) if message.contains("does not exist")
            ),
            "{result:?}"
        );
    }

    #[tokio::test]
    async fn a_successful_export_streams_the_whole_tar_as_a_finished_lz4_frame() {
        let body = export_with_fake_borg("#!/bin/sh\nprintf 'tar contents'\n")
            .await
            .unwrap();

        let compressed = axum::body::to_bytes(body, usize::MAX).await.unwrap();

        assert_eq!(decompress(&compressed), b"tar contents");
    }

    #[tokio::test]
    async fn an_export_that_fails_before_any_output_is_an_error_response() {
        let result = export_with_fake_borg(
            "#!/bin/sh\necho 'Archive test-repo::archive does not exist' >&2\nexit 2\n",
        )
        .await;

        assert!(
            matches!(result, Err(ApiError::NotFound(ref msg)) if msg.contains("does not exist")),
            "expected the classified borg error, got {result:?}"
        );
    }

    #[tokio::test]
    async fn an_export_that_fails_after_small_output_is_an_error_response_not_a_truncated_tar() {
        let result = export_with_fake_borg(
            "#!/bin/sh\nprintf 'partial tar'\necho 'Connection closed by remote host' >&2\nexit \
             2\n",
        )
        .await;

        assert!(
            matches!(result, Err(ApiError::Internal(ref msg)) if msg.contains("Connection closed")),
            "expected borg's failure instead of a 200 with a truncated tar, got {result:?}"
        );
    }

    #[tokio::test]
    async fn an_export_that_fails_mid_stream_aborts_the_body_instead_of_ending_it_cleanly() {
        let body = export_with_fake_borg(
            "#!/bin/sh\nhead -c 1000000 /dev/urandom\necho 'Connection closed by remote host' \
             >&2\nexit 2\n",
        )
        .await
        .unwrap();

        let result = axum::body::to_bytes(body, usize::MAX).await;

        assert!(
            result.is_err(),
            "a borg failure after streaming began must break the transfer, not end it cleanly"
        );
    }

    #[tokio::test]
    async fn a_download_cancelled_mid_stream_stops_the_export() {
        let (body, task_registry) = start_fake_export("#!/bin/sh\nexec cat /dev/urandom\n").await;
        let mut chunks = body.unwrap().into_data_stream();
        assert!(chunks.next().await.is_some_and(|chunk| chunk.is_ok()));

        drop(chunks);

        assert_eq!(
            task_registry.shutdown(Duration::from_secs(20)).await,
            0,
            "the export must stop once the client goes away"
        );
    }

    #[tokio::test]
    async fn a_failed_export_reports_the_end_of_a_long_stderr() {
        let result = export_with_fake_borg(
            "#!/bin/sh\nhead -c 200000 /dev/zero | tr '\\0' 'w' >&2\necho >&2\necho 'Archive \
             test-repo::archive does not exist' >&2\nexit 2\n",
        )
        .await;

        assert!(
            matches!(result, Err(ApiError::NotFound(ref msg))
                if msg.contains("does not exist") && msg.len() <= EXPORT_STDERR_TAIL_BYTES + 64),
            "expected only the tail of stderr, ending in borg's error, got {:?}",
            result.map_err(|e| e.to_string().len())
        );
    }

    /// Runs `stream_extract` against a fake borg that executes `script`.
    async fn extract_with_fake_borg(script: &str) -> Result<Body, ApiError> {
        start_fake_extract(script).await.0
    }

    /// Like [`extract_with_fake_borg`], also returning the registry the extract's cleanup
    /// task is registered with. borg's own `GracefulChild` reaper gets a separate registry,
    /// so joining the returned one doesn't wait out the reaper's kill-escalation delay.
    async fn start_fake_extract(
        script: &str,
    ) -> (Result<Body, ApiError>, shared::task_registry::TaskRegistry) {
        let _gate = crate::borg::acquire_test_binary_gate().await;
        let (_borg_dir, _guard) = crate::test_support::install_fake_borg(script).await;

        let task_registry = shared::task_registry::TaskRegistry::default();
        let body = stream_extract(
            &Borg::new(),
            "test-repo::archive",
            "etc/hosts",
            &HashMap::new(),
            &task_registry,
        )
        .unwrap()
        .into_body()
        .await;
        (body, task_registry)
    }

    /// Runs `stream_extract` against a fake borg that executes `script` and
    /// reads its output with [`BorgDownload::read_capped`].
    async fn read_capped_with_fake_borg(
        script: &str,
        limit: usize,
    ) -> Result<Option<Vec<u8>>, ApiError> {
        let _gate = crate::borg::acquire_test_binary_gate().await;
        let (_borg_dir, _guard) = crate::test_support::install_fake_borg(script).await;
        stream_extract(
            &Borg::new(),
            "test-repo::archive",
            "etc/hosts",
            &HashMap::new(),
            &shared::task_registry::TaskRegistry::default(),
        )
        .unwrap()
        .read_capped(limit)
        .await
    }

    #[tokio::test]
    async fn a_capped_read_returns_output_up_to_the_limit() {
        let contents = read_capped_with_fake_borg("#!/bin/sh\nprintf 'file contents'\n", 13)
            .await
            .unwrap();

        assert_eq!(contents.as_deref(), Some(&b"file contents"[..]));
    }

    #[tokio::test]
    async fn a_capped_read_of_output_past_the_limit_is_none() {
        let contents = read_capped_with_fake_borg("#!/bin/sh\nhead -c 1000000 /dev/zero\n", 1024)
            .await
            .unwrap();

        assert_eq!(contents, None);
    }

    #[tokio::test]
    async fn a_capped_read_of_a_failed_extract_is_the_borg_error() {
        let result = read_capped_with_fake_borg(
            "#!/bin/sh\necho 'Archive test-repo::archive does not exist' >&2\nexit 2\n",
            1024,
        )
        .await;

        assert!(matches!(result, Err(ApiError::NotFound(_))));
    }

    #[tokio::test]
    async fn a_successful_extract_streams_the_whole_file() {
        let body = extract_with_fake_borg("#!/bin/sh\nprintf 'file contents'\n")
            .await
            .unwrap();

        let contents = axum::body::to_bytes(body, usize::MAX).await.unwrap();

        assert_eq!(&contents[..], b"file contents");
    }

    #[tokio::test]
    async fn a_successful_extract_of_a_large_file_streams_all_of_it() {
        let body = extract_with_fake_borg("#!/bin/sh\nhead -c 1000000 /dev/zero\n")
            .await
            .unwrap();

        let contents = axum::body::to_bytes(body, usize::MAX).await.unwrap();

        assert_eq!(contents.len(), 1_000_000);
    }

    #[tokio::test]
    async fn an_extract_with_a_long_stderr_does_not_stall_borg() {
        let body = extract_with_fake_borg(
            "#!/bin/sh\nhead -c 1000000 /dev/zero | tr '\\0' 'w' >&2\nprintf 'file contents'\n",
        )
        .await
        .unwrap();

        let contents = tokio::time::timeout(
            Duration::from_secs(20),
            axum::body::to_bytes(body, usize::MAX),
        )
        .await
        .expect("borg stalled writing to an undrained stderr pipe")
        .unwrap();

        assert_eq!(&contents[..], b"file contents");
    }

    #[tokio::test]
    async fn an_extract_that_fails_before_any_output_is_an_error_response() {
        let result = extract_with_fake_borg(
            "#!/bin/sh\necho 'Archive test-repo::archive does not exist' >&2\nexit 2\n",
        )
        .await;

        assert!(
            matches!(result, Err(ApiError::NotFound(ref msg)) if msg.contains("does not exist")),
            "expected the classified borg error, got {result:?}"
        );
    }

    #[tokio::test]
    async fn an_extract_that_fails_after_small_output_is_an_error_response_not_a_truncated_file() {
        let result = extract_with_fake_borg(
            "#!/bin/sh\nprintf 'partial file'\necho 'Connection closed by remote host' >&2\nexit \
             2\n",
        )
        .await;

        assert!(
            matches!(result, Err(ApiError::Internal(ref msg)) if msg.contains("Connection closed")),
            "expected borg's failure instead of a 200 with a truncated file, got {result:?}"
        );
    }

    #[tokio::test]
    async fn an_extract_that_fails_mid_stream_aborts_the_body_instead_of_ending_it_cleanly() {
        let body = extract_with_fake_borg(
            "#!/bin/sh\nhead -c 1000000 /dev/zero\necho 'Connection closed by remote host' \
             >&2\nexit 2\n",
        )
        .await
        .unwrap();

        let result = axum::body::to_bytes(body, usize::MAX).await;

        assert!(
            result.is_err(),
            "a borg failure after streaming began must break the transfer, not end it cleanly"
        );
    }

    /// The fake borg exits a moment after it closed its stdout, so its outcome is not there
    /// yet when the output ends.
    #[tokio::test]
    async fn an_extract_that_outlasts_the_outcome_wait_ends_cleanly() {
        let body =
            extract_with_fake_borg("#!/bin/sh\nhead -c 1000000 /dev/zero\nexec >&-\nsleep 1\n")
                .await
                .unwrap();

        // Only the jump is paused: borg is a real process, and a paused clock would run
        // ahead of it.
        tokio::time::pause();
        tokio::time::advance(EXTRACT_OUTCOME_WAIT.saturating_mul(2)).await;
        tokio::time::resume();
        let contents = axum::body::to_bytes(body, usize::MAX).await.unwrap();

        assert_eq!(contents.len(), 1_000_000);
    }

    #[tokio::test(start_paused = true)]
    async fn a_borg_that_never_reports_its_outcome_fails_the_extract() {
        let (_outcome_tx, outcome_rx) = oneshot::channel();
        let started = tokio::time::Instant::now();

        let outcome = extract_outcome(outcome_rx).await;

        assert!(
            matches!(outcome, Err(ApiError::Internal(ref msg)) if msg.contains("to exit failed"))
        );
        assert!(started.elapsed() >= EXTRACT_OUTCOME_WAIT);
    }

    #[tokio::test]
    async fn a_cleanup_task_that_ends_without_an_outcome_fails_the_extract() {
        let (outcome_tx, outcome_rx) = oneshot::channel();
        drop(outcome_tx);

        let outcome = extract_outcome(outcome_rx).await;

        assert!(matches!(outcome, Err(ApiError::Internal(ref msg)) if msg.contains("task ended")));
    }

    #[tokio::test]
    async fn the_error_that_breaks_off_a_download_is_logged() {
        let body = extract_with_fake_borg("#!/bin/sh\nhead -c 1000000 /dev/zero\nexit 2\n")
            .await
            .unwrap();

        let logs = crate::test_support::warnings_while(async {
            assert!(axum::body::to_bytes(body, usize::MAX).await.is_err());
        })
        .await;

        assert!(crate::test_support::logged(&logs, "download broke off"));
    }

    #[tokio::test]
    async fn a_download_cancelled_mid_stream_stops_the_extract() {
        let (body, task_registry) = start_fake_extract("#!/bin/sh\nexec cat /dev/zero\n").await;
        let mut chunks = body.unwrap().into_data_stream();
        assert!(chunks.next().await.is_some_and(|chunk| chunk.is_ok()));

        drop(chunks);

        assert_eq!(
            task_registry.shutdown(Duration::from_secs(20)).await,
            0,
            "the extract must stop once the client goes away"
        );
    }

    #[test]
    fn validate_path_rejects_leading_dash() {
        let err = validate_path("-").unwrap_err();
        assert!(err.to_string().contains("must not start with '-'"));
    }

    #[test]
    fn validate_path_rejects_empty() {
        let err = validate_path("").unwrap_err();
        assert!(err.to_string().contains("must not be empty"));
    }

    #[test]
    fn validate_path_rejects_absolute() {
        let err = validate_path("/etc/passwd").unwrap_err();
        assert!(err.to_string().contains("absolute paths not allowed"));
    }

    #[test]
    fn validate_path_rejects_traversal() {
        let err = validate_path("foo/../bar").unwrap_err();
        assert!(err.to_string().contains("path traversal not allowed"));
    }

    #[test]
    fn validate_path_rejects_a_parent_directory_in_any_spelling() {
        for path in [
            "..",
            "../etc",
            "home/..",
            "home/../",
            "home//..//etc",
            "./..",
            "..\\etc",
            "home\\..\\etc",
            "home/..\\etc",
            "home\\..",
        ] {
            let err = validate_path(path).unwrap_err();
            assert!(
                err.to_string().contains("path traversal not allowed"),
                "{path}: {err}"
            );
        }
    }

    #[test]
    fn validate_path_accepts_two_dots_inside_a_name() {
        for path in [
            "docs/notes..txt",
            "a..b/c",
            "..hidden",
            "trailing../x",
            "...",
        ] {
            assert!(validate_path(path).is_ok(), "{path}");
        }
    }

    #[test]
    fn validate_path_rejects_null_bytes() {
        let err = validate_path("foo\0bar").unwrap_err();
        assert!(err.to_string().contains("null bytes not allowed"));
    }

    #[test]
    fn validate_path_accepts_relative() {
        assert!(validate_path("home/user/documents").is_ok());
    }

    #[test]
    fn validate_path_accepts_single_segment() {
        assert!(validate_path("file.txt").is_ok());
    }

    #[test]
    fn validate_path_accepts_nested_relative() {
        assert!(validate_path("a/b/c/d.txt").is_ok());
    }

    #[test]
    fn list_patterns_root_is_wildcard_subtree() {
        let patterns = list_patterns(None);
        assert_eq!(patterns, vec!["+sh:**"]);
    }

    #[test]
    fn list_patterns_simple_dir() {
        let patterns = list_patterns(Some("home"));
        assert_eq!(
            patterns,
            vec![
                "+sh:home",
                "+sh:home/**",
                "+sh:./home",
                "+sh:./home/**",
                "-sh:**"
            ]
        );
    }

    #[test]
    fn list_patterns_nested_dir() {
        let patterns = list_patterns(Some("home/user/docs"));
        assert_eq!(
            patterns,
            vec![
                "+sh:home/user/docs",
                "+sh:home/user/docs/**",
                "+sh:./home/user/docs",
                "+sh:./home/user/docs/**",
                "-sh:**",
            ]
        );
    }

    #[test]
    fn list_patterns_trailing_slash_stripped() {
        let patterns = list_patterns(Some("home/user/"));
        assert_eq!(
            patterns,
            vec![
                "+sh:home/user",
                "+sh:home/user/**",
                "+sh:./home/user",
                "+sh:./home/user/**",
                "-sh:**",
            ]
        );
    }

    /// The immediate children of `prefix` among `entries`.
    fn fold_immediate_children(prefix: &str, entries: Vec<ContentEntry>) -> Vec<ContentEntry> {
        let mut children = ImmediateChildren::of(prefix);
        entries
            .into_iter()
            .filter_map(|entry| children.next(entry))
            .collect()
    }

    fn make_entry(entry_type: &str, path: &str) -> ContentEntry {
        ContentEntry {
            entry_type: entry_type.to_string(),
            path: path.to_string(),
            size: 0,
            mtime: "2024-01-01T00:00:00".to_string(),
            mode: String::new(),
            link: None,
        }
    }

    #[test]
    fn a_borg_json_symlink_carries_its_target_unresolved() {
        let line = serde_json::json!({
            "type": "l",
            "path": "./srv/app/current",
            "size": 0,
            "mtime": "2026-10-25T22:14:00.000000",
            "mode": "lrwxrwxrwx",
            "linktarget": "releases/2026-10-25",
        });

        let entry = content_entry_from_borg_json(&line);

        assert_eq!(entry.path, "srv/app/current");
        assert_eq!(entry.mode, "lrwxrwxrwx");
        assert_eq!(
            entry.link,
            Some(shared::responses::SymlinkTarget {
                target: Some("releases/2026-10-25".to_owned()),
                resolved: shared::responses::LinkResolution::Unknown,
            })
        );
    }

    #[test]
    fn a_borg_json_file_has_no_link() {
        let line = serde_json::json!({
            "type": "-",
            "path": "srv/app/README.md",
            "size": 4800,
            "mtime": "2026-08-19T09:55:00.000000",
            "mode": "-rw-r--r--",
            "linktarget": "",
        });

        let entry = content_entry_from_borg_json(&line);

        assert_eq!(entry.size, 4800);
        assert_eq!(entry.link, None);
    }

    #[test]
    fn fold_synthesises_dir_from_nested_file() {
        // Archive has etc/passwd but no etc/ entry.
        let entries = vec![make_entry("-", "etc/passwd")];
        let result = fold_immediate_children("", entries);
        assert_eq!(result.len(), 1);
        assert_eq!(result.first().unwrap().entry_type, "d");
        assert_eq!(result.first().unwrap().path, "etc");
    }

    #[test]
    fn fold_uses_real_entry_for_immediate_file() {
        let entries = vec![make_entry("-", "file.txt")];
        let result = fold_immediate_children("", entries);
        assert_eq!(result.len(), 1);
        assert_eq!(result.first().unwrap().entry_type, "-");
        assert_eq!(result.first().unwrap().path, "file.txt");
    }

    #[test]
    fn fold_deduplicates_synthesised_dirs() {
        let entries = vec![
            make_entry("-", "etc/passwd"),
            make_entry("-", "etc/hostname"),
        ];
        let result = fold_immediate_children("", entries);
        assert_eq!(result.len(), 1, "etc should appear only once");
        assert_eq!(result.first().unwrap().entry_type, "d");
        assert_eq!(result.first().unwrap().path, "etc");
    }

    #[test]
    fn fold_excludes_deeper_levels() {
        let entries = vec![
            make_entry("d", "home"),
            make_entry("d", "home/user"),
            make_entry("-", "home/user/notes.txt"),
        ];
        let result = fold_immediate_children("", entries);
        assert_eq!(result.len(), 1);
        assert_eq!(result.first().unwrap().path, "home");
        assert_eq!(result.first().unwrap().entry_type, "d");
    }

    #[test]
    fn fold_with_prefix_strips_prefix() {
        let entries = vec![
            make_entry("d", "etc"),
            make_entry("-", "etc/passwd"),
            make_entry("-", "etc/hostname"),
        ];
        let result = fold_immediate_children("etc", entries);
        assert_eq!(result.len(), 2);
        let paths: Vec<&str> = result.iter().map(|e| e.path.as_str()).collect();
        assert!(paths.contains(&"etc/passwd"));
        assert!(paths.contains(&"etc/hostname"));
    }

    #[test]
    fn fold_with_prefix_synthesises_subdir() {
        let entries = vec![make_entry("-", "usr/local/bin/tool")];
        let result = fold_immediate_children("usr", entries);
        assert_eq!(result.len(), 1);
        assert_eq!(result.first().unwrap().entry_type, "d");
        assert_eq!(result.first().unwrap().path, "usr/local");
    }

    #[test]
    fn fold_skips_the_directory_it_lists() {
        let root = fold_immediate_children("", vec![make_entry("d", "")]);
        let etc =
            fold_immediate_children("etc", vec![make_entry("d", "etc"), make_entry("d", "etc/")]);

        assert!(root.is_empty() && etc.is_empty());
    }

    #[test]
    fn fold_handles_dot_slash_prefix_after_normalize() {
        // After normalize_path, "./etc/passwd" becomes "etc/passwd".
        let entries = vec![make_entry("-", "etc/passwd")];
        let result = fold_immediate_children("", entries);
        assert_eq!(result.len(), 1);
        assert_eq!(result.first().unwrap().path, "etc");
    }

    #[test]
    fn a_borg_run_fails_unless_it_exits_with_success_or_a_warning() {
        use std::os::unix::process::ExitStatusExt as _;
        let exited = |code: i32| {
            Ok(std::process::Output {
                status: std::process::ExitStatus::from_raw(code << 8),
                stdout: Vec::new(),
                stderr: b"something broke".to_vec(),
            })
        };

        assert_eq!(borg_run_failure(exited(0)), None);
        assert_eq!(borg_run_failure(exited(1)), None, "exit 1 is a warning");
        assert!(borg_run_failure(exited(2)).is_some());
        assert_eq!(
            borg_run_failure(Err(std::io::Error::other("no such file"))),
            Some("could not run borg: no such file".to_owned())
        );
    }

    #[test]
    fn classify_borg_error_reports_an_unmatched_path_as_not_found() {
        let err = classify_borg_error(1, "Include pattern 'etc/nope' never matched.\n");
        assert!(
            matches!(err, ApiError::NotFound(ref msg) if msg == "path not found in archive"),
            "got {err:?}"
        );
    }

    #[test]
    fn normalize_path_strips_dot_slash_prefix() {
        assert_eq!(normalize_path("./var/www"), "var/www");
    }

    #[test]
    fn normalize_path_bare_dot_becomes_empty() {
        assert_eq!(normalize_path("."), "");
    }

    #[test]
    fn normalize_path_bare_path_unchanged() {
        assert_eq!(normalize_path("home/user"), "home/user");
    }

    #[test]
    fn normalize_path_empty_unchanged() {
        assert_eq!(normalize_path(""), "");
    }

    #[test]
    fn delete_archive_response_serializes_api_contract() {
        let response = DeleteArchiveResponse {
            success: true,
            archive_name: "daily-2026-06-06".to_owned(),
        };

        assert_eq!(
            serde_json::to_value(response).unwrap(),
            serde_json::json!({
                "success": true,
                "archive_name": "daily-2026-06-06",
            })
        );
    }

    #[test]
    fn content_type_matches_supported_download_extensions() {
        let cases = [
            ("notes.txt", "text/plain"),
            ("index.html", "text/html"),
            ("styles.css", "text/css"),
            ("app.js", "application/javascript"),
            ("data.json", "application/json"),
            ("feed.xml", "application/xml"),
            ("manual.pdf", "application/pdf"),
            ("files.zip", "application/zip"),
            ("backup.gz", "application/gzip"),
            ("archive.tar", "application/x-tar"),
            ("image.png", "image/png"),
            ("photo.jpeg", "image/jpeg"),
            ("animation.gif", "image/gif"),
            ("diagram.svg", "image/svg+xml"),
            ("binary", "application/octet-stream"),
        ];

        for (filename, expected) in &cases {
            assert_eq!(content_type_for_extension(filename), *expected);
        }
    }

    #[test]
    fn content_type_names_every_image_the_comparison_shows() {
        for (filename, expected) in [
            ("photo.webp", "image/webp"),
            ("photo.avif", "image/avif"),
            ("scan.bmp", "image/bmp"),
            ("favicon.ico", "image/x-icon"),
        ] {
            assert_eq!(content_type_for_extension(filename), expected);
        }
    }

    /// While an archive's index is still being built, browsing says so rather
    /// than listing the archive with borg.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn browsing_an_archive_still_to_be_indexed_reports_its_index_status(pool: sqlx::PgPool) {
        let state = crate::test_support::build_test_state(pool.clone(), b"browse-while-indexing");
        let (user, repo_id) = crate::test_support::insert_extractor(&state, "browser").await;
        crate::archive_index::ensure_index_job(&pool, repo_id, "nightly")
            .await
            .unwrap();

        let Json(contents) = list_contents(
            State(state),
            user,
            AxumPath((repo_id, "nightly".to_owned())),
            Query(ContentsQuery {
                path: None,
                limit: None,
                offset: None,
            }),
        )
        .await
        .unwrap();

        assert_eq!(contents.index_status, IndexStatus::Pending);
        assert!(contents.entries.is_empty());
    }

    /// A file streamed from an archive is the same data a download of its
    /// path gives, so it is recorded as one, before borg is waited on.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn extracting_a_file_is_audited_as_a_download(pool: sqlx::PgPool) {
        let state = crate::test_support::build_test_state(pool.clone(), b"audit-extract-file");
        let (user, repo_id) = crate::test_support::insert_extractor(&state, "extractor").await;
        let _gate = crate::borg::acquire_test_binary_gate().await;
        let (_borg_dir, _guard) = crate::test_support::install_fake_borg(
            "#!/bin/sh\necho 'Archive repo::nightly does not exist' >&2\nexit 2\n",
        )
        .await;

        let result = extract_file(
            State(state),
            user,
            crate::test_support::TEST_CLIENT_IP,
            AxumPath((repo_id, "nightly".to_owned())),
            Query(ExtractQuery {
                path: "etc/hosts".to_owned(),
            }),
        )
        .await;

        assert!(matches!(result, Err(ApiError::NotFound(_))));
        let entry = crate::test_support::assert_audited(
            &pool,
            "download_files",
            Some(AuditTarget::Repo(repo_id)),
        )
        .await;
        assert_eq!(
            entry.event,
            AuditEvent::DownloadFiles {
                archive: "nightly".to_owned(),
                paths: vec!["etc/hosts".to_owned()],
                path_count: Some(1),
            }
        );
    }

    /// A backed-up file's name cannot change the download header's
    /// parameters or make the header invalid, however odd it is.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_file_with_a_quote_and_a_control_character_in_its_name_downloads(pool: sqlx::PgPool) {
        let state = crate::test_support::build_test_state(pool.clone(), b"extract-odd-name");
        let (user, repo_id) = crate::test_support::insert_extractor(&state, "extractor").await;
        let _gate = crate::borg::acquire_test_binary_gate().await;
        let (_borg_dir, _guard) =
            crate::test_support::install_fake_borg("#!/bin/sh\nprintf 'file contents'\n").await;

        let response = extract_file(
            State(state),
            user,
            crate::test_support::TEST_CLIENT_IP,
            AxumPath((repo_id, "nightly".to_owned())),
            Query(ExtractQuery {
                path: "home/me/a\"; filename=x.exe\x01.png".to_owned(),
            }),
        )
        .await
        .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CONTENT_TYPE], "image/png");
        assert_eq!(
            response.headers()[header::CONTENT_DISPOSITION],
            "attachment; filename=\"a__ filename=x.exe_.png\"; \
             filename*=UTF-8''a%22%3B%20filename%3Dx.exe%01.png"
        );
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(&body[..], b"file contents");
    }

    /// A borg that cannot be started streams nothing, so nothing was
    /// downloaded and nothing is recorded.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_file_borg_cannot_start_to_extract_is_not_audited(pool: sqlx::PgPool) {
        let state = crate::test_support::build_test_state(pool.clone(), b"audit-extract-no-borg");
        let (user, repo_id) = crate::test_support::insert_extractor(&state, "extractor").await;
        let _gate = crate::borg::acquire_test_binary_gate().await;
        let _guard = crate::borg::override_binary_for_tests("/nonexistent/borg".into());

        let result = extract_file(
            State(state),
            user,
            crate::test_support::TEST_CLIENT_IP,
            AxumPath((repo_id, "nightly".to_owned())),
            Query(ExtractQuery {
                path: "etc/hosts".to_owned(),
            }),
        )
        .await;

        assert!(matches!(result, Err(ApiError::Internal(_))));
        assert_eq!(crate::test_support::audit_events(&pool).await, Vec::new());
    }
}
