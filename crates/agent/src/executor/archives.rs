// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use std::time::Duration;

use shared::{
    borg::{CommandLine, item_metadata},
    protocol::AgentToServer,
    restore::RestoreDestination,
    types::RepoId,
};
use tokio::{
    sync::mpsc,
    time::{Instant, timeout_at},
};
use tracing::{error, info, warn};

use super::{
    FreeTaskContext, RestoreTaskParams,
    extract_tally::{ExtractTally, incomplete_because},
    original_places::{Drives, Extract},
    send_operation_failed, send_outbound, staged_restore,
    transport::setup_ssh_forward,
};
use crate::{ServerEndpoint, backup::BackupTarget, borg::Borg};

/// Longest one restore may run, all its borg runs together, before borg is
/// stopped. A machine's whole archive can take days over a slow line, so this
/// only ends a borg that hangs for good: a repository connection that dies
/// ends the restore by itself, through ssh's keepalive.
const RESTORE_TIME_LIMIT: Duration = Duration::from_hours(7 * 24);

/// The restore's destination, checked again on the agent before anything is
/// written to its own filesystem (the server checked it before recording the
/// restore), now also against this host's own idea of an absolute path: a
/// Windows drive path is refused anywhere but on Windows. `None` once the
/// server has been told why it was refused.
async fn checked_destination(
    target_path: &str,
    outbound_tx: &mpsc::Sender<AgentToServer>,
    request_id: &str,
) -> Option<RestoreDestination> {
    let refusal = match RestoreDestination::try_from(target_path) {
        Ok(destination) if destination.is_rooted_here() => return Some(destination),
        Ok(_) => "the destination is not an absolute path on this host".to_owned(),
        Err(e) => e.to_string(),
    };
    send_operation_failed(
        outbound_tx,
        request_id.to_owned(),
        format!("refusing to restore to {target_path:?}: {refusal}"),
    )
    .await;
    None
}

/// Why a restore did not finish.
enum RestoreFailure {
    /// borg did not run to an end: it was not started, or was stopped.
    NotRun(String),
    /// `borg extract` ended with an error.
    Extract(String),
}

impl RestoreFailure {
    /// This failure of the `failed`-th of `extracts`, with what became of the
    /// other drives: those before it are restored, but for the `problems`, and
    /// that is not undone.
    fn among(self, extracts: &[Extract], failed: usize, problems: &[String]) -> Self {
        let (done, rest) = extracts.split_at(failed);
        let (this, left) = rest.split_at(rest.len().min(1));
        if done.is_empty() && left.is_empty() {
            return self;
        }
        let but =
            incomplete_because(problems).map_or_else(String::new, |why| format!(", but {why}"));
        let describe = |error: String| {
            format!(
                "drive {} was not fully restored: {}\nrestored before that: {}{but}\nnot \
                 restored: {}",
                drives_of(this),
                error.trim_end(),
                drives_of(done),
                drives_of(left)
            )
        };
        match self {
            Self::NotRun(error) => Self::NotRun(describe(error)),
            Self::Extract(error) => Self::Extract(describe(error)),
        }
    }

    fn message(self, request_id: String) -> AgentToServer {
        match self {
            Self::NotRun(error) => AgentToServer::OperationFailed { request_id, error },
            Self::Extract(error) => AgentToServer::RestoreCompleted {
                request_id,
                success: false,
                files_restored: 0,
                error_message: Some(error),
            },
        }
    }
}

/// The drives `extracts` restore to, in words: `C:, D:`.
fn drives_of(extracts: &[Extract]) -> String {
    let drives = extracts.iter().filter_map(|extract| extract.drive);
    let drives: Vec<String> = drives.map(|letter| format!("{letter}:")).collect();
    if drives.is_empty() {
        return "no drive".to_owned();
    }
    drives.join(", ")
}

pub(super) async fn run_restore_task(
    params: RestoreTaskParams,
    ctx: FreeTaskContext<'_>,
    borg: &Borg,
) {
    let restoring = restore_files(params, ctx, borg, Drives::of_this_host());
    // Boxed, as every message the agent handles would hold its size.
    Box::pin(restoring).await;
}

/// Runs a restore on a host with `drives`, if it has drive letters.
pub(super) async fn restore_files(
    params: RestoreTaskParams,
    ctx: FreeTaskContext<'_>,
    borg: &Borg,
    drives: Option<Drives>,
) {
    let RestoreTaskParams {
        rules,
        repo_id,
        mut target,
        archive_name,
        paths,
        target_path,
        request_id,
    } = params;

    let FreeTaskContext {
        hostname,
        server,
        outbound_tx,
    } = ctx;

    let Some(destination) = checked_destination(&target_path, outbound_tx, &request_id).await
    else {
        return;
    };

    let dir = match rules.prepare(&destination).await {
        Ok(path) => path,
        Err(e) => {
            warn!(repo_id = ?repo_id, "refusing a restore: {e}");
            send_operation_failed(outbound_tx, request_id, e.to_string()).await;
            return;
        }
    };

    let _ssh_forward = setup_ssh_forward(&mut target, hostname, server).await;
    let env_vars = crate::backup::borg_env(&target);

    let start = Instant::now();
    let deadline = start.checked_add(RESTORE_TIME_LIMIT).unwrap_or(start);
    let restoring = async {
        let extracts = if let Some(drives) = drives.filter(|_| destination.is_original()) {
            let planning = drives.extracts(&rules, &archive_name, paths, borg, &env_vars);
            timeout_at(deadline, planning)
                .await
                .unwrap_or_else(|_| Err("borg list timed out".to_owned()))
                .map_err(RestoreFailure::NotRun)?
        } else {
            vec![Extract {
                dir,
                paths,
                drive: None,
            }]
        };
        for extract in &extracts {
            let checking = staged_restore::check(
                &rules,
                &extract.dir,
                (&archive_name, &extract.paths),
                borg,
                &env_vars,
            );
            timeout_at(deadline, checking)
                .await
                .unwrap_or_else(|_| Err("borg list timed out".to_owned()))
                .map_err(RestoreFailure::NotRun)?;
        }
        let mut files_restored: u64 = 0;
        let mut problems = Vec::new();
        for (index, extract) in extracts.iter().enumerate() {
            let extracted = run_extract(repo_id, &archive_name, extract, borg, &env_vars, deadline)
                .await
                .map_err(|failure| failure.among(&extracts, index, &problems))?;
            problems.extend(extracted.problems());
            files_restored = files_restored.saturating_add(extracted.files());
        }
        Ok::<_, RestoreFailure>((files_restored, problems))
    };

    let msg = match restoring.await {
        Ok((files, problems)) => restore_ended(repo_id, request_id, files, &problems),
        Err(failure) => failure.message(request_id),
    };
    send_outbound(outbound_tx, msg).await;
}

/// Runs one `borg extract` of a restore, and returns what it restored.
async fn run_extract(
    repo_id: RepoId,
    archive_name: &str,
    extract: &Extract,
    borg: &Borg,
    env_vars: &[(String, String)],
    deadline: Instant,
) -> Result<ExtractTally, RestoreFailure> {
    let not_run =
        |e: std::io::Error| RestoreFailure::NotRun(format!("failed to execute borg: {e}"));
    let line = CommandLine::of(env_vars).map_err(not_run)?;
    let mut args = restore_args_for(line, archive_name, &extract.paths);
    // Makes borg name each item it extracts, for the restore's count.
    args.insert(1, "--list".to_owned());
    let mut extracted = ExtractTally::default();
    if extract.drive.is_some() {
        args.insert(2, "--strip-components=1".to_owned());
        extracted = ExtractTally::without_first_folder();
    }
    let mut extracted = extracted.asked_for(&extract.paths).listed_by(line);
    let args = line.args(args);

    let path_count = extract.paths.len();
    let destination = extract.dir.display();
    info!(
        repo_id = ?repo_id,
        archive = %archive_name,
        paths = path_count,
        destination = %destination,
        "running borg extract"
    );

    let running = borg.run_in_dir_watched(&args, env_vars, &extract.dir, |line| {
        extracted.observe(line)
    });
    let output = timeout_at(deadline, running)
        .await
        .map_err(|_| RestoreFailure::NotRun("borg extract timed out".to_owned()))?
        .map_err(not_run)?;

    let exit_code = output.status.code().unwrap_or(-1);
    let stderr = String::from_utf8_lossy(&output.stderr);
    if exit_code != 0 && exit_code != 1 {
        error!(repo_id = ?repo_id, exit_code, stderr = %stderr, "borg extract failed");
        return Err(RestoreFailure::Extract(format!(
            "borg extract failed (exit {exit_code}): {stderr}"
        )));
    }

    if exit_code == 1 {
        let warning = crate::backup::warning_status_log("extract", exit_code, &stderr);
        warn!(repo_id = ?repo_id, "{warning}");
    }
    Ok(extracted)
}

/// The answer to a restore whose borg finished: failed if there were
/// `problems`, though the rest is restored then.
fn restore_ended(
    repo_id: RepoId,
    request_id: String,
    files_restored: u64,
    problems: &[String],
) -> AgentToServer {
    let incomplete = incomplete_because(problems);
    if let Some(problem) = &incomplete {
        error!(repo_id = ?repo_id, files_restored, "{problem}");
    } else {
        info!(repo_id = ?repo_id, files_restored, "borg extract completed");
    }
    AgentToServer::RestoreCompleted {
        request_id,
        success: incomplete.is_none(),
        files_restored,
        error_message: incomplete
            .map(|problem| format!("{problem}\nFiles restored whole: {files_restored}")),
    }
}

#[cfg(test)]
pub(super) fn restore_args(archive_name: &str, paths: &[String]) -> Vec<String> {
    restore_args_for(CommandLine::V1, archive_name, paths)
}

fn restore_args_for(line: CommandLine, archive_name: &str, paths: &[String]) -> Vec<String> {
    let archive_spec = line.archive("", archive_name);
    let flags = [
        ["extract", "--log-json"].as_slice(),
        line.into_used_folder(),
        &[&archive_spec],
    ];
    Borg::args_with_positional(&flags.concat(), paths)
}

pub(super) async fn run_delete_archives_task(
    mut target: BackupTarget,
    archive_names: Vec<String>,
    ssh_params: (&str, &ServerEndpoint),
    request_id: String,
    borg: &Borg,
    outbound_tx: &mpsc::Sender<AgentToServer>,
) {
    let (hostname, server) = ssh_params;
    let _ssh_forward = setup_ssh_forward(&mut target, hostname, server).await;

    let env_vars = crate::backup::borg_env(&target);
    let mut deleted_count: u32 = 0;

    for archive_name in &archive_names {
        let args = target.borg().args([
            "delete".to_owned(),
            "--lock-wait".to_owned(),
            "600".to_owned(),
            "--".to_owned(),
            target.borg().archive("", archive_name),
        ]);

        info!(archive = %archive_name, "running borg delete");

        let output =
            match tokio::time::timeout(Duration::from_mins(10), borg.run(&args, &env_vars)).await {
                Ok(Ok(out)) => out,
                Ok(Err(e)) => {
                    let msg = AgentToServer::DeleteArchivesResult {
                        request_id,
                        success: false,
                        deleted_count,
                        error_message: Some(format!(
                            "failed to execute borg delete for {archive_name}: {e}"
                        )),
                    };
                    send_outbound(outbound_tx, msg).await;
                    return;
                }
                Err(_) => {
                    let msg = AgentToServer::DeleteArchivesResult {
                        request_id,
                        success: false,
                        deleted_count,
                        error_message: Some(format!("borg delete timed out for {archive_name}")),
                    };
                    send_outbound(outbound_tx, msg).await;
                    return;
                }
            };

        let exit_code = output.status.code().unwrap_or(-1);
        if exit_code != 0 && exit_code != 1 {
            let stderr = String::from_utf8_lossy(&output.stderr);
            error!(archive = %archive_name, exit_code, stderr = %stderr, "borg delete failed");
            let failure =
                format!("borg delete failed for {archive_name} (exit {exit_code}): {stderr}");
            let msg = AgentToServer::DeleteArchivesResult {
                request_id,
                success: false,
                deleted_count,
                error_message: Some(if item_metadata::crashed_on(&stderr) {
                    format!("{}\n{failure}", item_metadata::advice(Some(archive_name)))
                } else {
                    failure
                }),
            };
            send_outbound(outbound_tx, msg).await;
            return;
        }

        deleted_count = deleted_count.saturating_add(1);
    }

    info!(deleted_count, "borg delete archives completed");

    let msg = AgentToServer::DeleteArchivesResult {
        request_id,
        success: true,
        deleted_count,
        error_message: None,
    };
    send_outbound(outbound_tx, msg).await;
}
