// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! How much of the free text an agent sends the server keeps. An agent may
//! send messages of up to [`MAX_MESSAGE_LEN`], but what it writes into a log
//! line, an error or a warning is stored, broadcast to every open UI and sent
//! out in notifications, so each such field is cut to its own limit as soon
//! as the message arrives.
//!
//! [`MAX_MESSAGE_LEN`]: shared::agent_channel::MAX_MESSAGE_LEN

use std::fmt::{self, Write as _};

use shared::{
    borg::log_json::truncate_chars,
    database::{DatabaseSourceId, DumpProgress},
    types::BackupReport,
};

/// Longest backup log line kept. borg's progress lines and the lines a
/// pre- or post-backup hook forwards are far shorter.
pub(super) const MAX_BACKUP_LOG_LINE_CHARS: usize = 2_000;

/// Longest error message kept, for a backup report and for a check, verify
/// or canary result. The agent's own summary of a failed borg run stays under
/// half of this.
pub(super) const MAX_ERROR_MESSAGE_CHARS: usize = 8_000;

/// Longest borg command line kept. It lists every source path and pattern of
/// the backup, so it is allowed to be long.
pub(super) const MAX_BORG_COMMAND_CHARS: usize = 16_000;

/// Longest borg version kept. A real one is a few characters, such as
/// `1.4.0`.
pub(super) const MAX_BORG_VERSION_CHARS: usize = 64;

/// Longest single warning kept on a backup report.
pub(super) const MAX_WARNING_CHARS: usize = 2_000;

/// Longest archive name kept, the same limit the borg console puts on the
/// archive names it passes to borg. Real archive names, a host name and a
/// timestamp, stay far below it.
pub(super) const MAX_ARCHIVE_NAME_CHARS: usize = 255;

/// Longest canary nonce kept. The agent makes one up as a UUID, 36
/// characters long.
pub(super) const MAX_CANARY_NONCE_CHARS: usize = 64;

/// Longest database, source or namespace name kept from a running dump. A
/// `SQLite` database is named after its file, so a path has to fit.
pub(super) const MAX_DUMP_NAME_CHARS: usize = 512;

/// Longest running time of a dump taken from an agent: thirty days, past the
/// longest backup the server lets run.
pub(super) const MAX_DUMP_SECS: u64 = 30 * 24 * 60 * 60;

/// Largest number the browser reads exactly, the most bytes taken from an
/// agent for a dump.
pub(super) const MAX_DUMP_BYTES: u64 = (1 << 53) - 1;

/// Most warnings kept on a backup report. Any further ones are replaced by a
/// single line saying how many were left out.
pub(super) const MAX_WARNINGS: usize = 200;

/// Longest text of an agent's written to the server's own log.
pub(super) const MAX_LOGGED_CHARS: usize = 1_000;

/// Text an agent sent, for the server's own log: cut to
/// [`MAX_LOGGED_CHARS`], with control characters escaped so that it can
/// neither forge a log line nor drive the terminal the log is read in.
pub(super) struct Logged<'a>(pub(super) &'a str);

impl fmt::Display for Logged<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut rest = self.0.chars();
        rest.by_ref().take(MAX_LOGGED_CHARS).try_for_each(|c| {
            if c.is_control() {
                write!(f, "{}", c.escape_default())
            } else {
                f.write_char(c)
            }
        })?;
        if rest.next().is_some() {
            f.write_str("...")?;
        }
        Ok(())
    }
}

/// `message` cut to [`MAX_ERROR_MESSAGE_CHARS`].
pub(super) fn bounded_error(message: Option<String>) -> Option<String> {
    message.map(|message| truncate_chars(message, MAX_ERROR_MESSAGE_CHARS))
}

/// `command` cut to [`MAX_BORG_COMMAND_CHARS`].
pub(super) fn bounded_borg_command(command: Option<String>) -> Option<String> {
    command.map(|command| truncate_chars(command, MAX_BORG_COMMAND_CHARS))
}

/// `name`, unless it is longer than [`MAX_ARCHIVE_NAME_CHARS`]. Unlike the
/// other text, an archive name is not cut: the server hands it back to borg
/// to index the archive and track its growth, and a cut name would name some
/// other archive, or none. An over-long one is dropped instead.
pub(super) fn bounded_archive_name(name: String) -> Option<String> {
    (name.chars().count() <= MAX_ARCHIVE_NAME_CHARS).then_some(name)
}

/// `nonce` cut to [`MAX_CANARY_NONCE_CHARS`].
pub(super) fn bounded_nonce(nonce: String) -> String {
    truncate_chars(nonce, MAX_CANARY_NONCE_CHARS)
}

/// `line` cut to [`MAX_BACKUP_LOG_LINE_CHARS`].
pub(super) fn bounded_log_line(line: String) -> String {
    truncate_chars(line, MAX_BACKUP_LOG_LINE_CHARS)
}

/// `dump` with its names cut to [`MAX_DUMP_NAME_CHARS`] and its numbers held
/// to [`MAX_DUMP_SECS`] and [`MAX_DUMP_BYTES`].
pub(super) fn bounded_dump(dump: DumpProgress) -> DumpProgress {
    let name = |name| truncate_chars(name, MAX_DUMP_NAME_CHARS);
    DumpProgress {
        source: DatabaseSourceId {
            runtime: dump.source.runtime,
            namespace: name(dump.source.namespace),
            name: name(dump.source.name),
        },
        database: name(dump.database),
        phase: dump.phase,
        elapsed_secs: dump.elapsed_secs.min(MAX_DUMP_SECS),
        bytes: dump.bytes.min(MAX_DUMP_BYTES),
    }
}

/// `warning` cut to [`MAX_WARNING_CHARS`].
pub(super) fn bounded_warning(warning: String) -> String {
    truncate_chars(warning, MAX_WARNING_CHARS)
}

/// At most [`MAX_WARNINGS`] of `warnings`, each cut to
/// [`MAX_WARNING_CHARS`], followed by a count of any left out.
fn bounded_warnings(warnings: Vec<String>) -> Vec<String> {
    let left_out = warnings.len().saturating_sub(MAX_WARNINGS);
    let kept = warnings.into_iter().take(MAX_WARNINGS).map(bounded_warning);
    let note = match left_out {
        0 => None,
        1 => Some("1 more warning not shown".to_owned()),
        left_out => Some(format!("{left_out} more warnings not shown")),
    };
    kept.chain(note).collect()
}

/// `report` with its error message, warnings, borg version and borg command
/// cut to their limits, and without an over-long archive name.
pub(super) fn bounded_report(report: BackupReport) -> BackupReport {
    BackupReport {
        error_message: bounded_error(report.error_message),
        warnings: bounded_warnings(report.warnings),
        borg_version: report
            .borg_version
            .map(|version| truncate_chars(version, MAX_BORG_VERSION_CHARS)),
        borg_command: bounded_borg_command(report.borg_command),
        archive_name: report.archive_name.and_then(bounded_archive_name),
        ..report
    }
}

#[cfg(test)]
mod tests {
    use shared::{
        time::Timestamp,
        types::{AgentId, BackupStatus, RepoId, ReportId},
    };

    use super::*;

    fn report(error: &str, warnings: Vec<String>, command: &str) -> BackupReport {
        let at = Timestamp::utc(2026, 6, 5, 12, 0, 0).unwrap();
        BackupReport {
            id: ReportId(0),
            agent_id: AgentId(1),
            repo_id: RepoId(2),
            schedule_id: None,
            started_at: at,
            finished_at: at,
            status: BackupStatus::Warning,
            original_size: 0,
            compressed_size: 0,
            deduplicated_size: 0,
            repo_unique_csize: 0,
            files_processed: 0,
            duration_secs: 0,
            error_message: Some(error.to_owned()),
            warnings,
            borg_version: Some("1.4.0".to_owned()),
            archive_name: Some("archive".to_owned()),
            borg_command: Some(command.to_owned()),
            run_id: Some("run".to_owned()),
            failed_command_source: None,
        }
    }

    #[test]
    fn over_long_report_fields_are_cut_to_their_limits() {
        let long = "x".repeat(MAX_BORG_COMMAND_CHARS + 10);
        let bounded = bounded_report(report(&long, vec![long.clone()], &long));

        let error = bounded.error_message.unwrap();
        assert_eq!(error.chars().count(), MAX_ERROR_MESSAGE_CHARS + "...".len());
        let warning = bounded.warnings.first().unwrap();
        assert_eq!(warning.chars().count(), MAX_WARNING_CHARS + "...".len());
        let command = bounded.borg_command.unwrap();
        assert_eq!(
            command.chars().count(),
            MAX_BORG_COMMAND_CHARS + "...".len()
        );
        assert_eq!(bounded.archive_name.as_deref(), Some("archive"));
        assert_eq!(bounded.run_id.as_deref(), Some("run"));
    }

    #[test]
    fn an_over_long_borg_version_is_cut() {
        let long = BackupReport {
            borg_version: Some("1".repeat(MAX_BORG_VERSION_CHARS * 2)),
            ..report("", Vec::new(), "")
        };
        let version = bounded_report(long).borg_version.unwrap();
        assert_eq!(
            version.chars().count(),
            MAX_BORG_VERSION_CHARS + "...".len()
        );
    }

    #[test]
    fn logged_text_cannot_forge_a_line_or_drive_a_terminal() {
        assert_eq!(
            Logged("failed\n2026 ERROR \u{1b}[2J").to_string(),
            "failed\\n2026 ERROR \\u{1b}[2J"
        );
        assert_eq!(
            Logged("gr\u{f6}\u{df}e: \"C:\\x\"").to_string(),
            "gr\u{f6}\u{df}e: \"C:\\x\""
        );
    }

    #[test]
    fn over_long_logged_text_is_cut() {
        let longest = "l".repeat(MAX_LOGGED_CHARS);
        assert_eq!(Logged(&longest).to_string(), longest);
        assert_eq!(
            Logged(&format!("{longest}l")).to_string(),
            format!("{longest}...")
        );
    }

    #[test]
    fn a_dump_report_is_cut_to_its_limits() {
        let long = "x".repeat(MAX_DUMP_NAME_CHARS + 10);
        let bounded = bounded_dump(DumpProgress {
            source: DatabaseSourceId {
                runtime: shared::database::DatabaseRuntime::Docker,
                namespace: long.clone(),
                name: long.clone(),
            },
            database: long,
            phase: shared::database::DumpPhase::Sending,
            elapsed_secs: u64::MAX,
            bytes: u64::MAX,
        });
        for name in [
            &bounded.source.namespace,
            &bounded.source.name,
            &bounded.database,
        ] {
            assert_eq!(name.chars().count(), MAX_DUMP_NAME_CHARS + "...".len());
        }
        assert_eq!(bounded.elapsed_secs, 30 * 24 * 60 * 60);
        assert_eq!(bounded.bytes, 9_007_199_254_740_991);
    }

    #[test]
    fn report_fields_within_their_limits_are_kept_as_sent() {
        let sent = report(
            "borg failed",
            vec!["file changed".to_owned()],
            "borg create",
        );
        let bounded = bounded_report(sent.clone());
        assert_eq!(bounded.error_message, sent.error_message);
        assert_eq!(bounded.warnings, sent.warnings);
        assert_eq!(bounded.borg_command, sent.borg_command);
        assert_eq!(bounded.borg_version, sent.borg_version);
    }

    #[test]
    fn warnings_past_the_limit_are_counted_instead_of_kept() {
        let warnings = (0..MAX_WARNINGS + 5).map(|i| format!("w{i}")).collect();
        let bounded = bounded_report(report("", warnings, ""));
        assert_eq!(bounded.warnings.len(), MAX_WARNINGS + 1);
        assert_eq!(
            bounded.warnings.last().map(String::as_str),
            Some("5 more warnings not shown")
        );
        assert_eq!(
            bounded.warnings.get(MAX_WARNINGS - 1).map(String::as_str),
            Some(format!("w{}", MAX_WARNINGS - 1).as_str())
        );
    }

    #[test]
    fn an_over_long_archive_name_is_dropped_not_cut() {
        let longest = "a".repeat(MAX_ARCHIVE_NAME_CHARS);
        assert_eq!(bounded_archive_name(longest.clone()), Some(longest.clone()));
        let over_long = BackupReport {
            archive_name: Some(format!("{longest}b")),
            ..report("", Vec::new(), "")
        };
        assert_eq!(bounded_report(over_long).archive_name, None);
    }

    #[test]
    fn a_single_warning_left_out_is_counted_in_the_singular() {
        let warnings = (0..=MAX_WARNINGS).map(|i| format!("w{i}")).collect();
        let bounded = bounded_report(report("", warnings, ""));
        assert_eq!(
            bounded.warnings.last().map(String::as_str),
            Some("1 more warning not shown")
        );
    }

    #[test]
    fn an_over_long_canary_nonce_is_cut() {
        let nonce = bounded_nonce("n".repeat(MAX_CANARY_NONCE_CHARS * 2));
        assert_eq!(nonce.chars().count(), MAX_CANARY_NONCE_CHARS + "...".len());
        let uuid = "8c6f1a52-3b1e-4f53-9d0a-2b7c5e4d1f60".to_owned();
        assert_eq!(bounded_nonce(uuid.clone()), uuid);
    }

    #[test]
    fn an_over_long_log_line_is_cut() {
        let line = bounded_log_line("y".repeat(MAX_BACKUP_LOG_LINE_CHARS * 2));
        assert_eq!(
            line.chars().count(),
            MAX_BACKUP_LOG_LINE_CHARS + "...".len()
        );
        assert_eq!(bounded_log_line("progress".to_owned()), "progress");
    }
}
