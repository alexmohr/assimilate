// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use std::path::{Component, Path, PathBuf};

use shared::{
    borg::{
        CommandLine, Keep,
        log_json::{
            BorgLogLevel, BorgLogLine, BorgLogRecordType, BorgMsgId, keep_unless_progress,
            parse_diagnostics, stderr_lines, truncate_chars,
        },
    },
    types::{BackupWarningKind, FileChangePattern},
};
use tracing::{info, warn};

use super::{BackupError, ParsedStats};

#[cfg(test)]
pub(super) fn parse_json_stats(stdout: &[u8]) -> Result<ParsedStats, BackupError> {
    parse_json_stats_of(CommandLine::V1, stdout)
}

/// The statistics the `borg create --json` of `line` printed.
pub(super) fn parse_json_stats_of(
    line: CommandLine,
    stdout: &[u8],
) -> Result<ParsedStats, BackupError> {
    let output = String::from_utf8_lossy(stdout);
    let json: serde_json::Value = serde_json::from_str(output.trim())
        .map_err(|e| BackupError::StatsParse(format!("invalid JSON: {e}")))?;

    let stats = json
        .get("archive")
        .and_then(|a| a.get("stats"))
        .ok_or_else(|| BackupError::StatsParse("missing archive.stats".to_owned()))?;

    let original_size = stats
        .get("original_size")
        .and_then(serde_json::Value::as_i64)
        .ok_or_else(|| BackupError::StatsParse("missing original_size".to_owned()))?;

    let compressed_size = stats
        .get("compressed_size")
        .and_then(serde_json::Value::as_i64)
        .or(match line {
            CommandLine::V1 => None,
            // Borg 2 does not tell it.
            CommandLine::V2 => Some(0),
        })
        .ok_or_else(|| BackupError::StatsParse("missing compressed_size".to_owned()))?;

    let deduplicated_size = stats
        .get("deduplicated_size")
        .and_then(serde_json::Value::as_i64)
        .ok_or_else(|| BackupError::StatsParse("missing deduplicated_size".to_owned()))?;

    let repo_unique_csize = json
        .get("cache")
        .and_then(|c| c.get("stats"))
        .and_then(|s| s.get("unique_csize"))
        .and_then(serde_json::Value::as_i64)
        .unwrap_or(0);

    let files_processed = stats
        .get("nfiles")
        .and_then(serde_json::Value::as_i64)
        .ok_or_else(|| BackupError::StatsParse("missing nfiles".to_owned()))?;

    Ok(ParsedStats {
        original_size,
        compressed_size,
        deduplicated_size,
        repo_unique_csize,
        files_processed,
    })
}

/// The message a report carries when borg ended with `exit_code` and no
/// diagnostic to explain it: the bare exit code tells a user nothing, so
/// whatever else borg printed is attached.
pub(super) fn suppressed_error_exit(exit_code: i32) -> String {
    format!(
        "borg exited with code {exit_code} after an error-level message that an ignore file \
         change pattern suppressed; ignore patterns are meant for file-change warnings, so the \
         run is reported rather than passed - see the backup log for borg's own output"
    )
}

pub(super) fn unexplained_exit(exit_code: i32, context: &[String]) -> String {
    format!(
        "borg exited with code {exit_code} but reported no warning or error explaining why{suffix}",
        suffix = context_suffix(context)
    )
}

fn context_suffix(context: &[String]) -> String {
    if context.is_empty() {
        String::new()
    } else {
        format!("; last borg output: {}", context.join(" | "))
    }
}

/// Logs what became of the `reported` warnings of a warning-status run and
/// returns the report's error message.
///
/// The message is kept populated (not None) despite duplicating `warnings`:
/// `dispatch_backup_completion_notification`'s `backup_warning` path reads only
/// this field for the email/push body, so clearing it silently drops warning
/// text from notifications. The duplicate-display bug this was meant to fix is
/// handled at the UI layer instead (report detail views hide the Error box
/// when status is Warning).
pub(super) fn summarize_warnings(warnings: &[String], reported: usize) -> Option<String> {
    let summary = warnings.join("; ");
    if warnings.is_empty() {
        info!("Borg reported {reported} warning(s), all suppressed by ignore patterns");
    } else {
        warn!("Borg reported warnings: {summary}");
    }
    (!summary.is_empty()).then_some(summary)
}

/// What the warnings a run reports are about. Only a run whose every warning
/// was a file changing under borg counts as [`BackupWarningKind::FileChanged`]:
/// one that also warned about anything else - including the messages this
/// module adds itself for an unexplained or suppressed exit - is a general
/// warning, so it still reaches whoever alerts on those.
pub(super) fn warning_kind(warnings: &[String], file_changed: &[String]) -> BackupWarningKind {
    if !warnings.is_empty() && warnings.iter().all(|w| file_changed.contains(w)) {
        BackupWarningKind::FileChanged
    } else {
        BackupWarningKind::General
    }
}

/// What a finished run's warnings are about. `gone`, the warnings that say a
/// source went away, outranks the rest: the archive is incomplete.
pub(super) fn run_warning_kind(
    warnings: &[String],
    file_changed: &[String],
    gone: &[String],
) -> BackupWarningKind {
    if gone.is_empty() {
        warning_kind(warnings, file_changed)
    } else {
        BackupWarningKind::SourceUnreadable
    }
}

/// The error numbers that say a backup source went away: its host is down or
/// cannot be reached, its mount is dead, or its disk stopped answering. Not
/// `EACCES`, `ENOENT` and the like, which say something about one file only
/// and turn up in healthy runs.
#[cfg(any(target_os = "macos", target_os = "freebsd"))]
const SOURCE_GONE_ERRNOS: [i32; 6] = [
    5,  // EIO
    57, // ENOTCONN
    60, // ETIMEDOUT
    64, // EHOSTDOWN
    65, // EHOSTUNREACH
    70, // ESTALE
];
#[cfg(not(any(target_os = "macos", target_os = "freebsd")))]
const SOURCE_GONE_ERRNOS: [i32; 6] = [
    5,   // EIO
    107, // ENOTCONN
    110, // ETIMEDOUT
    112, // EHOSTDOWN
    113, // EHOSTUNREACH
    116, // ESTALE
];

/// Whether borg's `message` says it could not read something because its
/// source went away: `<path>: <operation>: [Errno 112] Host is down`.
///
/// A path that itself looks like such an error can only make this answer yes,
/// which leaves archives unpruned, never the other way round.
fn says_source_is_gone(message: &str) -> bool {
    // borg 1.4 reads a file again before it gives up on it, and warns about
    // each of these tries. Only its last word on the file counts.
    let will_retry = message
        .rsplit_once(']')
        .is_some_and(|(_, tail)| tail.contains(", next: retry: ") && tail.ends_with("..."));
    !will_retry
        && message.split("[Errno ").skip(1).any(|rest| {
            rest.split_once(']')
                .and_then(|(errno, _)| errno.parse::<i32>().ok())
                .is_some_and(|errno| SOURCE_GONE_ERRNOS.contains(&errno))
        })
}

/// The messages among `warnings` that say a backup source went away while
/// borg was reading it, so the archive lacks files the source holds.
pub(super) fn source_gone_warnings(warnings: &[String]) -> Vec<String> {
    warnings
        .iter()
        .filter(|message| says_source_is_gone(message))
        .cloned()
        .collect()
}

/// Whether a line of borg's stderr is worth keeping once it was seen. What
/// says that a source is missing or went away has to survive a stderr too long
/// to keep: without it an incomplete archive would pass for a complete one,
/// and older ones be pruned in its favour.
pub fn keep_diagnostics(line: &str) -> Keep {
    match keep_unless_progress(line) {
        Keep::Yes
            if !source_gone_warnings(&parse_diagnostics(line).warnings).is_empty()
                || !parse_source_not_found_errors(line).is_empty() =>
        {
            Keep::Important
        }
        keep => keep,
    }
}

/// What to log when `borg <subcommand>` ends with borg's warning status. These
/// runs report no status of their own, so the log line is the only trace they
/// leave - and since the `--show-rc` footer is stripped from the diagnostics,
/// a run whose footer was its only output must still say something.
pub(crate) fn warning_status_log(subcommand: &str, exit_code: i32, stderr: &str) -> String {
    let diagnostics = parse_diagnostics(stderr);
    if diagnostics.warnings.is_empty() {
        format!(
            "borg {subcommand} exited with code {exit_code} but reported no warning or error \
             explaining why{suffix}",
            suffix = context_suffix(&diagnostics.context)
        )
    } else {
        format!(
            "borg {subcommand} warnings: {}",
            diagnostics.warnings.join("; ")
        )
    }
}

#[cfg(test)]
pub(crate) fn parse_warnings(stderr: &str) -> Vec<String> {
    parse_diagnostics(stderr).warnings
}

/// How much of a failure description is kept; it is stored on the report and
/// shown in full in its Error box.
pub(super) const MAX_FAILURE_CHARS: usize = 4000;

/// Renders borg's stderr into an error message. The raw buffer is a wall of
/// JSON progress records that ends up in the report's Error box, so prefer the
/// diagnostics and fall back to the tail of whatever else borg printed.
pub(crate) fn describe_borg_failure(stderr: &str) -> String {
    let diagnostics = parse_diagnostics(stderr);
    let described = diagnostics
        .warnings
        .iter()
        .chain(diagnostics.context.iter())
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join("; ");
    if described.is_empty() {
        // Not the same as "borg printed nothing": its `--show-rc` footer is
        // stripped from the diagnostics, and on a failed run that footer may be
        // the only line there was.
        "borg reported no diagnostic beyond its exit status".to_owned()
    } else {
        truncate_chars(described, MAX_FAILURE_CHARS)
    }
}

/// How many damaged files or problems a failure names. With
/// [`MAX_NAMED_CHARS`] each, they fit into the 8,000 characters the server
/// keeps of an error message.
const MAX_NAMED: usize = 20;

/// How much of each damaged file's path or problem a failure shows.
const MAX_NAMED_CHARS: usize = 300;

/// The first [`MAX_NAMED`] of `found`, and how many more there are.
pub(crate) fn name_some(found: &[String]) -> String {
    let named = found
        .iter()
        .take(MAX_NAMED)
        .map(|one| truncate_chars(one.clone(), MAX_NAMED_CHARS))
        .collect::<Vec<_>>()
        .join("; ");
    match found.len().saturating_sub(MAX_NAMED) {
        0 => named,
        more => format!("{named}; and {more} more"),
    }
}

/// What a line of borg's stderr says of a file `borg extract` could not read,
/// after the file's path: in borg 1.4, and in the two cases of borg 1.2.
const DAMAGED_FILE: [&str; 3] = [
    ": backup error",
    ": File has damaged (all-zero) chunks",
    ": Size inconsistency detected: ",
];

/// How such a line of borg 2 ends, after how many parts of the file are lost.
const DAMAGED_FILE_2: &str =
    " chunk(s) missing or corrupted in the repository, replaced by all-zero data";

/// The path of the damaged file `line` of borg 2's stderr names, if it is one.
fn damaged_by_borg_2(line: &str) -> Option<&str> {
    let (path, chunks) = line.strip_suffix(DAMAGED_FILE_2)?.rsplit_once(": ")?;
    chunks.bytes().all(|c| c.is_ascii_digit()).then_some(path)
}

/// Whether `reason`, what borg's warning says after an extracted file's path,
/// means that data of the file is lost. Anything else, such as an owner it
/// could not set, is no fault of the archive.
pub(crate) fn is_damage(reason: &str) -> bool {
    DAMAGED_FILE.iter().any(|told| reason.starts_with(told))
        || damaged_by_borg_2(reason).is_some_and(str::is_empty)
}

/// Why the verification of `archive` fails whose `borg extract`, run without
/// `--log-json`, ended with its warning status: the files it could not read.
pub(super) fn describe_damage(archive: &str, stderr: &str) -> String {
    let damaged: Vec<String> = stderr_lines(stderr)
        .filter_map(|line| {
            let path = |told: &&str| line.rsplit_once(told).map(|(path, _)| path.to_owned());
            DAMAGED_FILE
                .iter()
                .find_map(path)
                .or_else(|| damaged_by_borg_2(line).map(str::to_owned))
        })
        .collect();
    if damaged.is_empty() {
        let said = describe_borg_failure(stderr);
        format!("borg could not read all of the archive '{archive}': {said}")
    } else {
        format!(
            "the archive '{archive}' is damaged, borg could not read {} of its files: {}",
            damaged.len(),
            name_some(&damaged)
        )
    }
}

/// What a `borg check` that ended with its warning status found wrong. Without
/// `--repair`, borg ends that way whenever it finds anything.
///
/// Empty when all it found is data no archive uses, which a force delete
/// leaves behind: that wastes space, but every archive is whole.
pub(super) fn check_problems(stderr: &str) -> Vec<String> {
    let found = parse_diagnostics(stderr).warnings;
    let (unused_data, problems): (Vec<_>, Vec<_>) = found
        .into_iter()
        .partition(|message| message.ends_with(" orphaned objects found!"));
    // borg closes with this summary whatever it found.
    let only_summary = problems
        .iter()
        .all(|message| message.starts_with("Archive consistency check complete"));
    if only_summary && !unused_data.is_empty() {
        Vec::new()
    } else {
        problems
    }
}

/// Whether borg signalled a warning or worse on stderr. Unlike
/// [`parse_diagnostics`] this counts the `--show-rc` footer: an exit code of 1
/// with nothing but the footer is still borg reporting a warning, it just is
/// not saying why.
pub(crate) fn stderr_has_warnings(stderr: &str) -> bool {
    stderr_lines(stderr).any(|line| {
        let Ok(record) = serde_json::from_str::<BorgLogLine>(line) else {
            return false;
        };
        record.record_type == BorgLogRecordType::LogMessage
            && record.levelname.is_some_and(BorgLogLevel::is_diagnostic)
    })
}

/// Returns the messages for any log entries whose `msgid` indicates a backup
/// source path was not found.  These are emitted as `WARNING` by borg (rc=1)
/// but represent a configuration error - a configured source directory did
/// not exist at backup time - and must be surfaced as a hard failure rather
/// than a silent warning.
pub(crate) fn filter_file_change_warnings(
    warnings: Vec<String>,
    patterns: &[FileChangePattern],
) -> Result<Vec<String>, BackupError> {
    let mut filtered = Vec::new();
    for warning in warnings {
        let found = patterns
            .iter()
            .find(|p| glob_match::glob_match(&p.path, &warning));
        if let Some(pattern) = found {
            match &pattern.action {
                shared::types::FileChangeAction::Ignore => {}
                shared::types::FileChangeAction::Fatal => {
                    return Err(BackupError::BorgFailed(format!(
                        "file change pattern matched fatal: {warning}"
                    )));
                }
                shared::types::FileChangeAction::Warn => {
                    filtered.push(warning);
                }
            }
        } else {
            filtered.push(warning);
        }
    }
    Ok(filtered)
}

/// Whether `message`, `<path>: <operation>: [Errno 2] ...`, is about one of
/// `sources` itself. borg words it the same way for a file that was deleted
/// while it read the folder around it, and nothing is wrong with that archive.
pub(super) fn is_about_a_source(message: &str, sources: &[String]) -> bool {
    message.match_indices(": [").any(|(end, _)| {
        message
            .get(..end)
            .and_then(|head| head.rsplit_once(": "))
            .is_some_and(|(path, _)| sources.iter().any(|source| is_same_path(path, source)))
    })
}

/// Whether two paths are the same once borg has tidied them up: it prints
/// `/srv/../mnt//x/` as `/mnt/x`.
fn is_same_path(a: &str, b: &str) -> bool {
    let tidied = |path: &str| {
        Path::new(path)
            .components()
            .fold(PathBuf::new(), |mut tidied, component| {
                match component {
                    Component::ParentDir => {
                        tidied.pop();
                    }
                    Component::CurDir => {}
                    Component::Prefix(_) | Component::RootDir | Component::Normal(_) => {
                        tidied.push(component);
                    }
                }
                tidied
            })
    };
    tidied(a) == tidied(b)
}

pub(crate) fn parse_source_not_found_errors(stderr: &str) -> Vec<String> {
    stderr_lines(stderr)
        .filter_map(|line| {
            let record: BorgLogLine = serde_json::from_str(line).ok()?;
            if record.record_type != BorgLogRecordType::LogMessage {
                return None;
            }
            if record.msgid == Some(BorgMsgId::BackupFileNotFoundError) {
                record.message
            } else {
                None
            }
        })
        .collect()
}
