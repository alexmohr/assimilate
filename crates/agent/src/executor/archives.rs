// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use std::time::Duration;

use shared::{borg::item_metadata, protocol::AgentToServer, restore::RestoreDestination};
use tokio::sync::mpsc;
use tracing::{error, info, warn};

use super::{
    FreeTaskContext, RestoreTaskParams, extract_tally::ExtractTally, send_operation_failed,
    send_outbound, transport::setup_ssh_forward,
};
use crate::{ServerEndpoint, backup::BackupTarget, borg::Borg};

/// Longest one restore may run before borg is stopped. A machine's whole
/// archive can take days over a slow line, so this only ends a borg that hangs
/// for good: a repository connection that dies ends the restore by itself,
/// through ssh's keepalive.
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

pub(super) async fn run_restore_task(
    params: RestoreTaskParams,
    ctx: FreeTaskContext<'_>,
    borg: &Borg,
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

    let target_path = match rules.prepare(&destination).await {
        Ok(path) => path,
        Err(e) => {
            warn!(repo_id = ?repo_id, "refusing a restore: {e}");
            send_operation_failed(outbound_tx, request_id, e.to_string()).await;
            return;
        }
    };

    let _ssh_forward = setup_ssh_forward(&mut target, hostname, server).await;
    let env_vars = crate::backup::borg_env(&target);

    let mut args = restore_args(&archive_name, &paths);
    // Makes borg name each item it extracts, for the restore's count.
    args.insert(1, "--list".to_owned());
    let mut extracted = ExtractTally::default();

    let path_count = paths.len();
    info!(
        repo_id = ?repo_id,
        archive = %archive_name,
        paths = path_count,
        destination = %destination,
        "running borg extract"
    );

    let output = match tokio::time::timeout(
        RESTORE_TIME_LIMIT,
        borg.run_in_dir_watched(&args, &env_vars, &target_path, |line| {
            extracted.observe(line)
        }),
    )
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
            send_operation_failed(outbound_tx, request_id, "borg extract timed out".to_owned())
                .await;
            return;
        }
    };

    let exit_code = output.status.code().unwrap_or(-1);
    if exit_code != 0 && exit_code != 1 {
        let stderr = String::from_utf8_lossy(&output.stderr);
        error!(repo_id = ?repo_id, exit_code, stderr = %stderr, "borg extract failed");
        let msg = AgentToServer::RestoreCompleted {
            request_id,
            success: false,
            files_restored: 0,
            error_message: Some(format!("borg extract failed (exit {exit_code}): {stderr}")),
        };
        send_outbound(outbound_tx, msg).await;
        return;
    }

    if exit_code == 1 {
        let stderr = String::from_utf8_lossy(&output.stderr);
        warn!(
            repo_id = ?repo_id,
            "{}",
            crate::backup::warning_status_log("extract", exit_code, &stderr)
        );
    }

    let files_restored = extracted.files();

    info!(repo_id = ?repo_id, files_restored, "borg extract completed");

    let msg = AgentToServer::RestoreCompleted {
        request_id,
        success: true,
        files_restored,
        error_message: None,
    };
    send_outbound(outbound_tx, msg).await;
}

pub(super) fn restore_args(archive_name: &str, paths: &[String]) -> Vec<String> {
    let archive_spec = format!("::{archive_name}");
    Borg::args_with_positional(&["extract", "--log-json", &archive_spec], paths)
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
        let args = vec![
            "delete".to_owned(),
            "--lock-wait".to_owned(),
            "600".to_owned(),
            "--".to_owned(),
            format!("::{archive_name}"),
        ];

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
