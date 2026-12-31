// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use std::time::Duration;

use futures_util::StreamExt as _;
use shared::{borg::CommandLine, protocol::AgentToServer, time::Timestamp, types::DryRunFile};
use tokio::sync::mpsc;
use tracing::{error, info};

use super::{
    DryRunTaskParams, FreeTaskContext, send_operation_failed, send_outbound,
    transport::setup_ssh_forward,
};
use crate::{
    backup::{
        SKIP_MARKED_FOLDERS,
        include_descent::{Rules, Selection},
    },
    borg::Borg,
};

/// How many files are measured at once.
const MEASURED_AT_ONCE: usize = 32;

/// What `borg create --list` says it does with an item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ItemStatus {
    BackedUp,
    /// An exclude pattern or a marked folder leaves it out.
    Excluded,
    /// borg could not read it.
    Unreadable,
}

impl From<&str> for ItemStatus {
    fn from(status: &str) -> Self {
        match status {
            "x" => Self::Excluded,
            "E" => Self::Unreadable,
            _ => Self::BackedUp,
        }
    }
}

impl ItemStatus {
    /// What the borg that takes `line` means by `status` in a dry run. Borg 2
    /// marks with `-` what it leaves out, borg 1.x what it would back up.
    fn told_by(line: CommandLine, status: &str) -> Self {
        match (line, status) {
            (CommandLine::V2, "-") => Self::Excluded,
            (CommandLine::V1 | CommandLine::V2, _) => Self::from(status),
        }
    }
}

/// `files` with the size each has now, and their total. Only regular files
/// hold data: folders, links and whatever is already gone count as empty.
async fn measured(files: Vec<DryRunFile>) -> (Vec<DryRunFile>, i64) {
    let files: Vec<DryRunFile> = futures_util::stream::iter(files)
        .map(|file| async move {
            let size = tokio::fs::symlink_metadata(&file.path)
                .await
                .ok()
                .filter(std::fs::Metadata::is_file)
                .map_or(0, |metadata| metadata.len());
            DryRunFile {
                size: i64::try_from(size).unwrap_or(i64::MAX),
                ..file
            }
        })
        .buffered(MEASURED_AT_ONCE)
        .collect()
        .await;
    let total = files
        .iter()
        .fold(0i64, |total, file| total.saturating_add(file.size));
    (files, total)
}

/// What was `written`, or `None` once an `OperationFailed` said why `what`
/// could not be.
pub(super) async fn written_or_reported<T>(
    written: std::io::Result<T>,
    what: &str,
    request_id: &str,
    outbound_tx: &mpsc::Sender<AgentToServer>,
) -> Option<T> {
    match written {
        Ok(written) => Some(written),
        Err(e) => {
            let error = format!("failed to write {what} file: {e}");
            send_operation_failed(outbound_tx, request_id.to_owned(), error).await;
            None
        }
    }
}

/// Writes the exclude and (when present) include patterns files a dry-run
/// preview needs, reporting `OperationFailed` and returning `None` if either
/// write fails.
pub(super) async fn write_dry_run_pattern_files(
    exclude_patterns: &[String],
    include_patterns: &[String],
    request_id: &str,
    outbound_tx: &mpsc::Sender<AgentToServer>,
) -> Option<(tempfile::NamedTempFile, Option<tempfile::NamedTempFile>)> {
    let exclude = shared::borg::env::write_exclude_file(exclude_patterns);
    let exclude = written_or_reported(exclude, "exclude", request_id, outbound_tx).await?;
    let include = shared::borg::env::write_include_patterns_file(include_patterns);
    let include = written_or_reported(include, "include patterns", request_id, outbound_tx).await?;
    Some((exclude, include))
}

/// Like [`write_dry_run_pattern_files`], with what the backup adds to them
/// for borg to reach the includes.
async fn write_dry_run_rules(
    rules: &Rules,
    include_patterns: &[String],
    request_id: &str,
    outbound_tx: &mpsc::Sender<AgentToServer>,
) -> Option<(tempfile::NamedTempFile, Option<tempfile::NamedTempFile>)> {
    let files =
        write_dry_run_pattern_files(&rules.excludes, include_patterns, request_id, outbound_tx)
            .await?;
    let appended = rules.append_to(files.1.as_ref());
    written_or_reported(appended, "include patterns", request_id, outbound_tx).await?;
    Some(files)
}

/// Builds the `borg create --dry-run` flags, placing `--patterns-from`
/// (when include patterns exist) before `--exclude-from`: borg tests
/// patterns in the order given on the command line, first match wins, so an
/// include there rescues a path a later, broader exclude would otherwise
/// drop.
pub(super) fn dry_run_create_args<'a>(
    archive_spec: &'a str,
    include_file_path: Option<&'a str>,
    exclude_file_path: &'a str,
) -> Vec<&'a str> {
    let mut flags: Vec<&str> = vec!["create", "--dry-run", "--list", "--log-json"];
    if let Some(include_file_path) = include_file_path {
        flags.push("--patterns-from");
        flags.push(include_file_path);
    }
    flags.push("--exclude-from");
    flags.push(exclude_file_path);
    flags.push(archive_spec);
    flags
}

pub(super) async fn run_dry_run_task(
    params: DryRunTaskParams,
    ctx: FreeTaskContext<'_>,
    borg: &Borg,
) {
    let DryRunTaskParams {
        repo_id,
        mut target,
        backup_sources,
        exclude_patterns,
        include_patterns,
        request_id,
    } = params;

    let FreeTaskContext {
        hostname,
        server,
        outbound_tx,
    } = ctx;

    let _ssh_forward = setup_ssh_forward(&mut target, hostname, server).await;

    let rules = Rules::new(Selection {
        includes: &include_patterns,
        excludes: exclude_patterns,
        kept_out: &target.kept_out,
        sources: &backup_sources,
    });
    let Some((exclude_file, include_file)) =
        write_dry_run_rules(&rules, &include_patterns, &request_id, outbound_tx).await
    else {
        return;
    };

    let timestamp = Timestamp::now().unix_secs();
    let line = target.borg();
    let archive_spec = line.new_archive(&format!("{hostname}-dryrun-{timestamp}"));

    let env_vars = crate::backup::borg_env(&target);

    let include_file_path = include_file
        .as_ref()
        .map(|f| f.path().to_string_lossy().into_owned());
    let exclude_file_path = exclude_file.path().to_string_lossy().into_owned();

    let mut flags = dry_run_create_args(
        &archive_spec,
        include_file_path.as_deref(),
        &exclude_file_path,
    );
    flags.splice(1..1, SKIP_MARKED_FOLDERS);
    let args = line.args(Borg::args_with_positional(&flags, &backup_sources));

    info!(repo_id = ?repo_id, "running borg create --dry-run");

    let output =
        match tokio::time::timeout(Duration::from_mins(10), borg.run_listing(&args, &env_vars))
            .await
        {
            Ok(Ok(out)) => out,
            Ok(Err(e)) => {
                send_operation_failed(
                    outbound_tx,
                    request_id,
                    format!("failed to execute borg: {e}"),
                )
                .await;
                return;
            }
            Err(_) => {
                send_operation_failed(outbound_tx, request_id, "borg dry-run timed out".to_owned())
                    .await;
                return;
            }
        };

    let exit_code = output.status.code().unwrap_or(-1);
    if exit_code != 0 && exit_code != 1 {
        let stderr = String::from_utf8_lossy(&output.stderr);
        error!(repo_id = ?repo_id, exit_code, stderr = %stderr, "borg dry-run failed");
        send_operation_failed(
            outbound_tx,
            request_id,
            format!("borg dry-run failed (exit {exit_code}): {stderr}"),
        )
        .await;
        return;
    }

    let stderr = String::from_utf8_lossy(&output.stderr);
    // borg counts no bytes in a dry run.
    let (files, _) = parse_dry_run_output_of(line, &stderr);
    let (files, total_size) = measured(files).await;

    info!(repo_id = ?repo_id, file_count = files.len(), total_size, "borg dry-run completed");

    let msg = AgentToServer::DryRunResult {
        request_id,
        files,
        total_size,
        error_message: None,
    };
    send_outbound(outbound_tx, msg).await;
}

#[cfg(test)]
pub(super) fn parse_dry_run_output(stderr: &str) -> (Vec<DryRunFile>, i64) {
    parse_dry_run_output_of(CommandLine::V1, stderr)
}

fn parse_dry_run_output_of(line: CommandLine, stderr: &str) -> (Vec<DryRunFile>, i64) {
    let mut files = Vec::new();
    let mut total_size: i64 = 0;

    for record in stderr.lines() {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(record) else {
            continue;
        };

        let event_type = value.get("type").and_then(serde_json::Value::as_str);

        match event_type {
            Some("file_status") => {
                let Some(path) = value.get("path").and_then(serde_json::Value::as_str) else {
                    continue;
                };
                let status = value.get("status").and_then(serde_json::Value::as_str);
                match status.map_or(ItemStatus::BackedUp, |status| {
                    ItemStatus::told_by(line, status)
                }) {
                    ItemStatus::BackedUp => {}
                    ItemStatus::Excluded | ItemStatus::Unreadable => continue,
                }
                files.push(DryRunFile {
                    path: path.to_owned(),
                    size: 0,
                });
            }
            Some("archive_progress") => {
                if let Some(size) = value
                    .get("original_size")
                    .and_then(serde_json::Value::as_i64)
                {
                    total_size = size;
                }
            }
            Some(_) | None => {}
        }
    }

    (files, total_size)
}

#[cfg(test)]
#[cfg(unix)]
mod tests;
