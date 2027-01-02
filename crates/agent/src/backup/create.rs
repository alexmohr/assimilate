// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use std::{ffi::OsStr, io::Write as _, path::Path};

use shared::{
    borg::{
        Borg1Feature, CommandLine,
        log_json::{BorgDiagnostics, parse_diagnostics},
    },
    time::Timestamp,
    types::{BackupStatus, BackupWarningKind, Compression},
};
use tokio::sync::mpsc;
use tracing::{error, info};

use super::{
    BackupEngine, BackupError, BackupTarget, CreateResult, Pruning, borg_env,
    checkpoint::CheckpointCleanup,
    parse::{
        describe_borg_failure, filter_file_change_warnings, is_about_a_source, parse_json_stats_of,
        parse_source_not_found_errors, run_warning_kind, source_gone_warnings, stderr_has_warnings,
        summarize_warnings, suppressed_error_exit, unexplained_exit,
    },
};
use crate::{
    borg::{Borg, WatchedError},
    database::{CommandExec, PreparedDumps},
};

/// Leaves out every folder marked as a cache or as not to be backed up. A dry
/// run gives borg the same.
pub(crate) const SKIP_MARKED_FOLDERS: [&str; 3] =
    ["--exclude-caches", "--exclude-if-present", ".nobackup"];

/// What `borg create` reads besides the live backup sources.
pub(super) struct ReadFrom<'a, E: CommandExec> {
    /// The database dumps it streams into the archive.
    pub dumps: Option<&'a PreparedDumps<E>>,
    /// The filesystem snapshots it reads the sources from.
    pub snapshots: Option<&'a crate::snapshot::Snapshots>,
}

/// Puts back the messages of `gone` an `ignore` pattern dropped from
/// `warnings`: an archive that lacks a whole source is never a success, no
/// matter which file changes the user asked not to hear about.
fn restore_missing(warnings: &mut Vec<String>, gone: &[String]) {
    let dropped: Vec<String> = gone
        .iter()
        .filter(|message| !warnings.contains(message))
        .cloned()
        .collect();
    warnings.extend(dropped);
}

/// The result of a `borg create` that failed with `error` although borg wrote
/// the archive, if that archive lacks a whole one of `sources`: one that did
/// not exist, or that went away. Only a run with a result gets its archive set
/// aside, and until it is, a prune takes the archive for a complete one.
fn failed_with_incomplete_archive(
    error: BackupError,
    sources: &[String],
    output: &std::process::Output,
    archive_name: String,
    borg_command: String,
    line: CommandLine,
) -> Result<CreateResult, BackupError> {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let warnings = parse_diagnostics(&stderr).warnings;
    let lacks_a_source = !source_gone_warnings(&warnings).is_empty()
        || parse_source_not_found_errors(&stderr)
            .iter()
            .any(|message| is_about_a_source(message, sources));
    if !lacks_a_source {
        return Err(error);
    }
    // borg prints the statistics once the archive is committed, and not before.
    let Ok(stats) = parse_json_stats_of(line, &output.stdout) else {
        return Err(error);
    };
    error!(archive = %archive_name, %error, "backup failed and left an incomplete archive");
    Ok(CreateResult {
        status: BackupStatus::Failed,
        stats,
        error_message: Some(error.to_string()),
        warnings,
        warning_kind: BackupWarningKind::SourceUnreadable,
        archive_name,
        borg_command,
        failed_command_source: None,
    })
}

/// The time an archive is named after: now.
pub(super) fn archive_timestamp() -> String {
    Timestamp::now().strftime("%Y-%m-%dT%H:%M:%S")
}

/// A name for the archive of `target`'s next `borg create`, other than
/// `failed`, the name a try that failed already used: names go by the
/// second, and a try borg failed may still have written under its name.
pub(super) async fn fresh_archive_name(target: &BackupTarget, failed: Option<&str>) -> String {
    loop {
        let name = target.archive_name(archive_timestamp());
        if failed.is_none_or(|failed| failed != name) {
            return name;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
}

impl BackupEngine {
    pub(super) fn write_exclude_file(
        patterns: &[String],
    ) -> Result<tempfile::NamedTempFile, BackupError> {
        Ok(shared::borg::env::write_exclude_file(patterns)?)
    }

    /// Writes a borg patterns file rescuing `patterns` from the exclude list -
    /// each line is prefixed `+` (include), so it is checked, in order,
    /// before `--exclude-from`'s patterns and wins first-match-wins. Returns
    /// `None` when there is nothing to rescue, so a schedule with no include
    /// patterns runs the exact command it always has.
    pub(super) fn write_include_patterns_file(
        patterns: &[String],
    ) -> Result<Option<tempfile::NamedTempFile>, BackupError> {
        Ok(shared::borg::env::write_include_patterns_file(patterns)?)
    }

    /// Writes the `--patterns-from` file: the include patterns, surrounded
    /// by `exclusions` so that those win (see [`super::special_files`]).
    /// `None` when there is neither.
    pub(super) fn write_patterns_file(
        exclusions: &super::special_files::Exclusions,
        include_patterns: &[String],
    ) -> Result<Option<tempfile::NamedTempFile>, BackupError> {
        if exclusions.is_empty() {
            return Self::write_include_patterns_file(include_patterns);
        }
        shared::borg::env::check_patterns(include_patterns)?;
        let mut file = tempfile::NamedTempFile::new()?;
        exclusions
            .before_includes
            .iter()
            .cloned()
            .chain(
                include_patterns
                    .iter()
                    .map(|pattern| format!("+ {pattern}")),
            )
            .chain(exclusions.after_includes.iter().cloned())
            .try_for_each(|line| writeln!(file, "{line}"))?;
        file.flush()?;
        Ok(Some(file))
    }

    pub(super) fn compression_arg(compression: &Compression) -> String {
        compression.to_string()
    }

    pub(super) async fn run_borg_create<E: CommandExec>(
        &self,
        target: &BackupTarget,
        exclude_file: &Path,
        include_file: Option<&Path>,
        log_tx: Option<mpsc::Sender<String>>,
        read_from: &ReadFrom<'_, E>,
        archive_name: String,
    ) -> Result<CreateResult, BackupError> {
        if target.rate_limit_kbps.is_some_and(|kbps| kbps > 0) {
            Borg1Feature::BandwidthLimit
                .check(target.borg())
                .map_err(|refusal| BackupError::BorgFailed(refusal.to_string()))?;
        }
        let &ReadFrom { dumps, snapshots } = read_from;
        let (borg, mut sources) = self.reading_from(snapshots, &target.backup_sources);
        if let Some(dumps) = dumps {
            sources.push(dumps.dir().to_string_lossy().into_owned());
        }
        let mut args =
            Self::borg_create_args(target, &sources, exclude_file, include_file, &archive_name);
        if dumps.is_some() {
            // Reads every FIFO and device below the sources as a regular file,
            // which is how the dump pipes get archived. The directories and
            // special files of the sources that would hang it are excluded
            // for these runs (see `run_backup` and `special_files`).
            args.insert(1, "--read-special".to_owned());
        }
        let borg_command = Self::format_command_string(target, &args);

        let env_vars = borg_env(target);

        info!("Running borg create for archive {archive_name}");

        let limit = super::watchdog::StallLimit {
            after: target.stall_timeout,
            dumps: dumps.map(PreparedDumps::running),
        };
        let args = target.borg().args(args);
        let run = borg.run_watched(&args, &env_vars, log_tx, limit);
        let watched = |result: Result<std::process::Output, WatchedError>| match result {
            Ok(output) => Ok(output),
            Err(WatchedError::Io(source)) => Err(BackupError::BorgIo {
                command: borg_command.clone(),
                source,
            }),
            Err(WatchedError::Stalled(stalled)) => Err(BackupError::Stalled {
                message: stalled.to_string(),
                command: borg_command.clone(),
            }),
        };
        // The checkpoint of a cancelled run without dumps stays: it spares
        // the next run the data it already stored.
        let (cleanup, hold) = CheckpointCleanup::new(self, target, &archive_name, dumps.is_some());
        let run = hold.scope(run);
        let (borg, unread) = match dumps {
            None => (run.await, Vec::new()),
            Some(dumps) => match dumps.stream(run, self.dump_abort_hold).await {
                Ok(outcome) => (outcome.borg, outcome.unread),
                Err(failure) => {
                    self.delete_checkpoint(target, &archive_name).await;
                    cleanup.disarm();
                    return Err(BackupError::DumpFailed(format!(
                        "{failure}; borg was stopped, so no archive was written"
                    )));
                }
            },
        };
        let output = match watched(borg) {
            Ok(output) => output,
            Err(e) => {
                if matches!(e, BackupError::Stalled { .. }) {
                    // Also waits, up to borg's lock wait, for the stopped
                    // borg to have let go of the repository.
                    self.delete_checkpoint(target, &archive_name).await;
                }
                cleanup.disarm();
                return Err(e);
            }
        };
        cleanup.disarm();

        let mut result =
            Self::interpret_create_output(target, &output, &archive_name, &borg_command).or_else(
                |error| {
                    failed_with_incomplete_archive(
                        error,
                        &sources,
                        &output,
                        archive_name,
                        borg_command,
                        target.borg(),
                    )
                },
            )?;
        if !unread.is_empty() {
            result.note_warnings(vec![format!(
                "borg did not read these database dumps, so the archive does not hold them \
                 although its manifest lists them (is an exclude pattern matching them?): {}",
                unread.join(", ")
            )]);
        }
        Ok(result)
    }

    /// The borg that reads `sources`, from `snapshots` when there are any, and
    /// what to call them to it. On Linux it runs in a namespace where the
    /// snapshots stand in for the sources (see `crate::snapshot`).
    #[cfg(target_os = "linux")]
    fn reading_from(
        &self,
        snapshots: Option<&crate::snapshot::Snapshots>,
        sources: &[String],
    ) -> (Borg, Vec<String>) {
        let plan = snapshots.and_then(crate::snapshot::Snapshots::plan);
        (self.borg.in_namespace(plan), sources.to_vec())
    }

    /// The borg that reads `sources`, from `snapshots` when there are any, and
    /// what to call them to it. On Windows it runs in the folder the
    /// snapshots are linked into.
    #[cfg(windows)]
    fn reading_from(
        &self,
        snapshots: Option<&crate::snapshot::Snapshots>,
        sources: &[String],
    ) -> (Borg, Vec<String>) {
        snapshots
            .and_then(crate::snapshot::Snapshots::staged)
            .map_or_else(
                || (self.borg.clone(), sources.to_vec()),
                |staged| {
                    let borg = self.borg.in_dir(Some(staged.dir.clone()));
                    (borg, staged.sources.clone())
                },
            )
    }

    /// The borg that reads `sources`: elsewhere there are no snapshots.
    #[cfg(not(any(target_os = "linux", windows)))]
    fn reading_from(
        &self,
        _: Option<&crate::snapshot::Snapshots>,
        sources: &[String],
    ) -> (Borg, Vec<String>) {
        (self.borg.clone(), sources.to_vec())
    }

    /// Deletes the checkpoint archive borg may have written while it was being
    /// stopped, so the repository holds no archive with a truncated dump. The
    /// archive is named explicitly: `borg delete` without one would aim at the
    /// whole repository.
    ///
    /// In an append-only repository it stays until maintenance prunes it: the
    /// agent's delete would free nothing, and the server could not tell it
    /// from someone deleting backups.
    pub(super) async fn delete_checkpoint(&self, target: &BackupTarget, archive_name: &str) {
        match target.borg() {
            CommandLine::V1 => {}
            // Borg 2 writes none.
            CommandLine::V2 => return,
        }
        if target.pruning == Pruning::Server {
            return;
        }
        let checkpoint = format!("::{archive_name}.checkpoint");
        let args = ["delete", "--lock-wait", "600", checkpoint.as_str()];
        match self
            .run_borg_command(target, &args, &borg_env(target))
            .await
        {
            Ok(output) if output.status.success() => {
                info!("Deleted the checkpoint archive {archive_name}.checkpoint");
            }
            Ok(output) => {
                // Most often there is no checkpoint to delete.
                let stderr = String::from_utf8_lossy(&output.stderr);
                tracing::debug!("no checkpoint archive deleted: {}", stderr.trim());
            }
            Err(e) => tracing::warn!("could not check for a checkpoint archive: {e}"),
        }
    }

    fn interpret_create_output(
        target: &BackupTarget,
        output: &std::process::Output,
        archive_name: &str,
        borg_command: &str,
    ) -> Result<CreateResult, BackupError> {
        let exit_code = output.status.code().unwrap_or(-1);
        let stderr = String::from_utf8_lossy(&output.stderr);

        let source_not_found = parse_source_not_found_errors(&stderr);
        if !source_not_found.is_empty() {
            let summary = source_not_found.join("; ");
            error!("Borg backup source(s) not found: {summary}");
            return Err(BackupError::BorgFailed(format!(
                "backup source(s) not found: {summary}"
            )));
        }

        match exit_code {
            0 => {
                let stats = parse_json_stats_of(target.borg(), &output.stdout)?;
                let BorgDiagnostics {
                    warnings,
                    file_changed,
                    ..
                } = parse_diagnostics(&stderr);
                let gone = source_gone_warnings(&warnings);
                let mut warnings =
                    filter_file_change_warnings(warnings, &target.file_change_patterns)?;
                restore_missing(&mut warnings, &gone);
                let status = if warnings.is_empty() {
                    BackupStatus::Success
                } else {
                    BackupStatus::Warning
                };
                let warning_kind = run_warning_kind(&warnings, &file_changed, &gone);
                Ok(CreateResult {
                    status,
                    stats,
                    error_message: None,
                    warnings,
                    warning_kind,
                    archive_name: archive_name.to_owned(),
                    borg_command: borg_command.to_owned(),
                    failed_command_source: None,
                })
            }
            1 if stderr_has_warnings(&stderr) => {
                let BorgDiagnostics {
                    warnings: reported_warnings,
                    context,
                    error_level,
                    file_changed,
                } = parse_diagnostics(&stderr);
                let reported = reported_warnings.len();
                let gone = source_gone_warnings(&reported_warnings);
                let mut warnings =
                    filter_file_change_warnings(reported_warnings, &target.file_change_patterns)?;
                // An `ignore` pattern matches message text alone, so a broad one
                // can swallow an error-level record as easily as the file-change
                // warning it was written for. That may never pass silently -
                // neither as a success nor as a report of the warnings that
                // happened to survive alongside it.
                if error_level.iter().any(|m| !warnings.contains(m)) {
                    warnings.push(suppressed_error_exit(exit_code));
                }
                restore_missing(&mut warnings, &gone);
                // rc 1 is borg's "finished, with warnings". Every warning it
                // reported may have matched an `ignore` pattern, which the user
                // asked to be silent about; when it reported none at all the run
                // still has to say something the bare exit code does not.
                let (status, warnings) = if !warnings.is_empty() {
                    (BackupStatus::Warning, warnings)
                } else if reported > 0 {
                    (BackupStatus::Success, Vec::new())
                } else {
                    (
                        BackupStatus::Warning,
                        vec![unexplained_exit(exit_code, &context)],
                    )
                };
                let warning_kind = run_warning_kind(&warnings, &file_changed, &gone);
                let error_message = summarize_warnings(&warnings, reported);
                let stats = parse_json_stats_of(target.borg(), &output.stdout)?;
                Ok(CreateResult {
                    status,
                    stats,
                    error_message,
                    warnings,
                    warning_kind,
                    archive_name: archive_name.to_owned(),
                    borg_command: borg_command.to_owned(),
                    failed_command_source: None,
                })
            }
            _ => Err(BackupError::BorgFailed(format!(
                "borg create exited with code {exit_code}: {}",
                describe_borg_failure(&stderr)
            ))),
        }
    }

    /// Build a preview of the borg create command that will be run, using a
    /// placeholder for the transient exclude-from (and, when the target has
    /// include patterns, patterns-from) temp file path.
    pub fn preview_create_command(target: &BackupTarget) -> String {
        let archive_name = target.archive_name(archive_timestamp());
        let exclude_placeholder = std::path::Path::new("<exclude-file>");
        let include_placeholder = std::path::Path::new("<include-file>");
        let include_file = (!target.include_patterns.is_empty()).then_some(include_placeholder);
        let args = Self::borg_create_args(
            target,
            &target.backup_sources,
            exclude_placeholder,
            include_file,
            &archive_name,
        );
        Self::format_command_string(target, &args)
    }

    /// Build a human-readable borg command string with `BORG_REPO` expanded but
    /// the passphrase omitted (it is always passed via the environment).
    fn format_command_string(target: &BackupTarget, args: &[impl AsRef<OsStr>]) -> String {
        let repo_url = target.repo_url();
        let borg = target.borg().executable_name();
        let args_str = args
            .iter()
            .map(|a| a.as_ref().to_string_lossy())
            .collect::<Vec<_>>()
            .join(" ");
        format!("BORG_REPO={repo_url} {borg} {args_str}")
    }

    pub(super) fn format_command_slice(target: &BackupTarget, args: &[&str]) -> String {
        let repo_url = target.repo_url();
        let borg = target.borg().executable_name();
        let args_str = args.join(" ");
        format!("BORG_REPO={repo_url} {borg} {args_str}")
    }

    pub(super) fn borg_create_args(
        target: &BackupTarget,
        backup_sources: &[String],
        exclude_file: &Path,
        include_file: Option<&Path>,
        archive_name: &str,
    ) -> Vec<String> {
        let mut flags: Vec<String> = vec![
            "create".to_owned(),
            // do not make inodes part of the cache, to prevent issues on nfs volumes
            "--files-cache=ctime,size".to_owned(),
            "--lock-wait".to_owned(),
            "600".to_owned(),
            "--show-rc".to_owned(),
            "--json".to_owned(),
            "--log-json".to_owned(),
            "--progress".to_owned(),
            "--compression".to_owned(),
            Self::compression_arg(&target.compression),
        ];
        flags.extend(SKIP_MARKED_FOLDERS.map(str::to_owned));

        // Listed before --exclude-from: borg tests patterns in the order they
        // are given on the command line, first match wins, so an include here
        // rescues a path a later, broader exclude would otherwise drop.
        if let Some(include_file) = include_file {
            flags.push("--patterns-from".to_owned());
            flags.push(include_file.to_string_lossy().into_owned());
        }

        flags.push("--exclude-from".to_owned());
        flags.push(exclude_file.to_string_lossy().into_owned());

        if let Some(rate_limit_kbps) = target.rate_limit_kbps.filter(|&kbps| kbps > 0) {
            flags.push("--upload-ratelimit".to_owned());
            flags.push(rate_limit_kbps.to_string());
        }

        flags.push(target.borg().new_archive(archive_name));

        Borg::args_with_positional(&flags, backup_sources)
    }
}
