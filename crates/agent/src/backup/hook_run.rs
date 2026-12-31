// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! One pre- or post-backup command of a run, and the error it fails the run
//! with. A host and a schedule can both define commands, and a run takes those
//! of one or of both, so the error names the command by its position and by
//! where it is defined. The command's text stays out of it: it may hold a password,
//! and more people read a report than may read the commands.

use std::process::Output;

use shared::{
    borg::log_json::truncate_chars,
    hooks::{HookCommand, HookPhase, HookSource},
};

use super::{BackupError, BackupTarget, parse::MAX_FAILURE_CHARS};

/// What a shell exits with when it cannot find a command.
const COMMAND_NOT_FOUND: i32 = 127;

#[derive(Clone, Copy)]
pub(super) struct HookRun<'a> {
    pub(super) cmd: &'a HookCommand,
    pub(super) phase: HookPhase,
    /// Position among the commands of its phase, from 1.
    number: usize,
    total: usize,
    /// Where the command is defined, unless the server did not say.
    source: Option<HookSource>,
    target: &'a BackupTarget,
}

impl<'a> HookRun<'a> {
    /// The commands `target` runs in `phase`, in order.
    pub(super) fn all_of(
        target: &'a BackupTarget,
        phase: HookPhase,
    ) -> impl Iterator<Item = HookRun<'a>> {
        let each = target.hook_command_sources.as_ref();
        let (commands, sources) = match phase {
            HookPhase::PreBackup => (
                &target.pre_backup_commands,
                each.map(|sources| &sources.pre_backup),
            ),
            HookPhase::PostBackup => (
                &target.post_backup_commands,
                each.map(|sources| &sources.post_backup),
            ),
        };
        commands
            .iter()
            .enumerate()
            .map(move |(index, cmd)| HookRun {
                cmd,
                phase,
                number: index.saturating_add(1),
                total: commands.len(),
                source: sources.map_or(target.hook_source, |all| all.get(index).copied()),
                target,
            })
    }

    pub(super) fn timeout_seconds(&self) -> u32 {
        self.cmd.timeout_or(self.target.hook_timeout_seconds)
    }

    pub(super) fn timed_out(&self) -> BackupError {
        let what = format!("timed out after {} seconds", self.timeout_seconds());
        self.failure(&what, &[])
    }

    pub(super) fn failed(&self, output: &Output) -> BackupError {
        let what = match output.status.code() {
            Some(COMMAND_NOT_FOUND) => {
                format!("failed: command not found (exit code {COMMAND_NOT_FOUND})")
            }
            Some(code) => format!("failed with exit code {code}"),
            None => "was stopped by a signal".to_owned(),
        };
        // Truncate each stream independently rather than the combined
        // message: stderr usually carries the actual error, and a large
        // stdout must not be able to push it past the cutoff entirely.
        let printed: Vec<String> = [("stdout", &output.stdout), ("stderr", &output.stderr)]
            .into_iter()
            .map(|(name, bytes)| (name, String::from_utf8_lossy(bytes).trim().to_owned()))
            .filter(|(_, text)| !text.is_empty())
            .map(|(name, text)| format!("{name}:\n{}", truncate_chars(text, MAX_FAILURE_CHARS)))
            .collect();
        self.failure(&what, &printed)
    }

    fn failure(&self, what: &str, printed: &[String]) -> BackupError {
        let headline = format!(
            "{} command {} of {} {what}",
            self.phase, self.number, self.total
        );
        let lines: Vec<String> = std::iter::once(headline)
            .chain(self.defined_in())
            .chain(printed.iter().cloned())
            .collect();
        BackupError::HookFailed {
            message: lines.join("\n"),
            defined_in: self.source,
        }
    }

    fn defined_in(&self) -> Option<String> {
        let BackupTarget {
            hostname,
            schedule_name,
            hook_command_sources,
            ..
        } = self.target;
        self.source.map(|source| match source {
            HookSource::Host => format!("Defined in: host {hostname} (Sources > Files)."),
            HookSource::Schedule => {
                let schedule = if schedule_name.is_empty() {
                    "this schedule".to_owned()
                } else {
                    format!("schedule \"{schedule_name}\"")
                };
                let defined_in = format!("Defined in: {schedule} (own files).");
                if hook_command_sources.is_some() {
                    defined_in
                } else {
                    format!("{defined_in} The commands set on host {hostname} are not used.")
                }
            }
        })
    }
}
