// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The file set a backup schedule reads on one host.
//!
//! A host defines a file set under Sources > Files: paths, excludes, include
//! patterns, file change patterns and the commands that run around the
//! backup. A schedule takes that set as it is, defines its own set of the
//! same fields that replaces the host's as a whole, or reads no files at all
//! (see [`ScheduleFilesMode`]). The paths, excludes and patterns of the two
//! are never combined. The commands are only where a schedule with its own
//! files asks for the host's too (see [`FileSet::with_host_commands`]).

use shared::{
    hooks::{HookCommand, HookCommandSources, HookSource},
    types::{FileChangePattern, ScheduleFilesMode},
};
use sqlx::PgPool;

use super::{parse_raw_file_change_patterns, parse_raw_pattern_lines};
use crate::{db, error::ApiError};

/// What one backup reads as files and the commands that run around it.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct FileSet {
    pub paths: Vec<String>,
    pub excludes: Vec<String>,
    pub includes: Vec<String>,
    pub file_change_patterns: Vec<FileChangePattern>,
    pub pre_backup_commands: Vec<HookCommand>,
    pub post_backup_commands: Vec<HookCommand>,
    /// Where each command is defined, when they come from both sets.
    pub command_sources: Option<HookCommandSources>,
}

/// A schedule's own values for one host: the host's per-host override where
/// the schedule has one, else the schedule-wide value. Only paths can be
/// split per host in the UI; the other per-host rows are kept from schedules
/// whose hosts had different sets before files modes existed.
#[derive(Debug, Default)]
pub(super) struct OwnOverrides {
    pub paths: Vec<String>,
    pub excludes_raw: Option<String>,
    pub includes_raw: Option<String>,
    pub file_change_patterns_raw: Option<String>,
    pub commands: Option<db::PerAgentCommands>,
}

impl FileSet {
    /// The host's own file set, as its Sources > Files defines it.
    pub(super) fn of_host(agent: &db::AgentRow) -> Self {
        Self {
            paths: agent.default_backup_paths.clone(),
            excludes: agent.default_exclude_patterns.clone(),
            includes: agent.default_include_patterns.clone(),
            file_change_patterns: parse_raw_file_change_patterns(
                &agent.default_file_change_patterns_raw,
            ),
            pre_backup_commands: agent.default_pre_backup_commands.0.clone(),
            post_backup_commands: agent.default_post_backup_commands.0.clone(),
            command_sources: None,
        }
    }

    /// The schedule's own file set on one host.
    pub(super) fn of_schedule(schedule: &db::ScheduleRow, overrides: OwnOverrides) -> Self {
        let (pre_backup_commands, post_backup_commands) = overrides.commands.map_or_else(
            || {
                (
                    schedule.pre_backup_commands.0.clone(),
                    schedule.post_backup_commands.0.clone(),
                )
            },
            |c| (c.pre_backup_commands, c.post_backup_commands),
        );
        Self {
            paths: overrides.paths,
            excludes: parse_raw_pattern_lines(
                overrides
                    .excludes_raw
                    .as_deref()
                    .unwrap_or(&schedule.exclude_patterns_raw),
            ),
            includes: parse_raw_pattern_lines(
                overrides
                    .includes_raw
                    .as_deref()
                    .unwrap_or(&schedule.include_patterns_raw),
            ),
            file_change_patterns: parse_raw_file_change_patterns(
                overrides
                    .file_change_patterns_raw
                    .as_deref()
                    .unwrap_or(&schedule.file_change_patterns_raw),
            ),
            pre_backup_commands,
            post_backup_commands,
            command_sources: None,
        }
    }

    /// The same set with its pre- and post-backup commands left out.
    pub(super) fn without_commands(self) -> Self {
        Self {
            pre_backup_commands: Vec::new(),
            post_backup_commands: Vec::new(),
            ..self
        }
    }

    /// The same set with the host's commands around its own: the host's
    /// pre-backup commands run first and its post-backup commands last, so
    /// what the host prepares is there for the schedule's commands and is
    /// only undone after them.
    pub(super) fn with_host_commands(self, agent: &db::AgentRow) -> Self {
        let (host_pre, own_pre) = merge_repeats(
            &agent.default_pre_backup_commands.0,
            self.pre_backup_commands,
        );
        let (host_post, own_post) = merge_repeats(
            &agent.default_post_backup_commands.0,
            self.post_backup_commands,
        );
        let sources = |source, commands: &[HookCommand]| vec![source; commands.len()];
        let command_sources = HookCommandSources {
            pre_backup: [
                sources(HookSource::Host, &host_pre),
                sources(HookSource::Schedule, &own_pre),
            ]
            .concat(),
            post_backup: [
                sources(HookSource::Schedule, &own_post),
                sources(HookSource::Host, &host_post),
            ]
            .concat(),
        };
        Self {
            pre_backup_commands: [host_pre, own_pre].concat(),
            post_backup_commands: [own_post, host_post].concat(),
            command_sources: Some(command_sources),
            ..self
        }
    }

    /// The excludes borg runs with: the server-wide list unless the schedule
    /// ignores it, then the set's own, each pattern once.
    pub(super) fn exclude_patterns(
        &self,
        global_excludes: &[String],
        ignore_global: bool,
    ) -> Vec<String> {
        let mut seen = std::collections::HashSet::new();
        global_excludes
            .iter()
            .filter(|_| !ignore_global)
            .chain(&self.excludes)
            .filter(|pattern| seen.insert(pattern.as_str()))
            .cloned()
            .collect()
    }
}

/// Takes out of `own` every command that `host` has too, so it runs once, in
/// the host's place. Each copy on the host stands in for one in `own`: a
/// command `own` has more often keeps the copies beyond the host's. A timeout
/// the schedule sets on such a command wins over the host's.
/// `commandsMissingFrom` in `frontend/src/utils/hookCommands.ts` matches them
/// the same way.
fn merge_repeats(
    host: &[HookCommand],
    mut own: Vec<HookCommand>,
) -> (Vec<HookCommand>, Vec<HookCommand>) {
    let mut host = host.to_vec();
    let mut unmatched: Vec<&mut HookCommand> = host.iter_mut().collect();
    own.retain(|command| {
        let Some(index) = unmatched
            .iter()
            .position(|h| h.command.trim() == command.command.trim())
        else {
            return true;
        };
        let repeated = unmatched.remove(index);
        repeated.timeout_seconds = command.timeout_seconds.or(repeated.timeout_seconds);
        false
    });
    (host, own)
}

/// The file set `schedule` reads on `agent`.
pub(super) async fn resolve(
    pool: &PgPool,
    schedule: &db::ScheduleRow,
    agent: &db::AgentRow,
) -> Result<FileSet, ApiError> {
    match schedule.files_mode {
        ScheduleFilesMode::Host if schedule.run_host_commands => Ok(FileSet::of_host(agent)),
        ScheduleFilesMode::Host => Ok(FileSet::of_host(agent).without_commands()),
        ScheduleFilesMode::Own => {
            let overrides = own_overrides(pool, schedule.id, agent.id).await?;
            let files = FileSet::of_schedule(schedule, overrides);
            Ok(if schedule.run_host_commands_with_own_files {
                files.with_host_commands(agent)
            } else {
                files
            })
        }
        ScheduleFilesMode::Off => Ok(FileSet::default()),
    }
}

async fn own_overrides(
    pool: &PgPool,
    schedule_id: i64,
    agent_id: i64,
) -> Result<OwnOverrides, ApiError> {
    let per_agent_paths =
        db::list_backup_sources_for_schedule_agent(pool, schedule_id, agent_id).await?;
    let paths = if per_agent_paths.is_empty() {
        db::list_backup_sources_for_schedule(pool, schedule_id).await?
    } else {
        per_agent_paths
    };
    Ok(OwnOverrides {
        paths,
        excludes_raw: db::get_per_agent_excludes_raw(pool, schedule_id, agent_id).await?,
        includes_raw: db::get_per_agent_includes_raw(pool, schedule_id, agent_id).await?,
        file_change_patterns_raw: db::get_per_agent_file_change_patterns_raw(
            pool,
            schedule_id,
            agent_id,
        )
        .await?,
        commands: db::get_per_agent_commands(pool, schedule_id, agent_id).await?,
    })
}

#[cfg(test)]
mod tests;
