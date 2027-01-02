// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use std::collections::HashSet;

use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use serde::{Deserialize, Serialize};
use shared::{
    borg::Borg1Feature,
    hooks::{HookCommand, MAX_HOOK_COMMAND_TIMEOUT_SECONDS},
    responses::{
        CatchUpSourceResponse, CronPreviewResponse, DeleteFailedReportsResponse,
        FailedReportCountResponse, PerAgentBackupSourcesResponse, PerAgentCommandsResponse,
        PerAgentExcludePatternsResponse, PerAgentFileChangePatternsResponse,
        PerAgentIncludePatternsResponse, ReportListResponse, ScheduleBackupSourcesResponse,
        ScheduleCatchUpSourcesResponse, ScheduleRepoResponse, ScheduleTargetResponse,
    },
    restore_test::MAX_RESTORE_TEST_INTERVAL_DAYS,
    schedule::{calculate_next_run, cron_status, validate_cron},
    snapshot::{DEFAULT_LVM_SNAPSHOT_PERCENT, FsSnapshotMode, is_valid_lvm_snapshot_percent},
    time::Timestamp,
    types::{CronStatus, OnFailure, RepoId, ScheduleFilesMode, ScheduleType, ScheduleWakeOverride},
};
use sqlx::{PgConnection, PgPool};

/// Pausing every schedule at once.
pub mod pause;
pub(crate) mod retention;
pub mod templates;
mod text_limits;

use self::{retention::KeepCounts, text_limits::ScheduleTextFields};
use super::reports::row_to_report_response;

/// A schedule as the API serves it: the stored row, plus whether its cron
/// expression still parses. The parser has become stricter over time, and a
/// schedule saved with an expression it now refuses never runs again, so the
/// UI has to be able to point at it.
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct ScheduleView {
    /// The schedule as stored.
    #[serde(flatten)]
    pub schedule: ScheduleRow,
    /// Whether `cron_expression` still parses, and the parser's reason when
    /// it does not.
    pub cron_status: CronStatus,
}

impl From<ScheduleRow> for ScheduleView {
    fn from(schedule: ScheduleRow) -> Self {
        let cron_status = cron_status(&schedule.cron_expression);
        Self {
            schedule,
            cron_status,
        }
    }
}

impl From<db::ScheduleTargetRow> for ScheduleTargetResponse {
    fn from(t: db::ScheduleTargetRow) -> Self {
        Self {
            agent_id: t.agent_id,
            execution_order: t.execution_order,
            catch_up_pending_for: t.catch_up_pending_for,
        }
    }
}

impl From<db::ScheduleRepoRow> for ScheduleRepoResponse {
    fn from(t: db::ScheduleRepoRow) -> Self {
        Self {
            repo_id: t.repo_id,
            execution_order: t.execution_order,
            required: t.required,
            catch_up_pending_for: t.catch_up_pending_for,
        }
    }
}

impl From<db::PerAgentBackupSources> for PerAgentBackupSourcesResponse {
    fn from(s: db::PerAgentBackupSources) -> Self {
        Self {
            agent_id: s.agent_id,
            paths: s.paths,
        }
    }
}

impl From<db::PerAgentExcludePatterns> for PerAgentExcludePatternsResponse {
    fn from(e: db::PerAgentExcludePatterns) -> Self {
        Self {
            agent_id: e.agent_id,
            raw_text: e.raw_text,
        }
    }
}

impl From<db::PerAgentIncludePatterns> for PerAgentIncludePatternsResponse {
    fn from(i: db::PerAgentIncludePatterns) -> Self {
        Self {
            agent_id: i.agent_id,
            raw_text: i.raw_text,
        }
    }
}

impl From<db::PerAgentCommands> for PerAgentCommandsResponse {
    fn from(c: db::PerAgentCommands) -> Self {
        Self {
            agent_id: c.agent_id,
            pre_backup_commands: c.pre_backup_commands,
            post_backup_commands: c.post_backup_commands,
        }
    }
}

impl From<db::PerAgentFileChangePatterns> for PerAgentFileChangePatternsResponse {
    fn from(f: db::PerAgentFileChangePatterns) -> Self {
        Self {
            agent_id: f.agent_id,
            raw_text: f.raw_text,
        }
    }
}
use uuid::Uuid;

use super::{
    auth::AuthUser,
    helpers,
    permissions::{check_agents_visible, check_repo_permission, get_visible_schedule},
    principal,
    read_scope::{readable_repos, visible_schedules},
};
use crate::{
    AppState, config_assembler,
    db::{self, ScheduleParams, ScheduleRow},
    error::{ApiError, ApiJson},
    run_dispatch,
    ssh::{self, TestConnectionRequest},
};

/// Per-agent backup sources for a schedule target.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct AgentBackupSources {
    /// The agent's ID.
    pub agent_id: i64,
    /// Paths to back up on this agent.
    pub paths: Vec<String>,
}

/// Per-agent exclude patterns for a schedule target.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct AgentExcludePatterns {
    /// The agent's ID.
    pub agent_id: i64,
    /// Raw exclude pattern text.
    pub raw_text: String,
}

/// Per-agent include patterns for a schedule target.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct AgentIncludePatterns {
    /// The agent's ID.
    pub agent_id: i64,
    /// Raw include pattern text.
    pub raw_text: String,
}

/// Per-agent pre/post backup commands for a schedule target.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct AgentCommands {
    /// The agent's ID.
    pub agent_id: i64,
    /// Commands to run before the backup.
    pub pre_backup_commands: Vec<HookCommand>,
    /// Commands to run after the backup.
    pub post_backup_commands: Vec<HookCommand>,
}

/// Per-agent file change detection patterns for a schedule target.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct AgentFileChangePatterns {
    /// The agent's ID.
    pub agent_id: i64,
    /// Raw file change pattern text.
    pub raw_text: String,
}

/// One repository a schedule writes into.
#[derive(Debug, Clone, Deserialize, utoipa::ToSchema)]
pub struct ScheduleRepoInput {
    /// Repository ID.
    pub repo_id: i64,
    /// Whether a failure on this repository fails the whole run. Defaults to
    /// true; a best-effort target only warns and never stops the run.
    pub required: Option<bool>,
}

/// The settings [`CreateScheduleRequest`] and [`UpdateScheduleRequest`] share.
/// Every one is optional: left out on create it takes its default, left out on
/// update it keeps the schedule's current value.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct ScheduleSettingsRequest {
    /// Whether canary backups are enabled (defaults to true on create).
    pub canary_enabled: Option<bool>,
    /// Whether this schedule stages the host's virtual machines before
    /// backing up: the ones each host includes.
    pub vm_snapshot_enabled: Option<bool>,
    /// Whether this schedule dumps the host's databases into its archive.
    pub database_backup_enabled: Option<bool>,
    /// Whether this schedule's backups read from filesystem snapshots of
    /// their sources.
    pub fs_snapshot: Option<FsSnapshotMode>,
    /// Size of an LVM snapshot, in percent of the volume it snapshots: 1 to
    /// 100.
    pub lvm_snapshot_percent: Option<u8>,
    /// Where the schedule's files come from: each host's own file set, the
    /// schedule's own set instead, or none. Left out on create, a schedule
    /// that sends paths of its own takes its own files and any other takes
    /// each host's.
    pub files_mode: Option<ScheduleFilesMode>,
    /// Whether a schedule taking each host's files runs the hosts' pre- and
    /// post-backup commands (defaults to true). Has no effect on a schedule
    /// with its own files, see `run_host_commands_with_own_files`.
    pub run_host_commands: Option<bool>,
    /// Whether a schedule with its own files also runs the hosts' pre- and
    /// post-backup commands, around its own (defaults to false).
    pub run_host_commands_with_own_files: Option<bool>,
    /// Raw exclude pattern text.
    pub exclude_patterns_raw: Option<String>,
    /// Raw include pattern text, rescuing paths from a broader exclude.
    pub include_patterns_raw: Option<String>,
    /// Whether to ignore global excludes.
    pub ignore_global_excludes: Option<bool>,
    /// Number of hourly backups to keep, 0 to 1000000.
    #[schema(minimum = 0, maximum = 1_000_000)]
    pub keep_hourly: Option<i32>,
    /// Number of daily backups to keep, 0 to 1000000.
    #[schema(minimum = 0, maximum = 1_000_000)]
    pub keep_daily: Option<i32>,
    /// Number of weekly backups to keep, 0 to 1000000.
    #[schema(minimum = 0, maximum = 1_000_000)]
    pub keep_weekly: Option<i32>,
    /// Number of monthly backups to keep, 0 to 1000000.
    #[schema(minimum = 0, maximum = 1_000_000)]
    pub keep_monthly: Option<i32>,
    /// Number of yearly backups to keep, 0 to 1000000.
    #[schema(minimum = 0, maximum = 1_000_000)]
    pub keep_yearly: Option<i32>,
    /// Whether compaction is enabled.
    pub compact_enabled: Option<bool>,
    /// Rate limit in KB/s.
    pub rate_limit_kbps: Option<u32>,
    /// Commands to run before the backup.
    pub pre_backup_commands: Option<Vec<HookCommand>>,
    /// Commands to run after the backup.
    pub post_backup_commands: Option<Vec<HookCommand>>,
    /// Timeout in seconds applied to each pre/post-backup hook command.
    pub hook_timeout_seconds: Option<i32>,
    /// Days between two tests that restore a sample of the newest archives,
    /// 0 to 365. 0, the default on create, turns them off.
    #[schema(minimum = 0, maximum = 365)]
    pub restore_test_interval_days: Option<i32>,
}

impl ScheduleSettingsRequest {
    /// The pre- and post-backup commands a new schedule starts with, none
    /// where the request names none, once each is known to be valid.
    fn new_hook_commands(&self) -> Result<(Vec<HookCommand>, Vec<HookCommand>), ApiError> {
        let pre_backup_commands = self.pre_backup_commands.clone().unwrap_or_default();
        let post_backup_commands = self.post_backup_commands.clone().unwrap_or_default();
        validate_hook_commands(&pre_backup_commands)?;
        validate_hook_commands(&post_backup_commands)?;
        Ok((pre_backup_commands, post_backup_commands))
    }
}

/// The per-agent overrides a create or update request sends.
struct PerAgentOverrides<'a> {
    sources: Option<&'a [AgentBackupSources]>,
    excludes: Option<&'a [AgentExcludePatterns]>,
    includes: Option<&'a [AgentIncludePatterns]>,
    commands: Option<&'a [AgentCommands]>,
    file_change_patterns: Option<&'a [AgentFileChangePatterns]>,
}

impl PerAgentOverrides<'_> {
    /// Refuses an override for an agent the schedule does not run on. Which
    /// agents the caller may point the schedule at is checked for its targets
    /// alone, so this is also what keeps them from storing paths or commands
    /// for an agent they cannot see. An agent that does not exist gets the
    /// same answer.
    fn check_targeted(&self, targets: &[i64]) -> Result<(), ApiError> {
        let sources = self.sources.unwrap_or_default().iter().map(|o| o.agent_id);
        let excludes = self.excludes.unwrap_or_default().iter().map(|o| o.agent_id);
        let includes = self.includes.unwrap_or_default().iter().map(|o| o.agent_id);
        let commands = self.commands.unwrap_or_default().iter().map(|o| o.agent_id);
        let file_change_patterns = self
            .file_change_patterns
            .unwrap_or_default()
            .iter()
            .map(|o| o.agent_id);
        sources
            .chain(excludes)
            .chain(includes)
            .chain(commands)
            .chain(file_change_patterns)
            .find(|agent_id| !targets.contains(agent_id))
            .map_or(Ok(()), |agent_id| {
                Err(ApiError::BadRequest(format!(
                    "per-agent settings name agent {agent_id}, which this schedule does not run on"
                )))
            })
    }
}

impl<'a> From<&'a CreateScheduleRequest> for PerAgentOverrides<'a> {
    fn from(req: &'a CreateScheduleRequest) -> Self {
        Self {
            sources: req.backup_sources_per_agent.as_deref(),
            excludes: req.exclude_patterns_per_agent.as_deref(),
            includes: req.include_patterns_per_agent.as_deref(),
            commands: req.commands_per_agent.as_deref(),
            file_change_patterns: req.file_change_patterns_per_agent.as_deref(),
        }
    }
}

impl<'a> From<&'a UpdateScheduleRequest> for PerAgentOverrides<'a> {
    fn from(req: &'a UpdateScheduleRequest) -> Self {
        Self {
            sources: req.backup_sources_per_agent.as_deref(),
            excludes: req.exclude_patterns_per_agent.as_deref(),
            includes: req.include_patterns_per_agent.as_deref(),
            commands: req.commands_per_agent.as_deref(),
            file_change_patterns: req.file_change_patterns_per_agent.as_deref(),
        }
    }
}

/// Request payload for creating a new backup schedule.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct CreateScheduleRequest {
    /// IDs of agents to assign as targets.
    pub agent_ids: Vec<i64>,
    /// Repository ID to back up to. When `repo_targets` is given, this is
    /// ignored in favour of that list's first *required* entry, which becomes
    /// the schedule's denormalised primary.
    pub repo_id: i64,
    /// Every repository this schedule writes into, in write order. Omit for a
    /// single-target schedule writing to `repo_id`.
    pub repo_targets: Option<Vec<ScheduleRepoInput>>,
    /// Optional display name for the schedule.
    pub name: Option<String>,
    /// Schedule type (backup, check, verify).
    #[schema(value_type = Option<String>)]
    pub schedule_type: Option<ScheduleType>,
    /// Cron expression defining the schedule.
    pub cron_expression: String,
    /// Whether the schedule is enabled (defaults to true).
    pub enabled: Option<bool>,
    /// The settings creating and updating a schedule both take.
    #[serde(flatten)]
    pub settings: ScheduleSettingsRequest,
    /// How many consecutive missed backups this schedule tolerates before it
    /// is marked failed and auto-disabled (defaults to 3).
    pub missed_backup_threshold: Option<i32>,
    /// How much time, in minutes, must be left before the next scheduled run for a
    /// catch-up to still start (defaults to 120).
    pub catch_up_min_lead_minutes: Option<i32>,
    /// Backup sources (schedule-level).
    pub backup_sources: Option<Vec<String>>,
    /// Per-agent backup sources.
    pub backup_sources_per_agent: Option<Vec<AgentBackupSources>>,
    /// Per-agent exclude patterns.
    pub exclude_patterns_per_agent: Option<Vec<AgentExcludePatterns>>,
    /// Per-agent include patterns.
    pub include_patterns_per_agent: Option<Vec<AgentIncludePatterns>>,
    /// Per-agent pre/post commands.
    pub commands_per_agent: Option<Vec<AgentCommands>>,
    /// Raw file change detection pattern text (schedule-level).
    pub file_change_patterns_raw: Option<String>,
    /// Per-agent file change patterns.
    pub file_change_patterns_per_agent: Option<Vec<AgentFileChangePatterns>>,
    /// Behaviour when the backup fails.
    #[schema(value_type = Option<String>)]
    pub on_failure: Option<OnFailure>,
    /// Whether this schedule wakes the hosts it needs, overriding the hosts'
    /// own defaults (defaults to `host_default`).
    #[schema(value_type = Option<String>)]
    pub wake_override: Option<ScheduleWakeOverride>,
}

/// Request payload for updating an existing schedule.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct UpdateScheduleRequest {
    /// Optional new display name.
    pub name: Option<String>,
    /// Updated cron expression.
    pub cron_expression: String,
    /// New repository ID to assign. Replaces the whole target list; send
    /// `repo_targets` instead to keep more than one.
    pub repo_id: Option<i64>,
    /// Replacement list of repositories this schedule writes into, in write
    /// order. Takes precedence over `repo_id`.
    pub repo_targets: Option<Vec<ScheduleRepoInput>>,
    /// Whether the schedule is enabled. Left unchanged when omitted.
    pub enabled: Option<bool>,
    /// The settings creating and updating a schedule both take. Each one
    /// omitted keeps the schedule's current value.
    #[serde(flatten)]
    pub settings: ScheduleSettingsRequest,
    /// How many consecutive missed backups this schedule tolerates before it
    /// is marked failed and auto-disabled.
    pub missed_backup_threshold: Option<i32>,
    /// How much time, in minutes, must be left before the next scheduled run for a
    /// catch-up to still start.
    pub catch_up_min_lead_minutes: Option<i32>,
    /// Backup sources (schedule-level, replaces all).
    pub backup_sources: Option<Vec<String>>,
    /// Per-agent backup sources (replaces all).
    pub backup_sources_per_agent: Option<Vec<AgentBackupSources>>,
    /// Per-agent exclude patterns (replaces all).
    pub exclude_patterns_per_agent: Option<Vec<AgentExcludePatterns>>,
    /// Per-agent include patterns (replaces all).
    pub include_patterns_per_agent: Option<Vec<AgentIncludePatterns>>,
    /// Per-agent pre/post commands (replaces all).
    pub commands_per_agent: Option<Vec<AgentCommands>>,
    /// Raw file change pattern text (schedule-level). Left unchanged when
    /// omitted; send an empty string to clear it.
    pub file_change_patterns_raw: Option<String>,
    /// Per-agent file change patterns (replaces all).
    pub file_change_patterns_per_agent: Option<Vec<AgentFileChangePatterns>>,
    /// Agent IDs to assign as targets (replaces all).
    pub agent_ids: Option<Vec<i64>>,
    /// Behaviour when the backup fails.
    #[schema(value_type = Option<String>)]
    pub on_failure: Option<OnFailure>,
    /// Whether this schedule wakes the hosts it needs, overriding the hosts'
    /// own defaults. Left unchanged when omitted.
    #[schema(value_type = Option<String>)]
    pub wake_override: Option<ScheduleWakeOverride>,
}

/// An update's raw pattern text for a field, falling back to what the
/// schedule already has when the request omits it.
fn effective_raw(requested: Option<&String>, existing: &str) -> String {
    requested.cloned().unwrap_or_else(|| existing.to_owned())
}

/// The values an update actually applies once every field's `Option` is
/// resolved against what the schedule already has, and validated.
struct EffectiveScheduleValues {
    name: String,
    exclude_patterns_raw: String,
    include_patterns_raw: String,
    pre_backup_commands: Vec<HookCommand>,
    post_backup_commands: Vec<HookCommand>,
    hook_timeout_seconds: i32,
    missed_backup_threshold: i32,
    catch_up_min_lead_minutes: i32,
    restore_test_interval_days: i32,
    on_failure: OnFailure,
    file_change_patterns_raw: String,
}

fn resolve_effective_schedule_values(
    req: &UpdateScheduleRequest,
    existing: &db::ScheduleRow,
) -> Result<EffectiveScheduleValues, ApiError> {
    let pre_backup_commands = req
        .settings
        .pre_backup_commands
        .clone()
        .unwrap_or_else(|| existing.pre_backup_commands.0.clone());
    let post_backup_commands = req
        .settings
        .post_backup_commands
        .clone()
        .unwrap_or_else(|| existing.post_backup_commands.0.clone());
    validate_hook_commands(&pre_backup_commands)?;
    validate_hook_commands(&post_backup_commands)?;

    Ok(EffectiveScheduleValues {
        name: req.name.clone().unwrap_or_else(|| existing.name.clone()),
        exclude_patterns_raw: effective_raw(
            req.settings.exclude_patterns_raw.as_ref(),
            &existing.exclude_patterns_raw,
        ),
        include_patterns_raw: effective_raw(
            req.settings.include_patterns_raw.as_ref(),
            &existing.include_patterns_raw,
        ),
        pre_backup_commands,
        post_backup_commands,
        hook_timeout_seconds: validate_hook_timeout_seconds(
            req.settings
                .hook_timeout_seconds
                .unwrap_or(existing.hook_timeout_seconds),
        )?,
        missed_backup_threshold: validate_missed_backup_threshold(
            req.missed_backup_threshold
                .unwrap_or(existing.missed_backup_threshold),
        )?,
        catch_up_min_lead_minutes: validate_catch_up_min_lead_minutes(
            req.catch_up_min_lead_minutes
                .unwrap_or(existing.catch_up_min_lead_minutes),
        )?,
        restore_test_interval_days: validate_restore_test_interval(
            req.settings
                .restore_test_interval_days
                .unwrap_or(existing.restore_test_interval_days),
        )?,
        on_failure: req.on_failure.unwrap_or(existing.on_failure),
        file_change_patterns_raw: effective_raw(
            req.file_change_patterns_raw.as_ref(),
            &existing.file_change_patterns_raw,
        ),
    })
}

#[utoipa::path(
    get,
    path = "/api/schedules",
    tag = "Schedules",
    operation_id = "listSchedules",
    responses(
        (status = 200, description = "List of schedules", body = Vec<ScheduleView>),
        (status = 401, description = "Unauthorized"),
    )
)]
/// List all schedules visible to the current user.
///
/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn list_schedules(
    State(state): State<AppState>,
    auth: AuthUser,
) -> Result<Json<Vec<ScheduleView>>, ApiError> {
    let scope = visible_schedules(&state.pool, auth.principal()).await?;
    let visible = db::list_schedules(&state.pool)
        .await?
        .into_iter()
        .filter(|schedule| scope.allows(schedule.id))
        .map(ScheduleView::from)
        .collect();
    Ok(Json(visible))
}

/// Why a new backup schedule could never back anything up, if it could not.
///
/// What it needs depends on where its files come from: its own files need a
/// path, each host's files need the host to list some, and a schedule that
/// reads no files has to take virtual machines or databases instead.
fn backup_sources_problem(
    files_mode: ScheduleFilesMode,
    has_own_paths: bool,
    takes_vms_or_databases: bool,
    host_has_paths: impl FnOnce() -> bool,
) -> Option<&'static str> {
    match files_mode {
        ScheduleFilesMode::Own if !has_own_paths => {
            Some("a schedule with its own files needs at least one backup path")
        }
        ScheduleFilesMode::Host if !host_has_paths() => {
            Some("a schedule taking each host's files needs every host to list backup paths")
        }
        ScheduleFilesMode::Off if !takes_vms_or_databases => {
            Some("a schedule that reads no files has to back up virtual machines or databases")
        }
        ScheduleFilesMode::Own | ScheduleFilesMode::Host | ScheduleFilesMode::Off => None,
    }
}

/// A backup schedule needs something to back up. Checked before the schedule
/// is written, so one that could never back anything up is refused rather
/// than created and left to fail at run time.
async fn ensure_backup_sources_available(
    state: &AppState,
    req: &CreateScheduleRequest,
    schedule_type: ScheduleType,
) -> Result<(), ApiError> {
    if schedule_type != ScheduleType::Backup {
        return Ok(());
    }
    let has_own_paths = req.backup_sources.as_ref().is_some_and(|v| !v.is_empty())
        || req
            .backup_sources_per_agent
            .as_ref()
            .is_some_and(|entries| entries.iter().any(|entry| !entry.paths.is_empty()));
    if req.agent_ids.is_empty() {
        return Err(ApiError::BadRequest(
            "agent_ids must contain at least one entry".into(),
        ));
    }
    let files_mode = req
        .settings
        .files_mode
        .unwrap_or_else(|| default_files_mode(req));
    if req.settings.files_mode.is_none()
        && files_mode == ScheduleFilesMode::Host
        && sets_own_file_rules(req)
    {
        return Err(ApiError::BadRequest(
            "excludes, include patterns, file change patterns and commands are only used with the \
             schedule's own files: set files_mode to \"own\" and give it backup paths"
                .into(),
        ));
    }
    // Every host has to list paths: one that lists none would back up nothing.
    let hosts_have_paths = if files_mode == ScheduleFilesMode::Host {
        hosts_have_paths(state, &req.agent_ids).await?
    } else {
        true
    };
    let takes_vms_or_databases = req.settings.vm_snapshot_enabled.unwrap_or(false)
        || req.settings.database_backup_enabled.unwrap_or(false);
    backup_sources_problem(files_mode, has_own_paths, takes_vms_or_databases, || {
        hosts_have_paths
    })
    .map_or(Ok(()), |problem| Err(ApiError::BadRequest(problem.into())))
}

/// Whether a create request sets any of the rules that only a schedule's own
/// files use (excludes, include and file change patterns, commands), shared
/// or per host. A pattern text of only blank and `#` comment lines sets none.
fn sets_own_file_rules(req: &CreateScheduleRequest) -> bool {
    fn has_patterns(raw: &str) -> bool {
        raw.lines()
            .map(str::trim)
            .any(|line| !line.is_empty() && !line.starts_with('#'))
    }
    let text = |raw: &Option<String>| raw.as_deref().is_some_and(has_patterns);
    let commands = |list: &Option<Vec<HookCommand>>| list.as_ref().is_some_and(|l| !l.is_empty());
    text(&req.settings.exclude_patterns_raw)
        || text(&req.settings.include_patterns_raw)
        || text(&req.file_change_patterns_raw)
        || commands(&req.settings.pre_backup_commands)
        || commands(&req.settings.post_backup_commands)
        || req
            .exclude_patterns_per_agent
            .as_ref()
            .is_some_and(|all| all.iter().any(|e| has_patterns(&e.raw_text)))
        || req
            .include_patterns_per_agent
            .as_ref()
            .is_some_and(|all| all.iter().any(|e| has_patterns(&e.raw_text)))
        || req
            .file_change_patterns_per_agent
            .as_ref()
            .is_some_and(|all| all.iter().any(|e| has_patterns(&e.raw_text)))
        || req.commands_per_agent.as_ref().is_some_and(|all| {
            all.iter()
                .any(|e| !e.pre_backup_commands.is_empty() || !e.post_backup_commands.is_empty())
        })
}

/// Whether every one of `agent_ids` lists backup paths of its own.
async fn hosts_have_paths(state: &AppState, agent_ids: &[i64]) -> Result<bool, ApiError> {
    for &agent_id in agent_ids {
        if db::get_agent_by_id(&state.pool, agent_id)
            .await?
            .default_backup_paths
            .is_empty()
        {
            return Ok(false);
        }
    }
    Ok(true)
}

/// The update-side twin of [`ensure_backup_sources_available`]: an edit must
/// not leave a backup schedule with nothing to back up either. Fields the
/// request leaves out keep their stored values. Each host's files are only
/// checked when the edit switches the schedule to them, so an unrelated edit
/// (retargeting included) is never refused over a host's own settings.
async fn ensure_updated_backup_sources_available(
    state: &AppState,
    req: &UpdateScheduleRequest,
    existing: &db::ScheduleRow,
) -> Result<(), ApiError> {
    if existing.schedule_type != ScheduleType::Backup {
        return Ok(());
    }
    let files_mode = req.settings.files_mode.unwrap_or(existing.files_mode);
    let shared_paths = match &req.backup_sources {
        Some(paths) => !paths.is_empty(),
        None => !db::list_backup_sources_for_schedule(&state.pool, existing.id)
            .await?
            .is_empty(),
    };
    let per_agent_paths = match &req.backup_sources_per_agent {
        Some(entries) => entries.iter().any(|entry| !entry.paths.is_empty()),
        None => db::list_all_per_agent_backup_sources_for_schedule(&state.pool, existing.id)
            .await?
            .iter()
            .any(|entry| !entry.paths.is_empty()),
    };
    let takes_vms_or_databases = req
        .settings
        .vm_snapshot_enabled
        .unwrap_or(existing.vm_snapshot_enabled)
        || req
            .settings
            .database_backup_enabled
            .unwrap_or(existing.database_backup_enabled);
    let host_has_paths = if files_mode == ScheduleFilesMode::Host {
        switched_hosts_have_paths(state, req, existing).await?
    } else {
        true
    };
    backup_sources_problem(
        files_mode,
        shared_paths || per_agent_paths,
        takes_vms_or_databases,
        || host_has_paths,
    )
    .map_or(Ok(()), |problem| Err(ApiError::BadRequest(problem.into())))
}

/// Whether the hosts an edit switches to their own files list paths there.
/// Only a switch is checked: an edit that only changes the targets of a
/// schedule already on the hosts' files is not, so a schedule can be moved
/// to a host whose paths are set up afterwards. A switch that leaves the
/// schedule with no target at all has no host to read.
async fn switched_hosts_have_paths(
    state: &AppState,
    req: &UpdateScheduleRequest,
    existing: &db::ScheduleRow,
) -> Result<bool, ApiError> {
    if existing.files_mode == ScheduleFilesMode::Host {
        return Ok(true);
    }
    let targets: Vec<i64> = match req.agent_ids.as_deref() {
        Some(ids) if !ids.is_empty() => ids.to_vec(),
        Some(_) | None => db::list_schedule_targets(&state.pool, existing.id)
            .await?
            .iter()
            .map(|target| target.agent_id)
            .collect(),
    };
    if targets.is_empty() {
        return Ok(false);
    }
    hosts_have_paths(state, &targets).await
}

/// Normalises the repositories a create/update request asks for into
/// `(repo_id, required)` pairs in write order.
///
/// `repo_targets` wins when present; otherwise the request is a single-target
/// one and `fallback_repo_id` is that target. Rejects a list that is empty,
/// names the same repository twice, or leaves no required target - the last
/// would let a run report success without a single copy having been written.
fn resolve_repo_targets(
    repo_targets: Option<&[ScheduleRepoInput]>,
    fallback_repo_id: Option<i64>,
) -> Result<Vec<(i64, bool)>, ApiError> {
    let Some(targets) = repo_targets else {
        return Ok(fallback_repo_id.map_or_else(Vec::new, |repo_id| vec![(repo_id, true)]));
    };
    if targets.is_empty() {
        return Err(ApiError::BadRequest(
            "repo_targets must contain at least one entry".into(),
        ));
    }
    let resolved: Vec<(i64, bool)> = targets
        .iter()
        .map(|t| (t.repo_id, t.required.unwrap_or(true)))
        .collect();
    let unique: HashSet<i64> = resolved.iter().map(|(id, _)| *id).collect();
    if unique.len() != resolved.len() {
        return Err(ApiError::BadRequest(
            "repo_targets must not name the same repository twice".into(),
        ));
    }
    if !resolved.iter().any(|(_, required)| *required) {
        return Err(ApiError::BadRequest(
            "at least one target repository must be required".into(),
        ));
    }
    Ok(resolved)
}

/// The schedule's primary target: the first *required* repository in write
/// order, not simply the first one.
///
/// `schedules.repo_id` is the denormalised primary, and health summaries,
/// quota accounting and reports key off it - pointing it at a best-effort
/// target would key them to the copy the schedule is explicitly allowed to
/// lose. Write order stays free: a list may begin with a best-effort target
/// and still be answered for by a required one. The fallback to the first
/// entry never fires for a list `resolve_repo_targets` accepted, which always
/// has a required target; it only covers an empty list.
fn primary_target(targets: &[(i64, bool)]) -> Option<i64> {
    targets
        .iter()
        .find(|(_, required)| *required)
        .or_else(|| targets.first())
        .map(|(repo_id, _)| *repo_id)
}

#[utoipa::path(
    post,
    path = "/api/schedules",
    tag = "Schedules",
    operation_id = "createSchedule",
    request_body = CreateScheduleRequest,
    responses(
        (status = 201, description = "Schedule created", body = ScheduleView),
        (status = 400, description = "Bad request"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden"),
        (status = 422, description = "Unprocessable -- SSH unreachable"),
    )
)]
/// Create a new backup schedule.
///
/// Needs the **Create Schedule** role capability, `can_modify_schedules` on
/// every repository the schedule writes to, and visibility of every agent it
/// runs on.
///
/// # Errors
///
/// Returns [`ApiError::Forbidden`] without the role capability or a
/// repository grant, [`ApiError::NotFound`] for an agent the caller cannot
/// see, or [`ApiError::BadRequest`] if the request is invalid.
pub async fn create_schedule(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiJson(req): ApiJson<CreateScheduleRequest>,
) -> Result<(StatusCode, Json<ScheduleView>), ApiError> {
    let effective = principal::effective_permissions(&state.pool, auth.principal()).await?;
    if !(effective.can_create_schedule || effective.can_delete_repo) {
        return Err(ApiError::Forbidden(
            "your role does not allow creating schedules".into(),
        ));
    }
    if req.agent_ids.is_empty() {
        return Err(ApiError::BadRequest(
            "agent_ids must contain at least one entry".into(),
        ));
    }
    ScheduleTextFields::from(&req).validate()?;
    KeepCounts::from(&req.settings).validate("")?;
    let repo_targets = resolve_repo_targets(req.repo_targets.as_deref(), Some(req.repo_id))?;
    for (repo_id, _) in &repo_targets {
        check_repo_permission(&state.pool, &auth, *repo_id, |p| p.can_modify_schedules).await?;
    }
    check_agents_visible(&state.pool, &auth, req.agent_ids.iter().copied()).await?;
    PerAgentOverrides::from(&req).check_targeted(&req.agent_ids)?;
    let primary_repo_id = primary_target(&repo_targets).unwrap_or(req.repo_id);
    check_cron_expression(&req.cron_expression)?;
    validate_per_agent_commands(req.commands_per_agent.as_deref())?;
    let schedule_type = req.schedule_type.unwrap_or_default();
    // Before any field is taken out of `req`, which would leave it partially
    // moved and unborrowable.
    ensure_backup_sources_available(&state, &req, schedule_type).await?;
    let settings = &req.settings;

    let exclude_patterns_raw = settings.exclude_patterns_raw.clone().unwrap_or_default();
    let include_patterns_raw = settings.include_patterns_raw.clone().unwrap_or_default();
    let enabled = req.enabled.unwrap_or(true);
    if enabled {
        for (repo_id, _) in &repo_targets {
            check_ssh_reachability(&state.pool, *repo_id).await?;
        }
    }

    let written_to: Vec<i64> = repo_targets.iter().map(|(repo_id, _)| *repo_id).collect();
    check_bandwidth_limit(&state.pool, settings.rate_limit_kbps, written_to).await?;

    let on_failure = req.on_failure.unwrap_or_default();
    let (pre_backup_commands, post_backup_commands) = settings.new_hook_commands()?;
    let hook_timeout_seconds =
        validate_hook_timeout_seconds(settings.hook_timeout_seconds.unwrap_or(60))?;
    let missed_backup_threshold =
        validate_missed_backup_threshold(req.missed_backup_threshold.unwrap_or(3))?;
    let catch_up_min_lead_minutes =
        validate_catch_up_min_lead_minutes(req.catch_up_min_lead_minutes.unwrap_or(120))?;

    let params = ScheduleParams {
        wake_override: req.wake_override.unwrap_or_default(),
        name: req.name.as_deref().unwrap_or(""),
        schedule_type,
        cron_expression: &req.cron_expression,
        enabled,
        canary_enabled: settings.canary_enabled.unwrap_or(true),
        vm_snapshot_enabled: settings.vm_snapshot_enabled.unwrap_or(false),
        database_backup_enabled: settings.database_backup_enabled.unwrap_or(false),
        fs_snapshot: settings.fs_snapshot.unwrap_or_default(),
        lvm_snapshot_percent: new_lvm_snapshot_percent(settings)?,
        files_mode: settings
            .files_mode
            .unwrap_or_else(|| default_files_mode(&req)),
        run_host_commands: settings.run_host_commands.unwrap_or(true),
        run_host_commands_with_own_files: settings
            .run_host_commands_with_own_files
            .unwrap_or(false),
        exclude_patterns_raw: &exclude_patterns_raw,
        include_patterns_raw: &include_patterns_raw,
        ignore_global_excludes: settings.ignore_global_excludes.unwrap_or(false),
        keep_hourly: settings.keep_hourly.unwrap_or(24),
        keep_daily: settings.keep_daily.unwrap_or(7),
        keep_weekly: settings.keep_weekly.unwrap_or(4),
        keep_monthly: settings.keep_monthly.unwrap_or(6),
        keep_yearly: settings.keep_yearly.unwrap_or(0),
        compact_enabled: settings.compact_enabled.unwrap_or(true),
        rate_limit_kbps: convert_rate_limit(settings.rate_limit_kbps)?,
        file_change_patterns_raw: req.file_change_patterns_raw.as_deref().unwrap_or(""),
        pre_backup_commands: &pre_backup_commands,
        post_backup_commands: &post_backup_commands,
        hook_timeout_seconds,
        missed_backup_threshold,
        catch_up_min_lead_minutes,
        restore_test_interval_days: new_restore_test_interval(settings)?,
        on_failure,
    };

    let schedule = store_new_schedule(
        &state.pool,
        &req,
        &params,
        primary_repo_id,
        &repo_targets,
        auth.user_id,
    )
    .await?;

    config_assembler::push_config_to_all_schedule_targets(&state, schedule.id).await;

    Ok((StatusCode::CREATED, Json(schedule.into())))
}

/// Writes a new schedule with everything the request sets on it, in one
/// transaction: either all of it is stored or, when any part is refused,
/// none of it. A schedule left behind half-written would never run, and the
/// scheduler only ever sees it once its repositories, hosts and next run are
/// all there.
async fn store_new_schedule(
    pool: &PgPool,
    req: &CreateScheduleRequest,
    params: &ScheduleParams<'_>,
    primary_repo_id: i64,
    repo_targets: &[(i64, bool)],
    owner_id: i64,
) -> Result<ScheduleRow, ApiError> {
    let tz = db::get_schedule_timezone(pool).await?;
    let mut tx = pool.begin().await?;
    let schedule = db::insert_schedule_in(&mut tx, primary_repo_id, params, Some(owner_id)).await?;
    // `insert_schedule_in` seeds the primary target; anything beyond a single
    // required repository replaces that seed with the requested list.
    if req.repo_targets.is_some() {
        db::replace_schedule_repos_in(&mut tx, schedule.id, repo_targets).await?;
    }
    db::insert_schedule_targets_in(&mut tx, schedule.id, &ordered_targets(&req.agent_ids)).await?;
    insert_create_schedule_overrides(&mut tx, schedule.id, req).await?;
    if params.enabled {
        let next = next_run_after_now(params.cron_expression, &tz)?;
        db::set_next_run_at(&mut *tx, schedule.id, next).await?;
    }
    tx.commit().await?;
    Ok(schedule)
}

/// The agents a schedule runs on, each with its place in the order given.
fn ordered_targets(agent_ids: &[i64]) -> Vec<(i64, i32)> {
    agent_ids
        .iter()
        .enumerate()
        .map(|(i, &agent_id)| (agent_id, i32::try_from(i).unwrap_or(0)))
        .collect()
}

#[utoipa::path(
    get,
    path = "/api/schedules/{id}",
    tag = "Schedules",
    operation_id = "getSchedule",
    params(("id" = i64, Path, description = "Schedule ID")),
    responses(
        (status = 200, description = "Schedule details", body = ScheduleView),
        (status = 401, description = "Unauthorized"),
        (status = 404, description = "Not found"),
    )
)]
/// Get a single schedule by ID.
///
/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn get_schedule(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<i64>,
) -> Result<Json<ScheduleView>, ApiError> {
    let schedule = get_visible_schedule(&state.pool, &auth, id).await?;
    Ok(Json(schedule.into()))
}

/// What an update leaves a schedule pointed at, worked out once so the
/// permission check, the reachability check and the write all agree.
struct RepoTargetPlan {
    /// The replacement target list, or `None` when the request did not send one.
    requested: Option<Vec<(i64, bool)>>,
    /// The repository `schedules.repo_id` ends up holding.
    effective_repo_id: Option<i64>,
    /// The repositories the schedule was already writing to.
    existing_targets: Vec<i64>,
}

/// The schedule as it was when an update's permissions were checked.
struct CheckedSchedule {
    schedule: ScheduleRow,
    /// The agents it ran on, in order.
    agent_ids: Vec<i64>,
    /// Where it wrote to and where the update has it write to.
    plan: RepoTargetPlan,
}

/// Every repository an enabled schedule is about to write to has to be
/// reachable over SSH, not just the primary one - a second target that cannot
/// be reached would only surface as a failed run hours later.
///
/// Callers decide *when* this runs (see `update_schedule`'s `newly_enabled` /
/// `repo_targets_changed` gate) - unconditionally probing on every save would
/// turn an unrelated edit into a failure whenever a target is transiently
/// down.
async fn check_targets_reachable(
    pool: &PgPool,
    plan: &RepoTargetPlan,
    existing_primary: Option<i64>,
) -> Result<(), ApiError> {
    if plan.effective_repo_id.is_none() {
        return Err(ApiError::BadRequest(
            "cannot enable a schedule with no repository assigned".into(),
        ));
    }
    for repo_id in resulting_repo_targets(plan, existing_primary) {
        check_ssh_reachability(pool, repo_id).await?;
    }
    Ok(())
}

/// The repositories the schedule writes to once the update lands.
///
/// A request carrying `repo_targets` replaces the list outright, and a legacy
/// bare-`repo_id` update that moves the primary collapses the schedule onto
/// that one repository (`db::update_schedule_repo`). Anything else - a rename,
/// a re-time, a plain re-enable - keeps the list the schedule already has, so
/// re-enabling a multi-target schedule has to reach its secondary targets too,
/// not just the primary.
fn resulting_repo_targets(plan: &RepoTargetPlan, existing_primary: Option<i64>) -> Vec<i64> {
    if let Some(targets) = plan.requested.as_deref() {
        return targets.iter().map(|(repo_id, _)| *repo_id).collect();
    }
    let Some(repo_id) = plan.effective_repo_id else {
        return Vec::new();
    };
    if plan.effective_repo_id != existing_primary || plan.existing_targets.is_empty() {
        return vec![repo_id];
    }
    plan.existing_targets.clone()
}

/// Whether an update actually changes which repositories the schedule writes
/// to, as opposed to leaving the same set in place.
///
/// `ScheduleDetailView` sends the schedule's whole current target list on
/// every save (see the doc comment on `repos_needing_permission`), so
/// `plan.requested` being `Some` does not by itself mean the targets changed:
/// it is `Some` on a plain rename or retention edit too. Comparing the
/// resulting set against `existing_targets` is what tells the two apart.
fn repo_targets_changed(plan: &RepoTargetPlan, existing_primary: Option<i64>) -> bool {
    let mut resulting = resulting_repo_targets(plan, existing_primary);
    resulting.sort_unstable();
    resulting.dedup();
    let mut existing = plan.existing_targets.clone();
    existing.sort_unstable();
    existing.dedup();
    resulting != existing
}

/// Works out which repositories an update leaves the schedule writing to, and
/// checks the caller may point it at each one it did not already own.
///
/// Returns the plan the rest of the update works from.
async fn authorize_repo_targets(
    state: &AppState,
    auth: &AuthUser,
    req: &UpdateScheduleRequest,
    existing: &db::ScheduleRow,
) -> Result<RepoTargetPlan, ApiError> {
    let requested = req
        .repo_targets
        .as_deref()
        .map(|targets| resolve_repo_targets(Some(targets), None))
        .transpose()?;
    let effective_repo_id: Option<i64> = requested
        .as_ref()
        .and_then(|targets| primary_target(targets))
        .or(req.repo_id)
        .or(existing.repo_id);
    let existing_targets = target_repo_ids(&state.pool, existing.id).await?;
    let plan = RepoTargetPlan {
        requested,
        effective_repo_id,
        existing_targets,
    };
    let readable = readable_repos(&state.pool, auth.principal()).await?;
    for repo_id in repos_needing_permission(&plan, existing.repo_id) {
        match check_repo_permission(&state.pool, auth, repo_id, |p| p.can_modify_schedules).await {
            // The list the caller was shown leaves this one out, so they
            // cannot know that they are about to drop it.
            Err(ApiError::Forbidden(_))
                if plan.existing_targets.contains(&repo_id) && !readable.allows(repo_id) =>
            {
                return Err(ApiError::Forbidden(
                    "this schedule also writes to a repository you may not see, so only an admin \
                     can change its repositories"
                        .into(),
                ));
            }
            checked => checked?,
        }
    }
    Ok(plan)
}

/// The repositories an update changes the schedule's relationship with - the
/// ones it starts writing to, and the ones it stops writing to. Those are what
/// the caller needs `can_modify_schedules` for.
///
/// Additions are measured against the schedule's whole target list, not just
/// its primary. `ScheduleDetailView` sends the full list on every save, so
/// measuring against the primary alone re-checks every secondary target on
/// every edit: an operator with `can_modify_schedules` on the local repository
/// but not on the offsite one it also writes to could never rename, pause or
/// re-time that schedule again.
///
/// Removals count too. Dropping a target stops backups being written to it,
/// which is not something an operator should be able to do to a repository
/// they hold nothing on - two operators sharing a schedule could otherwise
/// each delete the other's copy just by co-existing on it.
fn repos_needing_permission(plan: &RepoTargetPlan, existing_primary: Option<i64>) -> Vec<i64> {
    let existing: Vec<i64> = plan
        .existing_targets
        .iter()
        .copied()
        .chain(existing_primary)
        .collect();
    let resulting = resulting_repo_targets(plan, existing_primary);

    let mut changed: Vec<i64> = resulting
        .iter()
        .copied()
        .filter(|repo_id| !existing.contains(repo_id))
        .chain(
            existing
                .iter()
                .copied()
                .filter(|repo_id| !resulting.contains(repo_id)),
        )
        .collect();
    changed.sort_unstable();
    changed.dedup();
    changed
}

#[utoipa::path(
    put,
    path = "/api/schedules/{id}",
    tag = "Schedules",
    operation_id = "updateSchedule",
    params(("id" = i64, Path, description = "Schedule ID")),
    request_body = UpdateScheduleRequest,
    responses(
        (status = 200, description = "Updated schedule", body = ScheduleView),
        (status = 400, description = "Bad request"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden"),
        (status = 404, description = "Not found"),
    )
)]
/// Update an existing schedule.
///
/// # Errors
///
/// Returns an error if:
/// - [`ApiError::Forbidden`]: the caller lacks permission for this operation
/// - [`ApiError::BadRequest`]: the request is invalid
pub async fn update_schedule(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<i64>,
    ApiJson(req): ApiJson<UpdateScheduleRequest>,
) -> Result<Json<ScheduleView>, ApiError> {
    ScheduleTextFields::from(&req).validate()?;
    KeepCounts::from(&req.settings).validate("")?;
    let existing = db::get_schedule_by_id(&state.pool, id).await?;
    check_schedule_edit_permission(&state, &auth, &existing).await?;
    if req.agent_ids.as_ref().is_some_and(Vec::is_empty) {
        return Err(ApiError::BadRequest(
            "agent_ids must contain at least one entry".into(),
        ));
    }
    let target_plan = authorize_repo_targets(&state, &auth, &req, &existing).await?;
    let agent_ids = target_agent_ids(&state.pool, existing.id).await?;
    authorize_agent_targets(&state, &auth, &req, &agent_ids).await?;
    PerAgentOverrides::from(&req).check_targeted(req.agent_ids.as_deref().unwrap_or(&agent_ids))?;
    check_cron_expression(&req.cron_expression)?;
    validate_per_agent_commands(req.commands_per_agent.as_deref())?;
    let values = resolve_effective_schedule_values(&req, &existing)?;
    let params = updated_schedule_params(&req, &existing, &values)?;
    let written_to = resulting_repo_targets(&target_plan, existing.repo_id);
    check_bandwidth_limit(&state.pool, params.rate_limit_kbps, written_to).await?;
    ensure_updated_backup_sources_available(&state, &req, &existing).await?;
    let enabled = req.enabled.unwrap_or(existing.enabled);
    // Re-checking reachability on every save - a rename, a retention tweak, a
    // cron change - would make an otherwise unrelated edit fail whenever a
    // target happens to be down. Only the transitions that could actually
    // introduce an unreachable target need the probe: coming back from
    // disabled, where the target may have gone stale while paused, and a
    // request that changes the target list itself.
    let newly_enabled = enabled && !existing.enabled;
    if enabled && (newly_enabled || repo_targets_changed(&target_plan, existing.repo_id)) {
        check_targets_reachable(&state.pool, &target_plan, existing.repo_id).await?;
    }

    let checked = CheckedSchedule {
        schedule: existing,
        agent_ids,
        plan: target_plan,
    };
    let schedule = store_updated_schedule(&state.pool, &req, &checked).await?;

    config_assembler::push_config_to_all_schedule_targets(&state, schedule.id).await;

    Ok(Json(schedule.into()))
}

/// What an update stores in the schedule's own row: what the request sets,
/// and `existing`'s value for everything it leaves out.
///
/// An omitted `enabled` keeps the schedule's own state: defaulting it to
/// `true` would quietly re-enable a schedule a user or quota enforcement
/// disabled, and clear its failure bookkeeping, on an unrelated rename.
fn updated_schedule_params<'a>(
    req: &'a UpdateScheduleRequest,
    existing: &ScheduleRow,
    values: &'a EffectiveScheduleValues,
) -> Result<ScheduleParams<'a>, ApiError> {
    let lvm_snapshot_percent = match req.settings.lvm_snapshot_percent {
        Some(percent) => validate_lvm_snapshot_percent(percent)?,
        None => existing.lvm_snapshot_percent,
    };

    Ok(ScheduleParams {
        wake_override: req.wake_override.unwrap_or(existing.wake_override),
        name: &values.name,
        schedule_type: existing.schedule_type,
        cron_expression: &req.cron_expression,
        enabled: req.enabled.unwrap_or(existing.enabled),
        canary_enabled: req
            .settings
            .canary_enabled
            .unwrap_or(existing.canary_enabled),
        vm_snapshot_enabled: req
            .settings
            .vm_snapshot_enabled
            .unwrap_or(existing.vm_snapshot_enabled),
        database_backup_enabled: req
            .settings
            .database_backup_enabled
            .unwrap_or(existing.database_backup_enabled),
        fs_snapshot: req.settings.fs_snapshot.unwrap_or(existing.fs_snapshot),
        lvm_snapshot_percent,
        files_mode: req.settings.files_mode.unwrap_or(existing.files_mode),
        run_host_commands: req
            .settings
            .run_host_commands
            .unwrap_or(existing.run_host_commands),
        run_host_commands_with_own_files: req
            .settings
            .run_host_commands_with_own_files
            .unwrap_or(existing.run_host_commands_with_own_files),
        exclude_patterns_raw: &values.exclude_patterns_raw,
        include_patterns_raw: &values.include_patterns_raw,
        ignore_global_excludes: req
            .settings
            .ignore_global_excludes
            .unwrap_or(existing.ignore_global_excludes),
        keep_hourly: req.settings.keep_hourly.unwrap_or(existing.keep_hourly),
        keep_daily: req.settings.keep_daily.unwrap_or(existing.keep_daily),
        keep_weekly: req.settings.keep_weekly.unwrap_or(existing.keep_weekly),
        keep_monthly: req.settings.keep_monthly.unwrap_or(existing.keep_monthly),
        keep_yearly: req.settings.keep_yearly.unwrap_or(existing.keep_yearly),
        compact_enabled: req
            .settings
            .compact_enabled
            .unwrap_or(existing.compact_enabled),
        rate_limit_kbps: match convert_rate_limit(req.settings.rate_limit_kbps)? {
            Some(v) => Some(v),
            None => existing.rate_limit_kbps,
        },
        file_change_patterns_raw: &values.file_change_patterns_raw,
        pre_backup_commands: &values.pre_backup_commands,
        post_backup_commands: &values.post_backup_commands,
        hook_timeout_seconds: values.hook_timeout_seconds,
        missed_backup_threshold: values.missed_backup_threshold,
        catch_up_min_lead_minutes: values.catch_up_min_lead_minutes,
        restore_test_interval_days: values.restore_test_interval_days,
        on_failure: values.on_failure,
    })
}

/// Writes an update, in one transaction: either all of it is stored or, when
/// any part is refused, none of it.
///
/// Holds the schedule's row from the first statement on, so a second save
/// waits for this one, and reads it again once it holds it, so what a request
/// leaves out keeps the value the save before it stored. `checked` is the
/// schedule the caller's permissions were checked against: if its
/// repositories or agents changed since, those checks no longer say anything
/// about this write, and it is refused. The lock also keeps a run that fails
/// at the same moment from landing between reading the old agents and
/// resetting the failures of one the update drops.
async fn store_updated_schedule(
    pool: &PgPool,
    req: &UpdateScheduleRequest,
    checked: &CheckedSchedule,
) -> Result<ScheduleRow, ApiError> {
    let id = checked.schedule.id;
    let tz = db::get_schedule_timezone(pool).await?;
    let mut tx = pool.begin().await?;
    db::lock_schedule_cron(&mut tx, id).await?;
    let existing = db::get_schedule_by_id(&mut *tx, id).await?;
    let agent_ids = target_agent_ids(&mut *tx, id).await?;
    let repo_ids = target_repo_ids(&mut *tx, id).await?;
    if existing.repo_id != checked.schedule.repo_id
        || agent_ids != checked.agent_ids
        || repo_ids != checked.plan.existing_targets
    {
        return Err(ApiError::Conflict(
            "someone else changed this schedule's hosts or repositories at the same time; load it \
             again and repeat your change"
                .into(),
        ));
    }
    let values = resolve_effective_schedule_values(req, &existing)?;
    let params = updated_schedule_params(req, &existing, &values)?;

    match &checked.plan.requested {
        Some(targets) => db::replace_schedule_repos_in(&mut tx, id, targets).await?,
        None => {
            if checked.plan.effective_repo_id != existing.repo_id
                && let Some(new_rid) = checked.plan.effective_repo_id
            {
                db::update_schedule_repo_in(&mut tx, id, new_rid).await?;
            }
        }
    }
    let schedule = db::update_schedule(&mut *tx, id, &params).await?;
    apply_schedule_target_overrides(&mut tx, id, &agent_ids, req).await?;

    if next_run_needs_recompute(&existing, &req.cron_expression, params.enabled) {
        let next = if params.enabled {
            next_run_after_now(&req.cron_expression, &tz)?
        } else {
            Timestamp::now()
        };
        db::set_next_run_at(&mut *tx, id, next).await?;
    }
    tx.commit().await?;
    Ok(schedule)
}

/// The agents a schedule runs on, in order.
async fn target_agent_ids(
    executor: impl sqlx::PgExecutor<'_>,
    schedule_id: i64,
) -> Result<Vec<i64>, ApiError> {
    Ok(db::list_schedule_targets(executor, schedule_id)
        .await?
        .into_iter()
        .map(|target| target.agent_id)
        .collect())
}

/// The repositories a schedule writes to, in write order.
async fn target_repo_ids(
    executor: impl sqlx::PgExecutor<'_>,
    schedule_id: i64,
) -> Result<Vec<i64>, ApiError> {
    Ok(db::list_schedule_repos(executor, schedule_id)
        .await?
        .into_iter()
        .map(|target| target.repo_id)
        .collect())
}

/// Whether an update has to move the schedule's `next_run_at`.
///
/// Only a change to when the schedule fires does: a new cron expression, or
/// `enabled` flipping. Recomputing on every save would push an occurrence that
/// is already due but not yet dispatched past `now`, so a save at the wrong
/// moment silently skips a run. An enabled schedule with no `next_run_at` at
/// all is given one, as it would never fire otherwise. The schedule timezone is
/// a server-wide setting, not part of this request, so it cannot change here.
fn next_run_needs_recompute(existing: &ScheduleRow, cron_expression: &str, enabled: bool) -> bool {
    enabled != existing.enabled
        || cron_expression != existing.cron_expression
        || (enabled && existing.next_run_at.is_none())
}

/// Checks the caller can see every agent an update adds to the schedule.
///
/// Only additions are checked: an agent the schedule already runs on was
/// put there by someone allowed to, and the edit page sends the whole agent
/// list back on every save.
async fn authorize_agent_targets(
    state: &AppState,
    auth: &AuthUser,
    req: &UpdateScheduleRequest,
    existing: &[i64],
) -> Result<(), ApiError> {
    let added = req
        .agent_ids
        .iter()
        .flatten()
        .copied()
        .filter(|agent_id| !existing.contains(agent_id));
    check_agents_visible(&state.pool, auth, added).await
}

/// May this caller edit the schedule at all - separate from what the edit does
/// to its target list, which `authorize_repo_targets` decides. An orphaned
/// schedule (no repository to check against) is admin-only.
pub(crate) async fn check_schedule_edit_permission(
    state: &AppState,
    auth: &AuthUser,
    existing: &ScheduleRow,
) -> Result<(), ApiError> {
    if let Some(rid) = existing.repo_id {
        check_repo_permission(&state.pool, auth, rid, |p| p.can_modify_schedules).await?;
    } else if !principal::effective_permissions(&state.pool, auth.principal())
        .await?
        .can_delete_repo
    {
        return Err(ApiError::Forbidden(
            "only admins can edit orphaned schedules".into(),
        ));
    }
    Ok(())
}

/// Replaces the schedule's agents and every per-schedule and per-agent list the
/// request carries. `old_agent_ids` are the agents it ran on until now.
async fn apply_schedule_target_overrides(
    conn: &mut PgConnection,
    schedule_id: i64,
    old_agent_ids: &[i64],
    req: &UpdateScheduleRequest,
) -> Result<(), ApiError> {
    if let Some(agent_ids) = &req.agent_ids {
        db::replace_schedule_targets_in(conn, schedule_id, &ordered_targets(agent_ids)).await?;
        db::reset_schedule_failure_tracking_if_target_dropped(
            &mut *conn,
            schedule_id,
            old_agent_ids,
            agent_ids,
        )
        .await?;
    }

    if let Some(sources) = &req.backup_sources {
        db::delete_backup_sources_for_schedule(&mut *conn, schedule_id).await?;
        insert_schedule_sources(conn, schedule_id, sources).await?;
    }

    if let Some(per_agent) = &req.backup_sources_per_agent {
        db::delete_per_agent_backup_sources_for_schedule(&mut *conn, schedule_id).await?;
        insert_per_agent_sources(conn, schedule_id, per_agent).await?;
    }

    if let Some(per_agent) = &req.exclude_patterns_per_agent {
        db::delete_per_agent_excludes_for_schedule(&mut *conn, schedule_id).await?;
        insert_per_agent_excludes(conn, schedule_id, per_agent).await?;
    }

    if let Some(per_agent) = &req.include_patterns_per_agent {
        db::delete_per_agent_includes_for_schedule(&mut *conn, schedule_id).await?;
        insert_per_agent_includes(conn, schedule_id, per_agent).await?;
    }

    if let Some(per_agent) = &req.commands_per_agent {
        db::delete_per_agent_commands_for_schedule(&mut *conn, schedule_id).await?;
        insert_per_agent_commands(conn, schedule_id, per_agent).await?;
    }

    if let Some(per_agent) = &req.file_change_patterns_per_agent {
        db::delete_per_agent_file_change_patterns_for_schedule(&mut *conn, schedule_id).await?;
        insert_per_agent_file_change_patterns(conn, schedule_id, per_agent).await?;
    }

    // What an agent no longer among the targets had stored would come back
    // with it, and a client sending the overrides it read would be refused.
    db::delete_overrides_of_untargeted_agents(conn, schedule_id).await
}

#[utoipa::path(
    delete,
    path = "/api/schedules/{id}",
    tag = "Schedules",
    operation_id = "deleteSchedule",
    params(("id" = i64, Path, description = "Schedule ID")),
    responses(
        (status = 204, description = "Deleted"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden"),
        (status = 404, description = "Not found"),
    )
)]
/// Delete a schedule. Needs `can_modify_schedules` on its repository, the
/// **Delete Schedule** role capability, or **Delete Own Schedule** for one the
/// caller created.
///
/// # Errors
///
/// Returns [`ApiError::Forbidden`] if the caller lacks permission for this operation.
pub async fn delete_schedule(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    let existing = db::get_schedule_by_id(&state.pool, id).await?;
    if !role_allows_deleting(&state.pool, &auth, &existing).await? {
        if let Some(rid) = existing.repo_id {
            check_repo_permission(&state.pool, &auth, rid, |p| p.can_modify_schedules).await?;
        } else if !principal::effective_permissions(&state.pool, auth.principal())
            .await?
            .can_delete_repo
        {
            return Err(ApiError::Forbidden(
                "only admins can delete orphaned schedules".into(),
            ));
        }
    }

    let targets = db::get_schedule_targets_for_run(&state.pool, id).await.ok();

    db::delete_schedule(&state.pool, id).await?;
    let withdrawn = state.repo_lock.jobs().withdraw_for_schedule(id);
    tracing::debug!(
        schedule_id = id,
        withdrawn,
        "took a deleted schedule's jobs out of the queue"
    );

    if let Some(targets) = targets {
        for target in &targets {
            config_assembler::push_config_to_agent(&state, target.agent_id).await;
        }
    }

    Ok(StatusCode::NO_CONTENT)
}

/// Whether the caller's role lets them delete `schedule` without a grant to
/// modify its repository's schedules: **Delete Schedule** any schedule they
/// can see, **Delete Own Schedule** one they can see and created. Deleting it
/// stops the backups to each of its repositories, so an API token limited to
/// some has to reach them all.
async fn role_allows_deleting(
    pool: &PgPool,
    auth: &AuthUser,
    schedule: &ScheduleRow,
) -> Result<bool, ApiError> {
    let effective = principal::effective_permissions(pool, auth.principal()).await?;
    let owned = schedule.owner_id == Some(auth.user_id);
    if !(effective.can_delete_schedule || owned && effective.can_delete_own_schedule) {
        return Ok(false);
    }
    if !visible_schedules(pool, auth.principal())
        .await?
        .allows(schedule.id)
    {
        return Ok(false);
    }
    let Some(token) = auth.principal().token else {
        return Ok(true);
    };
    Ok(schedule_run_repo_ids(pool, schedule)
        .await?
        .into_iter()
        .all(|repo_id| token.reaches_repo(repo_id)))
}

async fn check_ssh_reachability(pool: &PgPool, repo_id: i64) -> Result<(), ApiError> {
    let repo = db::get_repo_connection(pool, repo_id).await?;
    let ssh_port = u16::try_from(repo.ssh_port)
        .map_err(|_| ApiError::Unprocessable("Cannot reach repository: invalid SSH port".into()))?;
    let response = ssh::test_connection(&TestConnectionRequest {
        ssh_host: repo.ssh_host,
        ssh_user: repo.ssh_user,
        ssh_port: Some(ssh_port),
        provider: None,
    })
    .await?;
    if response.ssh_ok {
        Ok(())
    } else {
        Err(ApiError::Unprocessable(format!(
            "Cannot reach repository: {}",
            response
                .error
                .unwrap_or_else(|| "unknown error".to_string())
        )))
    }
}

/// Refuses a bandwidth limit for a schedule that writes to a borg 2
/// repository. A limit of 0 is none.
async fn check_bandwidth_limit<T: Default + PartialOrd>(
    pool: &PgPool,
    rate_limit_kbps: Option<T>,
    repo_ids: Vec<i64>,
) -> Result<(), ApiError> {
    if rate_limit_kbps.is_none_or(|kbps| kbps <= T::default()) {
        return Ok(());
    }
    for repo_id in repo_ids {
        crate::borg_2::check_feature(pool, repo_id, Borg1Feature::BandwidthLimit).await?;
    }
    Ok(())
}

fn convert_rate_limit(rate_limit_kbps: Option<u32>) -> Result<Option<i32>, ApiError> {
    rate_limit_kbps
        .map(|v| {
            i32::try_from(v)
                .map_err(|_| ApiError::BadRequest("rate_limit_kbps is too large".into()))
        })
        .transpose()
}

/// Upper bound on a pre/post-backup hook command's timeout. Generous enough for
/// a slow disk-snapshot commit or database dump, but still short enough that a
/// stuck hook can't stall a schedule indefinitely.
///
/// `pub(crate)`: also used by `config_io::import_schedule` to clamp an
/// imported config's value into the same bound the REST create/update paths
/// enforce, rather than letting an uploaded export bypass it entirely.
pub(crate) const MAX_HOOK_TIMEOUT_SECONDS: i32 = 3600;

fn validate_hook_timeout_seconds(seconds: i32) -> Result<i32, ApiError> {
    if seconds <= 0 || seconds > MAX_HOOK_TIMEOUT_SECONDS {
        return Err(ApiError::BadRequest(format!(
            "hook_timeout_seconds must be between 1 and {MAX_HOOK_TIMEOUT_SECONDS}"
        )));
    }
    Ok(seconds)
}

/// Validates the per-command timeout a hook may carry instead of inheriting
/// the schedule's [`MAX_HOOK_TIMEOUT_SECONDS`]-bounded default, and caps each
/// command's script at [`helpers::MaxLen::Text`].
///
/// `pub(crate)`: also used by `agents::update_agent` for an agent's default
/// hook commands, so both REST paths that store a hook command enforce the
/// same bounds. An imported configuration is capped by `config_io`'s own
/// length check and has its timeouts clamped rather than refused.
pub(crate) fn validate_hook_commands(commands: &[HookCommand]) -> Result<(), ApiError> {
    commands.iter().try_for_each(|cmd| {
        helpers::validate_max_len(&cmd.command, "hook command", helpers::MaxLen::Text)?;
        match cmd.timeout_seconds {
            Some(seconds) if seconds == 0 || seconds > MAX_HOOK_COMMAND_TIMEOUT_SECONDS => {
                Err(ApiError::BadRequest(format!(
                    "hook command timeout_seconds must be between 1 and \
                     {MAX_HOOK_COMMAND_TIMEOUT_SECONDS}"
                )))
            }
            Some(_) | None => Ok(()),
        }
    })
}

/// Upper bound on how many consecutive missed backups a schedule can tolerate
/// before being marked failed and auto-disabled. Generous enough to ride out an
/// extended agent outage, but still bounded so a schedule can't be configured to
/// never fail.
///
/// `pub(crate)`: also used by `config_io::import_schedule` to clamp an imported
/// config's value into the same bound the REST create/update paths enforce.
pub(crate) const MAX_MISSED_BACKUP_THRESHOLD: i32 = 1000;

fn new_lvm_snapshot_percent(settings: &ScheduleSettingsRequest) -> Result<i16, ApiError> {
    validate_lvm_snapshot_percent(
        settings
            .lvm_snapshot_percent
            .unwrap_or(DEFAULT_LVM_SNAPSHOT_PERCENT),
    )
}

/// The interval of a new schedule: restore tests are off unless asked for.
fn new_restore_test_interval(settings: &ScheduleSettingsRequest) -> Result<i32, ApiError> {
    validate_restore_test_interval(settings.restore_test_interval_days.unwrap_or(0))
}

fn validate_restore_test_interval(days: i32) -> Result<i32, ApiError> {
    if (0..=MAX_RESTORE_TEST_INTERVAL_DAYS).contains(&days) {
        Ok(days)
    } else {
        Err(ApiError::BadRequest(format!(
            "restore_test_interval_days must be between 0 and {MAX_RESTORE_TEST_INTERVAL_DAYS}"
        )))
    }
}

fn validate_missed_backup_threshold(threshold: i32) -> Result<i32, ApiError> {
    if threshold <= 0 || threshold > MAX_MISSED_BACKUP_THRESHOLD {
        return Err(ApiError::BadRequest(format!(
            "missed_backup_threshold must be between 1 and {MAX_MISSED_BACKUP_THRESHOLD}"
        )));
    }
    Ok(threshold)
}

/// Upper bound on the catch-up lead time: a week, past which the floor would
/// exceed any realistic gap between two runs and switch catch-up off by accident
/// rather than by choice.
///
/// The lower bound is one minute, not zero: the reconnect handler re-enables a
/// schedule its host's outage auto-disabled by setting `next_run_at` to the
/// reconnect moment, and a zero floor would let that schedule both catch up and
/// run again on the scheduler tick seconds later.
///
/// `pub(crate)`: also used by `config_io::import_schedule` to clamp an imported
/// config's value into the same bound the REST create/update paths enforce.
pub(crate) const MAX_CATCH_UP_MIN_LEAD_MINUTES: i32 = 10_080;

fn validate_catch_up_min_lead_minutes(minutes: i32) -> Result<i32, ApiError> {
    if minutes <= 0 || minutes > MAX_CATCH_UP_MIN_LEAD_MINUTES {
        return Err(ApiError::BadRequest(format!(
            "catch_up_min_lead_minutes must be between 1 and {MAX_CATCH_UP_MIN_LEAD_MINUTES}"
        )));
    }
    Ok(minutes)
}

/// Refuses an LVM snapshot size outside 1 to 100 percent of the volume.
///
/// An import clamps the size into that range instead, like the hook
/// timeouts, rather than refusing the whole file.
/// The files mode of a schedule created without one: a client that predates
/// the choice and sends paths of its own means them, so it gets its own files;
/// any other schedule takes each host's.
fn default_files_mode(req: &CreateScheduleRequest) -> ScheduleFilesMode {
    let has_shared = req
        .backup_sources
        .as_ref()
        .is_some_and(|paths| !paths.is_empty());
    let has_per_agent = req
        .backup_sources_per_agent
        .as_ref()
        .is_some_and(|entries| entries.iter().any(|entry| !entry.paths.is_empty()));
    if has_shared || has_per_agent {
        ScheduleFilesMode::Own
    } else {
        ScheduleFilesMode::Host
    }
}

fn validate_lvm_snapshot_percent(percent: u8) -> Result<i16, ApiError> {
    if !is_valid_lvm_snapshot_percent(percent) {
        return Err(ApiError::BadRequest(
            "lvm_snapshot_percent must be between 1 and 100".to_owned(),
        ));
    }
    Ok(i16::from(percent))
}

/// Stores the schedule's own paths. One listed twice is stored once, where it
/// was listed first.
async fn insert_schedule_sources(
    conn: &mut PgConnection,
    schedule_id: i64,
    sources: &[String],
) -> Result<(), ApiError> {
    let mut seen = HashSet::new();
    for (i, path) in sources.iter().filter(|path| seen.insert(*path)).enumerate() {
        let sort_order =
            i32::try_from(i).map_err(|_| ApiError::BadRequest("too many sources".into()))?;
        db::insert_backup_source_for_schedule(&mut *conn, schedule_id, path, sort_order).await?;
    }
    Ok(())
}

/// Stores each agent's paths. One listed twice for an agent is stored once,
/// where it was listed first.
async fn insert_per_agent_sources(
    conn: &mut PgConnection,
    schedule_id: i64,
    per_agent: &[AgentBackupSources],
) -> Result<(), ApiError> {
    let mut seen = HashSet::new();
    for entry in per_agent {
        let paths = entry
            .paths
            .iter()
            .filter(|path| seen.insert((entry.agent_id, *path)));
        for (i, path) in paths.enumerate() {
            let sort_order =
                i32::try_from(i).map_err(|_| ApiError::BadRequest("too many sources".into()))?;
            db::insert_backup_source_for_schedule_agent(
                &mut *conn,
                schedule_id,
                entry.agent_id,
                path,
                sort_order,
            )
            .await?;
        }
    }
    Ok(())
}

async fn insert_per_agent_excludes(
    conn: &mut PgConnection,
    schedule_id: i64,
    per_agent: &[AgentExcludePatterns],
) -> Result<(), ApiError> {
    for entry in per_agent {
        db::upsert_per_agent_excludes_raw(&mut *conn, schedule_id, entry.agent_id, &entry.raw_text)
            .await?;
    }
    Ok(())
}

async fn insert_per_agent_includes(
    conn: &mut PgConnection,
    schedule_id: i64,
    per_agent: &[AgentIncludePatterns],
) -> Result<(), ApiError> {
    for entry in per_agent {
        db::upsert_per_agent_includes_raw(&mut *conn, schedule_id, entry.agent_id, &entry.raw_text)
            .await?;
    }
    Ok(())
}

/// Inserts every optional schedule-level and per-agent override a create
/// request may carry (backup sources, exclude/include patterns, commands,
/// file-change patterns).
async fn insert_create_schedule_overrides(
    conn: &mut PgConnection,
    schedule_id: i64,
    req: &CreateScheduleRequest,
) -> Result<(), ApiError> {
    if let Some(sources) = &req.backup_sources {
        insert_schedule_sources(conn, schedule_id, sources).await?;
    }
    if let Some(per_agent) = &req.backup_sources_per_agent {
        insert_per_agent_sources(conn, schedule_id, per_agent).await?;
    }
    if let Some(per_agent) = &req.exclude_patterns_per_agent {
        insert_per_agent_excludes(conn, schedule_id, per_agent).await?;
    }
    if let Some(per_agent) = &req.include_patterns_per_agent {
        insert_per_agent_includes(conn, schedule_id, per_agent).await?;
    }
    if let Some(per_agent) = &req.commands_per_agent {
        insert_per_agent_commands(conn, schedule_id, per_agent).await?;
    }
    if let Some(per_agent) = &req.file_change_patterns_per_agent {
        insert_per_agent_file_change_patterns(conn, schedule_id, per_agent).await?;
    }
    Ok(())
}

/// Checked before anything is written, since the commands are among the last
/// things stored.
fn validate_per_agent_commands(per_agent: Option<&[AgentCommands]>) -> Result<(), ApiError> {
    per_agent.unwrap_or_default().iter().try_for_each(|entry| {
        validate_hook_commands(&entry.pre_backup_commands)?;
        validate_hook_commands(&entry.post_backup_commands)
    })
}

async fn insert_per_agent_commands(
    conn: &mut PgConnection,
    schedule_id: i64,
    per_agent: &[AgentCommands],
) -> Result<(), ApiError> {
    for entry in per_agent {
        db::upsert_per_agent_commands(
            &mut *conn,
            schedule_id,
            entry.agent_id,
            &entry.pre_backup_commands,
            &entry.post_backup_commands,
        )
        .await?;
    }
    Ok(())
}

async fn insert_per_agent_file_change_patterns(
    conn: &mut PgConnection,
    schedule_id: i64,
    per_agent: &[AgentFileChangePatterns],
) -> Result<(), ApiError> {
    for entry in per_agent {
        db::upsert_per_agent_file_change_patterns_raw(
            &mut *conn,
            schedule_id,
            entry.agent_id,
            &entry.raw_text,
        )
        .await?;
    }
    Ok(())
}

/// The first time `cron_expression` fires after now, in the schedule timezone.
fn next_run_after_now(
    cron_expression: &str,
    tz: &jiff::tz::TimeZone,
) -> Result<Timestamp, ApiError> {
    calculate_next_run(cron_expression, Timestamp::now(), tz)
        .map_err(|e| ApiError::Internal(format!("failed to calculate next run: {e}")))
}

/// Request payload for triggering a schedule run.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct RunScheduleRequest {
    /// Restrict the run to these agent IDs (must all be targets of the
    /// schedule). Omit or leave empty to run every target.
    #[serde(default)]
    pub agent_ids: Option<Vec<i64>>,
    /// Restrict the run to these repository IDs (must all be repositories the
    /// schedule writes to). Omit or leave empty to write every repository.
    /// The run covers every combination of the named agents and repositories
    /// (a cross product, not pairs), so retrying one failed (host,
    /// repository) copy without re-running the copies that succeeded means
    /// naming one of each.
    #[serde(default)]
    pub repo_ids: Option<Vec<i64>>,
}

/// Narrow `all` to the entries whose id is in `requested`, keeping `all`'s
/// order. `None` or an empty list keeps everything; an id that names nothing
/// in `all` is a [`ApiError::BadRequest`] naming `what`.
fn restrict_to_requested<T>(
    all: Vec<T>,
    requested: Option<Vec<i64>>,
    id_of: impl Fn(&T) -> i64,
    what: &str,
) -> Result<Vec<T>, ApiError> {
    let Some(requested) = requested.filter(|ids| !ids.is_empty()) else {
        return Ok(all);
    };
    let requested: HashSet<i64> = requested.into_iter().collect();
    let filtered: Vec<T> = all
        .into_iter()
        .filter(|item| requested.contains(&id_of(item)))
        .collect();
    if filtered.len() != requested.len() {
        return Err(ApiError::BadRequest(format!(
            "one or more {what} are not targets of this schedule"
        )));
    }
    Ok(filtered)
}

/// Every repository a run of this schedule writes to, in write order.
///
/// Manual runs and cancels have to cover the same repositories the scheduler
/// does - `list_due_schedules` expands a schedule into one dispatch per (agent,
/// repository), so a manual run reading only the denormalised primary would
/// silently skip every secondary target. Falls back to the primary for a
/// schedule whose target rows have not been backfilled.
async fn schedule_run_repo_ids(
    pool: &PgPool,
    schedule: &db::ScheduleRow,
) -> Result<Vec<i64>, ApiError> {
    let targets: Vec<i64> = db::list_schedule_repos(pool, schedule.id)
        .await?
        .into_iter()
        .map(|target| target.repo_id)
        .collect();
    if targets.is_empty() {
        return Ok(schedule.repo_id.into_iter().collect());
    }
    Ok(targets)
}

/// Whether a grant on a repository lets its holder start a backup into it:
/// `can_backup`, or `can_modify_schedules`, which could have the schedule run
/// at any time anyway.
fn may_back_up(grant: &db::RepoPermissionRow) -> bool {
    grant.can_backup || grant.can_modify_schedules
}

/// The schedule `id` and every repository it writes to, once the caller is
/// known to be allowed to back up to one of them.
///
/// Which ones a run writes to is the caller's choice, so the run itself still
/// has to check each.
async fn schedule_to_run(
    pool: &PgPool,
    auth: &AuthUser,
    id: i64,
) -> Result<(ScheduleRow, Vec<i64>), ApiError> {
    let schedule = db::get_schedule_by_id(pool, id).await?;
    let repo_ids = schedule_run_repo_ids(pool, &schedule).await?;
    let Some((&first, others)) = repo_ids.split_first() else {
        return Err(ApiError::BadRequest(
            "schedule has no repository assigned".into(),
        ));
    };
    let mut allowed = check_repo_permission(pool, auth, first, may_back_up).await;
    for &repo_id in others {
        if allowed.is_ok() {
            break;
        }
        allowed = check_repo_permission(pool, auth, repo_id, may_back_up).await;
    }
    allowed?;
    Ok((schedule, repo_ids))
}

/// The schedule `id`, once it is known to write to a repository whose
/// schedules the caller may modify - what cancelling one of its runs, or
/// testing a restore, takes.
pub(super) async fn schedule_the_caller_may_run(
    pool: &PgPool,
    auth: &AuthUser,
    id: i64,
) -> Result<ScheduleRow, ApiError> {
    let schedule = db::get_schedule_by_id(pool, id).await?;
    let Some(schedule_repo_id) = schedule.repo_id else {
        return Err(ApiError::BadRequest(
            "schedule has no repository assigned".into(),
        ));
    };
    check_repo_permission(pool, auth, schedule_repo_id, |p| p.can_modify_schedules).await?;
    Ok(schedule)
}

#[utoipa::path(
    post,
    path = "/api/schedules/{id}/run",
    tag = "Schedules",
    operation_id = "runScheduleNow",
    params(("id" = i64, Path, description = "Schedule ID")),
    request_body = RunScheduleRequest,
    responses(
        (status = 202, description = "Accepted"),
        (status = 400, description = "Bad request"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden"),
        (status = 404, description = "Not found"),
    )
)]
/// Trigger a schedule to run immediately, optionally restricted to a subset
/// of its target agents and repositories. The body is optional - a request sent with no
/// `Content-Type` header (as any caller predating the `agent_ids` filter
/// would send) is treated the same as `{}`, running every target, so this
/// stays backwards compatible with callers outside this codebase.
///
/// # Errors
///
/// Returns [`ApiError::BadRequest`] if the request is invalid, e.g. an
/// `agent_ids` or `repo_ids` entry that is not a target of this schedule, and
/// [`ApiError::Forbidden`] unless the caller holds `can_backup` or
/// `can_modify_schedules` on every repository the run writes to.
pub async fn run_schedule_now(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<i64>,
    payload: Option<Json<RunScheduleRequest>>,
) -> Result<StatusCode, ApiError> {
    let (schedule, all_repo_ids) = schedule_to_run(&state.pool, &auth, id).await?;

    let (agent_ids, requested_repo_ids) =
        payload.map_or((None, None), |Json(p)| (p.agent_ids, p.repo_ids));
    let targets = restrict_to_requested(
        db::get_schedule_targets_for_run(&state.pool, id).await?,
        agent_ids,
        |t| t.agent_id,
        "agent_ids",
    )?;
    // Every target the scheduler would write, not just the primary: a manual
    // run of a two-target schedule has to produce the same copies its cron
    // does, in the same order - unless the caller names the ones it wants,
    // as a retry of one failed copy does.
    let repo_ids: Vec<RepoId> = restrict_to_requested(
        all_repo_ids,
        requested_repo_ids,
        |repo_id| *repo_id,
        "repo_ids",
    )?
    .into_iter()
    .map(RepoId)
    .collect();
    // Permission on every repository this writes into, not just the primary.
    // Editing a schedule's metadata deliberately does not re-check its
    // unchanged targets, but this is not metadata: it starts a real borg run
    // against each of them, at a time of the caller's choosing.
    for repo_id in &repo_ids {
        check_repo_permission(&state.pool, &auth, repo_id.0, may_back_up).await?;
    }
    let schedule_type = schedule.schedule_type;
    let run_id = Uuid::new_v4().to_string();
    let now = Timestamp::now();

    for target in &targets {
        for repo_id in &repo_ids {
            let run = db::PendingRun {
                agent_id: target.agent_id,
                repo_id: repo_id.0,
                schedule_id: Some(id),
                run_id: &run_id,
                triggered_at: now,
            };
            let trigger = db::PendingTrigger::Manual;
            if let Err(e) = db::insert_pending_run(&state.pool, schedule_type, run, trigger).await {
                tracing::warn!(
                    hostname = %target.hostname,
                    repo_id = repo_id.0,
                    error = %e,
                    "manual run: failed to insert pending record"
                );
            }
        }
    }

    // Tracked, like the archive-deletion spawn and archive_index's indexing
    // spawn, so a test can wait for this dispatch instead of racing it.
    // Untracked, whether this task got scheduled at all before the test's
    // tokio runtime was dropped was a coin flip, which showed up as ~49 lines
    // of the manual-run path being covered in one CI run and not the next --
    // a 0.14pp swing between runs of byte-identical code.
    //
    // The dispatch future is wrapped here rather than tracked inside
    // run_targets_sequential because that function is shared with the
    // scheduler, which dispatches on its own schedule and has no test waiting
    // on it.
    let background_task_tracker = state.background_task_tracker.clone();
    let dispatch = run_dispatch::run_targets_sequential(
        state,
        targets,
        run_dispatch::RunRequest {
            repo_ids,
            schedule_type,
            schedule_id: id,
            cron_expression: schedule.cron_expression.clone(),
            now,
            run_id,
            origin: run_dispatch::RunOrigin::Manual,
        },
    );
    background_task_tracker.spawn_tracked(dispatch);

    Ok(StatusCode::ACCEPTED)
}

#[utoipa::path(
    post,
    path = "/api/schedules/{id}/cancel",
    tag = "Schedules",
    operation_id = "cancelRunningBackup",
    params(("id" = i64, Path, description = "Schedule ID")),
    responses(
        (status = 202, description = "Accepted"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden"),
        (status = 404, description = "Not found"),
    )
)]
/// Cancel a running backup for a schedule.
///
/// # Errors
///
/// Returns [`ApiError::BadRequest`] if the request is invalid.
pub async fn cancel_running_backup(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    let schedule = schedule_the_caller_may_run(&state.pool, &auth, id).await?;

    let targets = db::get_schedule_targets_for_run(&state.pool, id).await?;
    // A run in flight can be on any of the schedule's targets, and each
    // (agent, repository) pair has its own report to cancel, so cancelling
    // only the primary would leave a secondary target running.
    //
    // Deliberately *not* gated on permission for every target, unlike starting
    // a run: cancelling only stops work, and the run being cancelled may have
    // been started by the schedule's own cron. Refusing to let the operator
    // who administers this schedule stop a job - including the copy into the
    // repository they do administer, since a cancel covers the whole run - is
    // its own harm, and a worse one than the reach it would prevent.
    let repo_ids = schedule_run_repo_ids(&state.pool, &schedule).await?;

    for target in &targets {
        for repo_id in &repo_ids {
            if let Err(e) = crate::ws::stopped_backup::request_cancel_of(
                &state,
                target.agent_id,
                *repo_id,
                crate::job_queue::CancelScope::Schedule(id),
            )
            .await
            {
                tracing::warn!(
                    hostname = %target.hostname,
                    repo_id = *repo_id,
                    error = %e,
                    "agent not connected for cancel_running_backup"
                );
                // Agent is offline - cancel the backup directly in the DB
                crate::ws::stopped_backup::cancel_or_log(
                    &state,
                    target.agent_id,
                    *repo_id,
                    crate::ws::stopped_backup::Announce::Always,
                )
                .await;
            }
        }
    }

    Ok(StatusCode::ACCEPTED)
}

/// Query parameters for listing backup reports for a schedule.
#[derive(Debug, Deserialize)]
pub struct ListScheduleReportsQuery {
    /// Maximum number of reports to return.
    pub limit: Option<i64>,
    /// Number of reports to skip, for paging past `limit`.
    pub offset: Option<i64>,
}

#[utoipa::path(
    get,
    path = "/api/schedules/{id}/reports",
    tag = "Schedules",
    operation_id = "listScheduleReports",
    params(
        ("id" = i64, Path, description = "Schedule ID"),
        ("limit" = Option<i64>, Query, description = "Max entries to return"),
        ("offset" = Option<i64>, Query, description = "Number of reports to skip"),
    ),
    responses(
        (status = 200, description = "Paged reports, with total count", body = ReportListResponse),
        (status = 401, description = "Unauthorized"),
        (status = 404, description = "Not found"),
    )
)]
/// List a schedule's backup reports about repositories the caller may read,
/// newest first.
///
/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn list_schedule_reports(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<i64>,
    Query(query): Query<ListScheduleReportsQuery>,
) -> Result<Json<ReportListResponse>, ApiError> {
    get_visible_schedule(&state.pool, &auth, id).await?;
    let repo_ids = readable_repos(&state.pool, auth.principal())
        .await?
        .sql_ids();
    let limit = query.limit.unwrap_or(20);
    let offset = query.offset.unwrap_or(0);
    helpers::validate_pagination(limit, offset)?;
    let (rows, total) = tokio::try_join!(
        db::list_reports_for_schedule_in(&state.pool, id, repo_ids.as_deref(), limit, offset),
        db::count_reports_for_schedule_in(&state.pool, id, repo_ids.as_deref()),
    )?;
    let reports: Vec<_> = rows
        .into_iter()
        .map(|r| row_to_report_response(r, None))
        .collect();
    Ok(Json(ReportListResponse { reports, total }))
}

#[utoipa::path(
    delete,
    path = "/api/schedules/{id}/reports/failed",
    tag = "Schedules",
    operation_id = "deleteFailedScheduleReports",
    params(("id" = i64, Path, description = "Schedule ID")),
    responses(
        (status = 200, description = "Failed reports deleted", body = DeleteFailedReportsResponse),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden"),
        (status = 404, description = "Not found"),
    )
)]
/// Delete a schedule's failed backup reports about the repositories whose
/// schedules the caller may modify.
///
/// # Errors
///
/// Returns [`ApiError::Forbidden`] when that is none of the repositories the
/// schedule writes to, or an error if the underlying operation fails.
pub async fn delete_failed_schedule_reports(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<i64>,
) -> Result<Json<DeleteFailedReportsResponse>, ApiError> {
    let schedule = db::get_schedule_by_id(&state.pool, id).await?;
    let effective = principal::effective_permissions(&state.pool, auth.principal()).await?;
    let repo_ids = if principal::administers_repos(auth.principal(), &effective) {
        None
    } else {
        let modifiable: Vec<i64> =
            principal::effective_repo_permissions(&state.pool, auth.principal())
                .await?
                .into_iter()
                .filter(|grant| grant.can_modify_schedules)
                .map(|grant| grant.repo_id)
                .collect();
        if !schedule_run_repo_ids(&state.pool, &schedule)
            .await?
            .iter()
            .any(|repo_id| modifiable.contains(repo_id))
        {
            return Err(ApiError::Forbidden("insufficient repo permission".into()));
        }
        Some(modifiable)
    };
    let deleted = db::delete_failed_backup_reports_for_schedule_in(
        &state.pool,
        schedule.id,
        repo_ids.as_deref(),
    )
    .await?;
    Ok(Json(DeleteFailedReportsResponse { deleted }))
}

#[utoipa::path(
    get,
    path = "/api/schedules/{id}/reports/failed/count",
    tag = "Schedules",
    operation_id = "countFailedScheduleReports",
    params(("id" = i64, Path, description = "Schedule ID")),
    responses(
        (status = 200, description = "Failed report count", body = FailedReportCountResponse),
        (status = 401, description = "Unauthorized"),
        (status = 404, description = "Not found"),
    )
)]
/// Count a schedule's failed backup reports about repositories the caller may
/// read, unbounded by the report list's own pagination window - for whoever
/// may also modify their schedules, the true number a "clean up failed
/// backups" confirmation is about to delete.
///
/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn count_failed_schedule_reports(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<i64>,
) -> Result<Json<FailedReportCountResponse>, ApiError> {
    get_visible_schedule(&state.pool, &auth, id).await?;
    let repo_ids = readable_repos(&state.pool, auth.principal())
        .await?
        .sql_ids();
    let count =
        db::count_failed_backup_reports_for_schedule_in(&state.pool, id, repo_ids.as_deref())
            .await?;
    Ok(Json(FailedReportCountResponse { count }))
}

#[utoipa::path(
    get,
    path = "/api/schedules/{id}/targets",
    tag = "Schedules",
    operation_id = "listScheduleTargets",
    params(("id" = i64, Path, description = "Schedule ID")),
    responses(
        (status = 200, description = "List of targets", body = Vec<ScheduleTargetResponse>),
        (status = 401, description = "Unauthorized"),
        (status = 404, description = "Not found"),
    )
)]
/// List target hosts for a schedule.
///
/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn list_schedule_targets(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<i64>,
) -> Result<Json<Vec<ScheduleTargetResponse>>, ApiError> {
    get_visible_schedule(&state.pool, &auth, id).await?;
    let targets: Vec<ScheduleTargetResponse> = db::list_schedule_targets(&state.pool, id)
        .await?
        .into_iter()
        .map(Into::into)
        .collect();
    Ok(Json(targets))
}

#[utoipa::path(
    get,
    path = "/api/schedules/{id}/repos",
    tag = "Schedules",
    operation_id = "listScheduleRepos",
    params(("id" = i64, Path, description = "Schedule ID")),
    responses(
        (status = 200, description = "Target repositories", body = Vec<ScheduleRepoResponse>),
        (status = 401, description = "Unauthorized"),
        (status = 404, description = "Not found"),
    )
)]
/// List the repositories a schedule writes into, in write order, leaving out
/// those the caller may not read.
///
/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn list_schedule_repos(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<i64>,
) -> Result<Json<Vec<ScheduleRepoResponse>>, ApiError> {
    get_visible_schedule(&state.pool, &auth, id).await?;
    let readable = readable_repos(&state.pool, auth.principal()).await?;
    let repos: Vec<ScheduleRepoResponse> = db::list_schedule_repos(&state.pool, id)
        .await?
        .into_iter()
        .filter(|target| readable.allows(target.repo_id))
        .map(Into::into)
        .collect();
    Ok(Json(repos))
}

#[utoipa::path(
    get,
    path = "/api/schedules/{id}/catch-up",
    tag = "Schedules",
    operation_id = "listScheduleCatchUpSources",
    params(("id" = i64, Path, description = "Schedule ID")),
    responses(
        (status = 200, description = "Hosts caught up for", body = ScheduleCatchUpSourcesResponse),
        (status = 401, description = "Unauthorized"),
        (status = 404, description = "Not found"),
    )
)]
/// Which of this schedule's agents and repository hosts are marked as not
/// always online - the ones its catch-up cutoff applies to.
///
/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn list_schedule_catch_up_sources(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<i64>,
) -> Result<Json<ScheduleCatchUpSourcesResponse>, ApiError> {
    get_visible_schedule(&state.pool, &auth, id).await?;
    let (hosts, repo_hosts) = db::catch_up::list_schedule_catch_up_sources(&state.pool, id).await?;
    let to_response = |row: db::catch_up::CatchUpSourceRow| CatchUpSourceResponse {
        id: row.id,
        name: row.name,
    };
    Ok(Json(ScheduleCatchUpSourcesResponse {
        hosts: hosts.into_iter().map(to_response).collect(),
        repository_hosts: repo_hosts.into_iter().map(to_response).collect(),
    }))
}

#[utoipa::path(
    get,
    path = "/api/schedules/{id}/sources",
    tag = "Schedules",
    operation_id = "listScheduleBackupSources",
    params(("id" = i64, Path, description = "Schedule ID")),
    responses(
        (status = 200, description = "Backup sources", body = ScheduleBackupSourcesResponse),
        (status = 401, description = "Unauthorized"),
        (status = 404, description = "Not found"),
    )
)]
/// List backup sources for a schedule (schedule-level and per-host).
///
/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn list_schedule_backup_sources(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<i64>,
) -> Result<Json<ScheduleBackupSourcesResponse>, ApiError> {
    get_visible_schedule(&state.pool, &auth, id).await?;
    let backup_sources = db::list_backup_sources_for_schedule(&state.pool, id).await?;
    let backup_sources_per_agent: Vec<PerAgentBackupSourcesResponse> =
        db::list_all_per_agent_backup_sources_for_schedule(&state.pool, id)
            .await?
            .into_iter()
            .map(Into::into)
            .collect();
    let exclude_patterns_per_agent: Vec<PerAgentExcludePatternsResponse> =
        db::list_all_per_agent_excludes_for_schedule(&state.pool, id)
            .await?
            .into_iter()
            .map(Into::into)
            .collect();
    let include_patterns_per_agent: Vec<PerAgentIncludePatternsResponse> =
        db::list_all_per_agent_includes_for_schedule(&state.pool, id)
            .await?
            .into_iter()
            .map(Into::into)
            .collect();
    let commands_per_agent: Vec<PerAgentCommandsResponse> =
        db::list_all_per_agent_commands_for_schedule(&state.pool, id)
            .await?
            .into_iter()
            .map(Into::into)
            .collect();
    let file_change_patterns_per_agent: Vec<PerAgentFileChangePatternsResponse> =
        db::list_all_per_agent_file_change_patterns_for_schedule(&state.pool, id)
            .await?
            .into_iter()
            .map(Into::into)
            .collect();
    Ok(Json(ScheduleBackupSourcesResponse {
        backup_sources,
        backup_sources_per_agent,
        exclude_patterns_per_agent,
        include_patterns_per_agent,
        commands_per_agent,
        file_change_patterns_per_agent,
    }))
}

/// How many upcoming runs a cron preview returns unless asked for another number.
const DEFAULT_CRON_PREVIEW_RUNS: u8 = 3;
/// The most upcoming runs a single cron preview may ask for.
const MAX_CRON_PREVIEW_RUNS: u8 = 10;

/// Query parameters for previewing a cron expression.
#[derive(Debug, Deserialize)]
pub struct CronPreviewQuery {
    /// The cron expression to check.
    pub cron_expression: String,
    /// How many upcoming runs to return; defaults to three.
    pub count: Option<u8>,
}

/// Rejects a schedule's cron expression the way saving the schedule reports
/// it. `validate_cron` already names the problem as an invalid cron
/// expression, so its message is passed on as is, which is also what the cron
/// preview shows.
fn check_cron_expression(expression: &str) -> Result<(), ApiError> {
    validate_cron(expression).map_err(ApiError::BadRequest)
}

/// Validates `cron_expression` exactly as saving a schedule does (length
/// included) and, when it is valid, lists the next `count` runs after `now`
/// exactly as the scheduler will fire them in `tz` (DST gaps and repeats
/// included).
fn cron_preview(
    cron_expression: &str,
    now: Timestamp,
    tz: &jiff::tz::TimeZone,
    count: u8,
) -> CronPreviewResponse {
    // The same cap saving the schedule applies, reported the same way.
    if let Err(ApiError::BadRequest(error)) =
        helpers::validate_max_len(cron_expression, "cron_expression", helpers::MaxLen::Name)
    {
        return CronPreviewResponse::Invalid { error };
    }
    if let Err(error) = validate_cron(cron_expression) {
        return CronPreviewResponse::Invalid { error };
    }
    std::iter::successors(Some(Ok(now)), |prev: &Result<_, String>| {
        prev.as_ref()
            .ok()
            .map(|&prev| calculate_next_run(cron_expression, prev, tz))
    })
    .skip(1)
    .take(count.into())
    .collect::<Result<Vec<_>, String>>()
    .map_or_else(
        |error| CronPreviewResponse::Invalid { error },
        |next_runs| CronPreviewResponse::Valid { next_runs },
    )
}

/// How many runs a cron preview asked for, defaulting to three.
///
/// # Errors
///
/// Returns [`ApiError::BadRequest`] for a count outside 1 to 10.
fn cron_preview_count(requested: Option<u8>) -> Result<u8, ApiError> {
    let count = requested.unwrap_or(DEFAULT_CRON_PREVIEW_RUNS);
    if (1..=MAX_CRON_PREVIEW_RUNS).contains(&count) {
        Ok(count)
    } else {
        Err(ApiError::BadRequest(format!(
            "count must be between 1 and {MAX_CRON_PREVIEW_RUNS}"
        )))
    }
}

#[utoipa::path(
    get,
    path = "/api/schedules/cron-preview",
    tag = "Schedules",
    operation_id = "previewCron",
    params(
        ("cron_expression" = String, Query, description = "Cron expression to check"),
        ("count" = Option<u8>, Query, description = "Upcoming runs to return (1-10, default 3)"),
    ),
    responses(
        (status = 200, description = "Validity and next runs", body = CronPreviewResponse),
        (status = 400, description = "count is out of range"),
        (status = 401, description = "Unauthorized"),
    )
)]
/// Check a cron expression and list its next runs in the server's timezone.
///
/// # Errors
///
/// Returns [`ApiError::BadRequest`] if `count` is outside 1 to 10, or
/// [`ApiError::Internal`] if the timezone setting cannot be read.
pub async fn preview_cron(
    State(state): State<AppState>,
    _auth: AuthUser,
    Query(query): Query<CronPreviewQuery>,
) -> Result<Json<CronPreviewResponse>, ApiError> {
    let count = cron_preview_count(query.count)?;
    let tz = db::get_schedule_timezone(&state.pool).await?;
    Ok(Json(cron_preview(
        &query.cron_expression,
        Timestamp::now(),
        &tz,
        count,
    )))
}

#[cfg(test)]
mod tests {
    /// A client that predates files modes and sends paths of its own means
    /// them; one that sends none takes each host's files.
    #[test]
    fn a_create_without_a_files_mode_takes_its_own_files_only_when_it_sends_paths() {
        use shared::types::ScheduleFilesMode::{Host, Own};

        let mode = |body: serde_json::Value| {
            let mut request = serde_json::json!({
                "cron_expression": "0 2 * * *",
                "agent_ids": [1],
                "repo_id": 1,
            });
            if let (Some(request), serde_json::Value::Object(extra)) =
                (request.as_object_mut(), body)
            {
                request.extend(extra);
            }
            let req: super::CreateScheduleRequest = serde_json::from_value(request).unwrap();
            super::default_files_mode(&req)
        };
        assert_eq!(mode(serde_json::json!({})), Host);
        assert_eq!(mode(serde_json::json!({ "backup_sources": [] })), Host);
        assert_eq!(mode(serde_json::json!({ "backup_sources": ["/srv"] })), Own);
        assert_eq!(
            mode(serde_json::json!({
                "backup_sources_per_agent": [{ "agent_id": 1, "paths": [] }]
            })),
            Host
        );
        assert_eq!(
            mode(serde_json::json!({
                "backup_sources_per_agent": [{ "agent_id": 1, "paths": ["/srv"] }]
            })),
            Own
        );
    }

    #[test]
    fn a_schedule_must_have_something_to_back_up_in_every_files_mode() {
        use shared::types::ScheduleFilesMode::{Host, Off, Own};

        let problem =
            |mode, own, extras, host| super::backup_sources_problem(mode, own, extras, || host);
        assert_eq!(problem(Own, true, false, false), None);
        assert!(problem(Own, false, true, true).is_some());
        assert_eq!(problem(Host, false, false, true), None);
        assert!(problem(Host, true, true, false).is_some());
        assert_eq!(problem(Off, false, true, false), None);
        assert!(problem(Off, true, false, true).is_some());
    }

    use super::*;

    /// A schedule created enabled is stored with its next run and with every
    /// repository it was given. Each has to answer first.
    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires DATABASE_URL"]
    async fn an_enabled_schedule_is_created_with_its_repositories_and_next_run(pool: PgPool) {
        use crate::{
            ssh::append_only_tests::{Fixture, HostOptions},
            test_support::{build_test_state, insert_auth_user, insert_test_repo, make_admin},
        };

        let state = build_test_state(pool.clone(), b"enabled-schedule-key-material");
        let host = Fixture::start(HostOptions::default()).await;
        let mut repo_ids = Vec::new();
        for name in ["primary", "copy"] {
            repo_ids.push(insert_test_repo(&state, name).await);
        }
        // Both are on one host.
        let repo = db::get_repo_by_id(&pool, *repo_ids.first().unwrap())
            .await
            .unwrap();
        db::repo_hosts::update_repo_host_address(
            &pool,
            repo.repo_host_id,
            "127.0.0.1",
            i32::from(host.port),
        )
        .await
        .unwrap();
        let agent = db::insert_agent(&pool, "enabled", None, "hash", None, None)
            .await
            .unwrap();
        let admin = insert_auth_user(&pool, "enabled-admin").await;
        make_admin(&pool, admin.user_id).await;
        let request = serde_json::json!({
            "cron_expression": "0 3 * * *",
            "agent_ids": [agent.id],
            "repo_id": repo_ids.first(),
            "repo_targets": repo_ids
                .iter()
                .map(|id| serde_json::json!({ "repo_id": id }))
                .collect::<Vec<_>>(),
            "backup_sources": ["/etc"],
        });

        let (status, Json(created)) = host
            .scoped(Box::pin(create_schedule(
                State(state),
                admin,
                ApiJson(serde_json::from_value(request).unwrap()),
            )))
            .await
            .unwrap();

        assert_eq!(status, StatusCode::CREATED);
        let created = serde_json::to_value(&created).unwrap();
        let id = created
            .get("id")
            .and_then(serde_json::Value::as_i64)
            .unwrap();
        let stored = db::get_schedule_by_id(&pool, id).await.unwrap();
        assert!(stored.enabled);
        assert!(stored.next_run_at.is_some());
        assert_eq!(target_repo_ids(&pool, id).await.unwrap(), repo_ids);
    }

    fn utc(y: i16, mo: i8, d: i8, h: i8, m: i8) -> Timestamp {
        Timestamp::utc(y, mo, d, h, m, 0).unwrap()
    }

    #[test]
    fn cron_preview_lists_the_requested_number_of_runs() {
        let preview = cron_preview(
            "0 */6 * * *",
            utc(2026, 1, 1, 10, 0),
            &jiff::tz::TimeZone::UTC,
            3,
        );
        assert_eq!(
            preview,
            CronPreviewResponse::Valid {
                next_runs: vec![
                    utc(2026, 1, 1, 12, 0),
                    utc(2026, 1, 1, 18, 0),
                    utc(2026, 1, 2, 0, 0),
                ]
            }
        );
    }

    #[test]
    fn cron_preview_resolves_a_dst_gap_like_the_scheduler() {
        let preview = cron_preview(
            "30 2 * * *",
            utc(2026, 3, 28, 0, 0),
            &jiff::tz::TimeZone::get("Europe/Berlin").unwrap(),
            3,
        );
        assert_eq!(
            preview,
            CronPreviewResponse::Valid {
                next_runs: vec![
                    utc(2026, 3, 28, 1, 30),
                    utc(2026, 3, 29, 1, 0),
                    utc(2026, 3, 30, 0, 30),
                ]
            }
        );
    }

    #[test]
    fn cron_preview_lists_the_repeated_hour_like_the_scheduler() {
        let preview = |cron| {
            cron_preview(
                cron,
                utc(2026, 10, 25, 0, 10),
                &jiff::tz::TimeZone::get("Europe/Berlin").unwrap(),
                2,
            )
        };
        assert_eq!(
            preview("30 * * * *"),
            CronPreviewResponse::Valid {
                next_runs: vec![utc(2026, 10, 25, 0, 30), utc(2026, 10, 25, 1, 30)]
            }
        );
        assert_eq!(
            preview("30 2 * * *"),
            CronPreviewResponse::Valid {
                next_runs: vec![utc(2026, 10, 25, 0, 30), utc(2026, 10, 26, 1, 30)]
            }
        );
    }

    #[test]
    fn cron_preview_accepts_weekday_names() {
        // 2026-01-02 is a Friday, so the next weekday runs skip the weekend.
        let preview = cron_preview(
            "0 2 * * MON-FRI",
            utc(2026, 1, 2, 3, 0),
            &jiff::tz::TimeZone::UTC,
            2,
        );
        assert_eq!(
            preview,
            CronPreviewResponse::Valid {
                next_runs: vec![utc(2026, 1, 5, 2, 0), utc(2026, 1, 6, 2, 0)]
            }
        );
    }

    #[test]
    fn cron_preview_runs_when_either_day_field_matches() {
        // Both day fields restricted: standard cron fires on the 1st OR on a
        // Monday. 2026-06-01 is a Monday and 2026-06-08 the next one.
        let preview = cron_preview(
            "0 2 1 * MON",
            utc(2026, 5, 29, 0, 0),
            &jiff::tz::TimeZone::UTC,
            2,
        );
        assert_eq!(
            preview,
            CronPreviewResponse::Valid {
                next_runs: vec![utc(2026, 6, 1, 2, 0), utc(2026, 6, 8, 2, 0)]
            }
        );
    }

    #[test]
    fn cron_preview_count_defaults_to_three_and_accepts_one_to_ten() {
        assert_eq!(cron_preview_count(None).unwrap(), 3);
        assert_eq!(cron_preview_count(Some(1)).unwrap(), 1);
        assert_eq!(cron_preview_count(Some(10)).unwrap(), 10);
    }

    #[test]
    fn restrict_to_requested_keeps_everything_when_nothing_is_named() {
        let all = vec![3, 1, 2];
        assert_eq!(
            restrict_to_requested(all.clone(), None, |id| *id, "repo_ids").unwrap(),
            all
        );
        assert_eq!(
            restrict_to_requested(all.clone(), Some(vec![]), |id| *id, "repo_ids").unwrap(),
            all
        );
    }

    #[test]
    fn restrict_to_requested_keeps_the_schedules_order_not_the_callers() {
        // Write order is the schedule's: a retry of two copies must still
        // write them in the order the scheduler would.
        let narrowed =
            restrict_to_requested(vec![3, 1, 2], Some(vec![2, 3]), |id| *id, "repo_ids").unwrap();
        assert_eq!(narrowed, vec![3, 2]);
    }

    #[test]
    fn restrict_to_requested_tolerates_duplicates() {
        let narrowed =
            restrict_to_requested(vec![1, 2], Some(vec![2, 2]), |id| *id, "repo_ids").unwrap();
        assert_eq!(narrowed, vec![2]);
    }

    #[test]
    fn restrict_to_requested_rejects_an_id_the_schedule_does_not_have() {
        let err =
            restrict_to_requested(vec![1, 2], Some(vec![2, 9]), |id| *id, "repo_ids").unwrap_err();
        assert!(
            matches!(&err, ApiError::BadRequest(msg) if msg.contains("repo_ids")),
            "{err:?}"
        );
    }

    #[test]
    fn cron_preview_count_rejects_zero_and_more_than_ten() {
        let messages = [0, 11, u8::MAX].map(|requested| {
            helpers::rejection_message(cron_preview_count(Some(requested)).map(|_| ()))
        });
        assert_eq!(messages, ["count must be between 1 and 10"; 3]);
    }

    #[test]
    fn cron_preview_reports_a_valid_expression_that_never_fires() {
        // February 30th parses, but no year has one: the scheduler finds no run.
        let (expression, from) = ("0 0 30 2 *", utc(2026, 1, 1, 0, 0));
        assert!(validate_cron(expression).is_ok());
        let scheduler_error =
            calculate_next_run(expression, from, &jiff::tz::TimeZone::UTC).unwrap_err();
        assert!(scheduler_error.contains("no next occurrence"));
        assert_eq!(
            cron_preview(expression, from, &jiff::tz::TimeZone::UTC, 3),
            CronPreviewResponse::Invalid {
                error: scheduler_error
            }
        );
    }

    #[test]
    fn cron_preview_rejects_an_expression_too_long_to_save() {
        let limit = helpers::MaxLen::Name.chars();
        let too_long = CronPreviewResponse::Invalid {
            error: format!("cron_expression must be at most {limit} characters"),
        };
        // A valid weekday list padded to exactly the limit, then one past it.
        let at_limit = format!("0 2 * * 1{}", ",1".repeat((limit - 9) / 2));
        assert_eq!(at_limit.chars().count(), limit);
        assert_ne!(
            cron_preview(
                &at_limit,
                utc(2026, 1, 1, 0, 0),
                &jiff::tz::TimeZone::UTC,
                1
            ),
            too_long
        );
        assert_eq!(
            cron_preview(
                &format!("{at_limit}1"),
                utc(2026, 1, 1, 0, 0),
                &jiff::tz::TimeZone::UTC,
                1
            ),
            too_long
        );
    }

    #[test]
    fn cron_preview_reports_the_error_saving_would_report() {
        let preview = cron_preview(
            "60 2 * * *",
            utc(2026, 1, 1, 0, 0),
            &jiff::tz::TimeZone::UTC,
            3,
        );
        assert_eq!(
            preview,
            CronPreviewResponse::Invalid {
                error: validate_cron("60 2 * * *").unwrap_err()
            }
        );
    }

    #[test]
    fn cron_preview_error_is_the_one_saving_returns() {
        let preview = cron_preview(
            "60 2 * * *",
            utc(2026, 1, 1, 0, 0),
            &jiff::tz::TimeZone::UTC,
            3,
        );
        let saved = check_cron_expression("60 2 * * *");
        assert!(
            matches!(
                (&preview, &saved),
                (CronPreviewResponse::Invalid { error }, Err(ApiError::BadRequest(message)))
                    if error == message
                        && !message.starts_with("invalid cron expression: invalid cron expression")
            ),
            "the preview ({preview:?}) and saving ({saved:?}) must report the same error, once"
        );
    }

    #[test]
    fn hook_command_without_a_timeout_is_accepted() {
        assert!(validate_hook_commands(&[HookCommand::new("echo hi")]).is_ok());
    }

    #[test]
    fn hook_command_timeout_is_accepted_across_the_whole_range() {
        for seconds in [1, 3600, MAX_HOOK_COMMAND_TIMEOUT_SECONDS] {
            assert!(
                validate_hook_commands(&[HookCommand {
                    command: "sleep 1".to_owned(),
                    timeout_seconds: Some(seconds),
                }])
                .is_ok(),
                "{seconds} should be accepted"
            );
        }
    }

    /// Zero would be a command that can never finish in time, and anything
    /// past the bound would let a stuck hook hold a schedule open for longer
    /// than a day - the two things a hook timeout exists to prevent.
    #[test]
    fn hook_command_timeout_outside_the_range_is_rejected() {
        for seconds in [0, MAX_HOOK_COMMAND_TIMEOUT_SECONDS + 1] {
            let err = validate_hook_commands(&[HookCommand {
                command: "sleep 1".to_owned(),
                timeout_seconds: Some(seconds),
            }])
            .unwrap_err();
            assert!(
                matches!(err, ApiError::BadRequest(_)),
                "{seconds} should be a 400, got {err:?}"
            );
        }
    }

    /// The whole list is checked, not just its first entry.
    #[test]
    fn hook_command_script_is_capped_at_the_text_limit() {
        let limit = helpers::MaxLen::Text.chars();
        assert!(validate_hook_commands(&[HookCommand::new("a".repeat(limit))]).is_ok());
        let err = validate_hook_commands(&[
            HookCommand::new("echo one"),
            HookCommand::new("a".repeat(limit.saturating_add(1))),
        ])
        .unwrap_err();
        assert!(
            matches!(&err, ApiError::BadRequest(message) if message.starts_with("hook command ")),
            "{err:?}"
        );
    }

    #[test]
    fn a_bad_timeout_later_in_the_list_is_still_rejected() {
        let commands = vec![
            HookCommand::new("echo one"),
            HookCommand {
                command: "sleep 1".to_owned(),
                timeout_seconds: Some(0),
            },
        ];
        assert!(validate_hook_commands(&commands).is_err());
    }

    fn repo_input(repo_id: i64, required: Option<bool>) -> ScheduleRepoInput {
        ScheduleRepoInput { repo_id, required }
    }

    #[test]
    fn resolve_repo_targets_falls_back_to_the_single_repo_id() {
        let resolved = resolve_repo_targets(None, Some(7)).unwrap();
        assert_eq!(resolved, vec![(7, true)]);

        assert_eq!(resolve_repo_targets(None, None).unwrap(), []);
    }

    #[test]
    fn resolve_repo_targets_keeps_write_order_and_defaults_to_required() {
        let resolved = resolve_repo_targets(
            Some(&[repo_input(3, None), repo_input(9, Some(false))]),
            Some(1),
        )
        .unwrap();
        assert_eq!(resolved, vec![(3, true), (9, false)]);
    }

    #[test]
    fn resolve_repo_targets_rejects_an_empty_list() {
        assert!(matches!(
            resolve_repo_targets(Some(&[]), Some(1)),
            Err(ApiError::BadRequest(_))
        ));
    }

    #[test]
    fn resolve_repo_targets_rejects_the_same_repository_twice() {
        assert!(matches!(
            resolve_repo_targets(Some(&[repo_input(4, None), repo_input(4, None)]), None),
            Err(ApiError::BadRequest(_))
        ));
    }

    /// Without a required target a run would report success having written
    /// nothing, which is worse than no schedule at all.
    #[test]
    fn resolve_repo_targets_rejects_an_all_best_effort_list() {
        assert!(matches!(
            resolve_repo_targets(
                Some(&[repo_input(4, Some(false)), repo_input(5, Some(false))]),
                None
            ),
            Err(ApiError::BadRequest(_))
        ));
    }

    /// The bug this guards: `schedules.repo_id` took the first entry in write
    /// order, so a list that writes a best-effort copy first left health,
    /// quota and reports keyed to the target the schedule may lose.
    #[test]
    fn the_primary_is_the_first_required_target_not_the_first_written() {
        assert_eq!(primary_target(&[(5, false), (6, true)]), Some(6));
        assert_eq!(primary_target(&[(6, true), (5, false)]), Some(6));
        assert_eq!(primary_target(&[(6, true), (7, true)]), Some(6));
        assert_eq!(primary_target(&[]), None);
    }

    fn plan(
        requested: Option<&[(i64, bool)]>,
        effective_repo_id: Option<i64>,
        existing_targets: &[i64],
    ) -> RepoTargetPlan {
        RepoTargetPlan {
            requested: requested.map(<[(i64, bool)]>::to_vec),
            effective_repo_id,
            existing_targets: existing_targets.to_vec(),
        }
    }

    /// The bug this guards: re-enabling a multi-target schedule through the
    /// legacy bare-`repo_id` contract only pinged the primary, so a schedule
    /// paused while its offsite target was down came back enabled with that
    /// target still unreachable.
    #[test]
    fn an_update_that_keeps_the_target_list_has_to_reach_every_target() {
        assert_eq!(
            resulting_repo_targets(&plan(None, Some(1), &[1, 2]), Some(1)),
            vec![1, 2],
        );
    }

    #[test]
    fn a_request_sending_targets_is_checked_against_exactly_those() {
        let requested = [(2, true), (3, false)];
        assert_eq!(
            resulting_repo_targets(&plan(Some(&requested), Some(2), &[1, 2]), Some(1)),
            vec![2, 3],
        );
    }

    /// Moving the primary collapses the schedule onto that one repository, so
    /// the targets it is about to drop are not worth reaching.
    #[test]
    fn moving_the_primary_only_has_to_reach_the_new_repository() {
        assert_eq!(
            resulting_repo_targets(&plan(None, Some(9), &[1, 2]), Some(1)),
            vec![9],
        );
    }

    #[test]
    fn a_schedule_with_no_targets_falls_back_to_its_primary() {
        assert_eq!(
            resulting_repo_targets(&plan(None, Some(1), &[]), Some(1)),
            vec![1],
        );
        assert_eq!(
            resulting_repo_targets(&plan(None, None, &[1]), Some(1)),
            Vec::<i64>::new(),
        );
    }

    /// The bug this guards: `ScheduleDetailView` sends the whole current
    /// target list on every save, so an unrelated edit (rename, retention,
    /// cron) re-checked SSH reachability on every save even though the
    /// targets never moved - turning a transient outage on one target into a
    /// block on every other field too.
    #[test]
    fn resending_the_same_targets_in_a_different_order_is_not_a_change() {
        let requested = [(2, false), (1, true)];
        assert!(!repo_targets_changed(
            &plan(Some(&requested), Some(1), &[1, 2]),
            Some(1)
        ));
    }

    #[test]
    fn an_update_that_keeps_the_implicit_target_list_is_not_a_change() {
        assert!(!repo_targets_changed(
            &plan(None, Some(1), &[1, 2]),
            Some(1)
        ));
    }

    #[test]
    fn adding_a_target_is_a_change() {
        let requested = [(1, true), (3, false)];
        assert!(repo_targets_changed(
            &plan(Some(&requested), Some(1), &[1]),
            Some(1)
        ));
    }

    #[test]
    fn dropping_a_target_is_a_change() {
        let requested = [(1, true)];
        assert!(repo_targets_changed(
            &plan(Some(&requested), Some(1), &[1, 2]),
            Some(1)
        ));
    }

    #[test]
    fn moving_the_primary_is_a_change() {
        assert!(repo_targets_changed(&plan(None, Some(9), &[1, 2]), Some(1)));
    }

    /// The bug this guards: `ScheduleDetailView` sends the whole target list
    /// on every save, so measuring "new" against the primary alone made every
    /// secondary target need permission on every edit.
    #[test]
    fn a_target_the_schedule_already_writes_to_needs_no_fresh_permission() {
        let requested = [(1, true), (2, false)];
        assert_eq!(
            repos_needing_permission(&plan(Some(&requested), Some(1), &[1, 2]), Some(1)),
            Vec::<i64>::new(),
        );
    }

    #[test]
    fn only_a_repository_the_schedule_did_not_have_needs_permission() {
        let requested = [(1, true), (2, false), (3, false)];
        assert_eq!(
            repos_needing_permission(&plan(Some(&requested), Some(1), &[1, 2]), Some(1)),
            vec![3],
        );
    }

    /// The bug this guards: only *additions* were checked, so an operator
    /// holding nothing on the offsite copy could drop it off a shared
    /// schedule - stopping its backups - with a 200 and no check at all.
    #[test]
    fn dropping_a_target_needs_permission_on_the_repository_being_dropped() {
        let requested = [(1, true)];
        assert_eq!(
            repos_needing_permission(&plan(Some(&requested), Some(1), &[1, 2]), Some(1)),
            vec![2],
        );
    }

    #[test]
    fn swapping_one_target_for_another_needs_permission_on_both() {
        let requested = [(1, true), (3, false)];
        assert_eq!(
            repos_needing_permission(&plan(Some(&requested), Some(1), &[1, 2]), Some(1)),
            vec![2, 3],
        );
    }

    /// Falls back to the primary when the target list has not been backfilled
    /// for this schedule, so an unknown repository is still checked.
    #[test]
    fn an_empty_target_list_still_recognises_the_primary() {
        let requested = [(1, true), (4, true)];
        assert_eq!(
            repos_needing_permission(&plan(Some(&requested), Some(1), &[]), Some(1)),
            vec![4],
        );
    }

    /// A bare `repo_id` collapses the schedule onto that one repository, so
    /// the targets it drops are checked alongside the one it moves to.
    #[test]
    fn a_bare_repo_id_update_is_checked_for_what_it_drops_and_adds() {
        assert_eq!(
            repos_needing_permission(&plan(None, Some(2), &[1, 2]), Some(1)),
            vec![1],
        );
        assert_eq!(
            repos_needing_permission(&plan(None, Some(9), &[1, 2]), Some(1)),
            vec![1, 2, 9],
        );
        // An orphaned schedule: no primary, no targets, nothing to check -
        // `effective_repo_id` can only be `None` when the schedule had no
        // repository to begin with and the request names none either.
        assert_eq!(
            repos_needing_permission(&plan(None, None, &[]), None),
            Vec::<i64>::new(),
        );
    }

    // A schedule whose repository was deleted has nothing to check a grant
    // against, so only an admin may edit it or clear its failed reports - and
    // a token of the admin's only while it, too, holds Delete repo.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn only_an_admin_handles_an_orphaned_schedule(pool: sqlx::PgPool) {
        use axum::{
            Json,
            extract::{Path, State},
        };

        use crate::{api::auth::AuthUser, db, error::ApiError, test_support};

        let state = test_support::build_test_state(pool.clone(), b"orphaned-schedule-key");
        let orphan_id = sqlx::query_scalar!(
            "INSERT INTO schedules (cron_expression) VALUES ('0 3 * * *') RETURNING id"
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let orphan = db::get_schedule_by_id(&pool, orphan_id).await.unwrap();
        assert_eq!(orphan.repo_id, None);
        let admin = test_support::insert_auth_user(&pool, "orphan-admin").await;
        test_support::make_admin(&pool, admin.user_id).await;
        let user = test_support::insert_auth_user(&pool, "orphan-user").await;
        let narrowed = AuthUser {
            token: Some(std::sync::Arc::new(shared::types::ApiTokenPermissions {
                role_permissions: vec![shared::audit::RolePermission::CreateSchedule],
                repo_permissions: vec![shared::audit::RepoPermission::ModifySchedules],
                repo_ids: None,
            })),
            ..admin.clone()
        };

        super::check_schedule_edit_permission(&state, &admin, &orphan)
            .await
            .unwrap();
        let Json(cleared) =
            super::delete_failed_schedule_reports(State(state.clone()), admin, Path(orphan_id))
                .await
                .unwrap();
        assert_eq!(cleared.deleted, 0);
        for caller in [user, narrowed] {
            let edit = super::check_schedule_edit_permission(&state, &caller, &orphan).await;
            assert!(matches!(edit, Err(ApiError::Forbidden(_))), "{edit:?}");
            let clear = super::delete_failed_schedule_reports(
                State(state.clone()),
                caller,
                Path(orphan_id),
            )
            .await;
            assert!(matches!(clear, Err(ApiError::Forbidden(_))), "{clear:?}");
        }
    }

    const CANCEL_KEY: &[u8] = b"schedules-cancel-before-dispatch-key";

    /// An administrator, who may run and cancel any schedule.
    async fn insert_admin(pool: &PgPool, username: &str) -> AuthUser {
        let auth = crate::test_support::insert_auth_user(pool, username).await;
        let admin: Vec<i64> = db::list_roles(pool)
            .await
            .unwrap()
            .into_iter()
            .filter(|role| role.name == "admin")
            .map(|role| role.id)
            .collect();
        db::set_user_roles(pool, auth.user_id, &admin)
            .await
            .unwrap();
        auth
    }

    /// Regression test for a Cancel pressed right after Run now. The run's
    /// dispatch wakes hosts, waits for the repository and pushes a config
    /// before it sends `RunBackupNow`, while a cancel sent `CancelBackup` at
    /// once - so the cancel could reach the agent first. With nothing running,
    /// the agent answered that it had nothing to cancel, then ran the backup
    /// when its trigger arrived, and the report of that backup matched no run.
    ///
    /// Holding the repository lock keeps the dispatch from sending its trigger
    /// until the cancel is done, so the cancel lands first every time.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_cancel_before_the_run_is_dispatched_keeps_it_from_ever_starting(pool: PgPool) {
        let state = crate::test_support::build_test_state(pool.clone(), CANCEL_KEY);
        let auth = insert_admin(&pool, "cancel-early-admin").await;
        let repo_id = crate::test_support::insert_test_repo(&state, "cancel-early-repo").await;
        db::update_repo_ssh_host_key(&pool, repo_id, "ssh-ed25519 AAAACANCELEARLY")
            .await
            .unwrap();
        let agent = db::insert_agent(&pool, "cancel-early-host", None, "hash", None, None)
            .await
            .unwrap();
        let schedule = db::insert_schedule(
            &pool,
            repo_id,
            &db::ScheduleParams {
                keep_yearly: 0,
                ..db::ScheduleParams::for_test("cancel-early-schedule", "0 2 * * *")
            },
            None,
        )
        .await
        .unwrap();
        db::insert_schedule_targets(&pool, schedule.id, &[(agent.id, 0)])
            .await
            .unwrap();
        let (tx, mut agent_rx) = tokio::sync::mpsc::channel(32);
        state
            .registry
            .register(agent.id, tx, false, None, None)
            .await;

        let repo_guard = state.repo_lock.acquire(repo_id).await;
        run_schedule_now(State(state.clone()), auth.clone(), Path(schedule.id), None)
            .await
            .unwrap();
        cancel_running_backup(State(state.clone()), auth, Path(schedule.id))
            .await
            .unwrap();
        drop(repo_guard);
        state
            .background_task_tracker
            .assert_idle(std::time::Duration::from_secs(30))
            .await;

        let mut sent = Vec::new();
        while let Ok(msg) = agent_rx.try_recv() {
            sent.push(msg);
        }
        assert!(
            matches!(
                sent.as_slice(),
                [
                    shared::protocol::ServerToAgent::CancelBackup { repo_id: cancelled },
                    shared::protocol::ServerToAgent::ConfigUpdate(_),
                ] if cancelled.0 == repo_id
            ),
            "the agent must be told to cancel, and the dispatch that followed must stop after its \
             config push without sending the run; got {sent:?}"
        );
        let reports = sqlx::query!(
            "SELECT status = 'cancelled' AS \"cancelled!\", schedule_id, run_id FROM \
             backup_reports WHERE agent_id = $1",
            agent.id,
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        let [report] = reports.as_slice() else {
            panic!("the run must leave exactly its own report, got {reports:?}");
        };
        assert!(report.cancelled, "the run must be settled as cancelled");
        assert_eq!(report.schedule_id, Some(schedule.id));
        assert!(
            report.run_id.is_some(),
            "the report must still name its run"
        );
    }
}
