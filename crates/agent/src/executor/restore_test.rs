// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Proves that an archive restores: extracts a sample of its files into a
//! private directory, compares them with the archive, and deletes them.
//!
//! The files are only ever data here. They land below a directory nobody but
//! the agent can open, never at their own paths, and nothing runs them.

use std::path::Path;

use shared::{
    borg::{
        CommandLine, RepoHold, WrittenArgs,
        log_json::{BorgLogLine, BorgMsgId, parse_diagnostics, stderr_lines, truncate_chars},
    },
    protocol::AgentToServer,
    restore_test::{RESTORE_TEST_TIMEOUT, RestoreTestReport, RestoreTestRequest},
};
use tokio::{sync::mpsc, time::Instant};
use tracing::{info, warn};

pub(super) use self::place::TestPlaces;
use self::{
    compare::{LIST_FORMAT, Listing, compare},
    place::TestDir,
};
use super::{
    Executor, FreeTaskContext, RepoOperationKey, send_operation_failed, send_outbound,
    staged_restore, transport::setup_ssh_forward,
};
use crate::{
    backup::{BackupTarget, describe_borg_failure},
    borg::Borg,
    host_policy::RestoreRules,
};

mod compare;
mod place;

/// How much of borg's error a failed test keeps.
const MAX_ERROR_CHARS: usize = 1000;

/// One restore test, from the moment the agent was asked for it.
struct RestoreTestJob {
    request: RestoreTestRequest,
    target: BackupTarget,
    /// Where the host lets files be restored.
    rules: RestoreRules,
    places: TestPlaces,
    /// Counted from the request, waiting for the repository included, so the
    /// agent is done before the server stops waiting.
    deadline: Instant,
}

impl Executor {
    pub(super) async fn handle_restore_test(
        &self,
        request: RestoreTestRequest,
        outbound_tx: &mpsc::Sender<AgentToServer>,
    ) {
        let deadline = deadline_from(Instant::now());
        let repo_id = request.repo_id;
        if let Err(refusal) = request.validate() {
            warn!(repo_id = ?repo_id, %refusal, "refusing a restore test");
            send_operation_failed(outbound_tx, request.request_id, refusal.to_string()).await;
            return;
        }
        let Some((target, hostname)) = self
            .request_target(repo_id, &request.request_id, "restore test", outbound_tx)
            .await
        else {
            return;
        };
        let repo_key = RepoOperationKey::from_backup_target(&target);
        let ctx = self.owned_task_context(hostname, outbound_tx);
        let job = RestoreTestJob {
            request,
            target,
            rules: self.limits.restore.clone(),
            places: self.restore_tests.clone(),
            deadline,
        };
        info!(repo_id = ?repo_id, repo = %repo_key.repo_url(), "queued a restore test");
        self.spawn_queued(repo_id, repo_key, async move {
            Box::pin(job.run(ctx.borrowed(), &ctx.borg)).await;
        })
        .await;
    }

    /// `target`, with the directories of restore tests kept out of its
    /// backup.
    pub(super) async fn leave_out_restore_tests(&self, mut target: BackupTarget) -> BackupTarget {
        target.keep_out(self.restore_tests.exclude_patterns().await);
        target
    }
}

/// When a test asked for at `start` has to be over.
fn deadline_from(start: Instant) -> Instant {
    start.checked_add(RESTORE_TEST_TIMEOUT).unwrap_or(start)
}

impl RestoreTestJob {
    async fn run(self, ctx: FreeTaskContext<'_>, borg: &Borg) {
        let request_id = self.request.request_id.clone();
        let repo_id = self.request.repo_id;
        match self.test(ctx.hostname, ctx.server, borg).await {
            Ok(report) => {
                let (files, failure) = (report.files_verified, report.failure.as_deref());
                info!(repo_id = ?repo_id, files, failure, "restore test finished");
                send_outbound(
                    ctx.outbound_tx,
                    AgentToServer::RestoreTestCompleted { request_id, report },
                )
                .await;
            }
            Err(error) => {
                warn!(repo_id = ?repo_id, %error, "a restore test could not be carried out");
                send_operation_failed(ctx.outbound_tx, request_id, error).await;
            }
        }
    }

    /// Extracts and compares the sample, or says why neither was possible.
    /// Whatever the outcome, the extracted files are gone when this returns.
    async fn test(
        self,
        hostname: &str,
        server: &crate::ServerEndpoint,
        borg: &Borg,
    ) -> Result<RestoreTestReport, String> {
        let Self {
            request,
            mut target,
            rules,
            places,
            deadline,
        } = self;
        let dir: TestDir = places
            .create(&rules, request.total_bytes())
            .await
            .map_err(|e| e.to_string())?;
        // A borg that was stopped still writes until it has exited, so the
        // directory is only removed after that.
        let (hold, borg_gone) = RepoHold::watched();
        let tested = tokio::time::timeout_at(
            deadline,
            hold.scope(async {
                let _ssh_forward = setup_ssh_forward(&mut target, hostname, server).await;
                let mut env = crate::backup::borg_env(&target);
                // The archive's times are read as UTC below.
                env.push(("TZ".to_owned(), "UTC".to_owned()));
                staged_restore::check(
                    &rules,
                    dir.path(),
                    (&request.archive_name, &sample_patterns(&request)),
                    borg,
                    &env,
                )
                .await?;
                extract_and_compare(&request, borg, &env, dir.path()).await
            }),
        )
        .await;
        borg_gone.wait().await;
        dir.remove().await;
        tested.unwrap_or_else(|_| {
            let minutes = RESTORE_TEST_TIMEOUT.as_secs() / 60;
            Err(format!(
                "the restore test took longer than {minutes} minutes"
            ))
        })
    }
}

pub(super) async fn extract_and_compare(
    request: &RestoreTestRequest,
    borg: &Borg,
    env: &[(String, String)],
    dir: &Path,
) -> Result<RestoreTestReport, String> {
    let failed_to_run = |e: std::io::Error| format!("failed to execute borg: {e}");
    let line = CommandLine::of(env).map_err(failed_to_run)?;
    let extract = with_sample(
        line,
        &[
            "extract",
            "--log-json",
            "--lock-wait",
            "600",
            // None of these are compared, and an immutable flag would keep
            // the file from being deleted again.
            "--noflags",
            "--noacls",
            "--noxattrs",
        ],
        request,
    );
    let extracted = borg
        .run_in_dir(&extract, env, dir)
        .await
        .map_err(failed_to_run)?;
    let mut warnings = None;
    match BorgEnd::of(&extracted) {
        BorgEnd::Done => {}
        BorgEnd::Warned(said) => warnings = Some(said),
        BorgEnd::Failed(said) => return Ok(failed(format!("borg could not extract: {said}"))),
        BorgEnd::Interrupted(said) => return Err(said),
    }

    let list = with_sample(
        line,
        &[
            "list",
            "--log-json",
            "--lock-wait",
            "600",
            "--json-lines",
            "--format",
            LIST_FORMAT,
        ],
        request,
    );
    let listed = borg
        .run_in_dir(&list, env, dir)
        .await
        .map_err(failed_to_run)?;
    match BorgEnd::of(&listed) {
        BorgEnd::Done | BorgEnd::Warned(_) => {}
        BorgEnd::Failed(said) => return Ok(failed(format!("borg could not list: {said}"))),
        BorgEnd::Interrupted(said) => return Err(said),
    }

    let mut report = compare(dir, &request.files, &Listing::parse(&listed.stdout)).await;
    if let (Some(failure), Some(said)) = (report.failure.as_mut(), warnings) {
        failure.push_str("; borg said: ");
        failure.push_str(&said);
    }
    Ok(report)
}

/// A pattern for exactly each file of the sample, which may be stored with a
/// leading `./`.
fn sample_patterns(request: &RestoreTestRequest) -> Vec<String> {
    request
        .files
        .iter()
        .flat_map(|file| [format!("pf:{}", file.path), format!("pf:./{}", file.path)])
        .collect()
}

/// `flags` followed by the archive and the patterns for the sample.
fn with_sample(
    line: CommandLine,
    flags: &[&str],
    request: &RestoreTestRequest,
) -> WrittenArgs<String> {
    let archive = line.archive("", &request.archive_name);
    let positional: Vec<String> = std::iter::once(archive)
        .chain(sample_patterns(request))
        .collect();
    line.args(Borg::args_with_positional(flags, &positional))
}

fn failed(failure: String) -> RestoreTestReport {
    RestoreTestReport {
        files_verified: 0,
        bytes_verified: 0,
        failure: Some(failure),
    }
}

/// How a borg of a restore test ended.
#[derive(Debug, PartialEq, Eq)]
enum BorgEnd {
    Done,
    /// It finished, and warned about something.
    Warned(String),
    /// The archive or repository did not give the files back.
    Failed(String),
    /// Something that says nothing about the archive got in the way.
    Interrupted(String),
}

impl BorgEnd {
    fn of(output: &std::process::Output) -> Self {
        let stderr = String::from_utf8_lossy(&output.stderr);
        match output.status.code() {
            Some(0) => Self::Done,
            Some(1) => Self::Warned(describe_error(&stderr)),
            Some(_) if was_interrupted(&stderr) => Self::Interrupted(describe_error(&stderr)),
            Some(_) => Self::Failed(describe_error(&stderr)),
            None => Self::Interrupted("borg was stopped".to_owned()),
        }
    }
}

/// Whether borg gave up for a reason that has nothing to do with whether the
/// archive restores.
fn was_interrupted(stderr: &str) -> bool {
    stderr_lines(stderr)
        .filter_map(|line| serde_json::from_str::<BorgLogLine>(line).ok())
        .filter_map(|record| record.msgid)
        .any(|msgid| match msgid {
            BorgMsgId::ConnectionClosed | BorgMsgId::LockTimeout | BorgMsgId::ArchiveMissing => {
                true
            }
            BorgMsgId::BackupFileNotFoundError
            | BorgMsgId::FileChangedWarning
            | BorgMsgId::Other => false,
        })
}

/// borg's own error, without the traceback it logs after it: only the line
/// that names what broke is kept, since a crash is otherwise logged as no
/// more than "Local Exception".
fn describe_error(stderr: &str) -> String {
    let errors = parse_diagnostics(stderr).error_level;
    let summary = errors
        .first()
        .and_then(|error| error.lines().next())
        .filter(|error| !error.trim().is_empty());
    let described = match (summary, errors.iter().find_map(|e| raised_by(e))) {
        (Some(summary), Some(cause)) => format!("{summary}: {cause}"),
        (Some(summary), None) => summary.to_owned(),
        (None, _) => describe_borg_failure(stderr),
    };
    truncate_chars(described, MAX_ERROR_CHARS)
}

/// The exception a Python traceback in `message` ends with.
fn raised_by(message: &str) -> Option<&str> {
    message
        .lines()
        .skip_while(|line| !line.starts_with("Traceback "))
        .skip(1)
        .find(|line| !line.is_empty() && !line.starts_with(' '))
}

#[cfg(test)]
#[cfg(unix)]
mod tests;
