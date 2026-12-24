// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Workload templates: starting points for a new backup schedule, served by
//! the server and filled into the new-schedule wizard.

use serde::Serialize;
use ts_rs::TS;
use utoipa::ToSchema;

/// The workloads there is a template for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, TS, ToSchema)]
#[ts(export)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleTemplateId {
    /// A host serving websites.
    WebServer,
    /// A host running database servers.
    DatabaseHost,
    /// A desktop or laptop.
    Workstation,
    /// A host running Docker containers.
    DockerHost,
}

/// A starting point for a new backup schedule.
///
/// It only fills in the form: nothing records which template a schedule came
/// from, and every value can be changed before and after it is created.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS, ToSchema)]
#[ts(export)]
pub struct ScheduleTemplate {
    /// Which workload this is for.
    pub id: ScheduleTemplateId,
    /// Name shown in the list of templates.
    pub name: String,
    /// What the schedule backs up, in one or two sentences.
    pub description: String,
    /// The schedule's own backup paths, on every host it targets.
    pub backup_sources: Vec<String>,
    /// Raw exclude pattern text, with a comment above each group saying what
    /// it leaves out.
    pub exclude_patterns_raw: String,
    /// The excluded patterns that cover live database files. They are only
    /// safe to leave out while the schedule dumps the databases; empty for a
    /// template that takes no dumps.
    pub live_database_excludes: Vec<String>,
    /// Whether the schedule dumps the databases each host includes.
    pub database_backup_enabled: bool,
    /// When it runs, in the server's timezone.
    pub cron_expression: String,
    /// How many consecutive missed backups it tolerates.
    pub missed_backup_threshold: i32,
    /// Number of hourly backups to keep.
    pub keep_hourly: i32,
    /// Number of daily backups to keep.
    pub keep_daily: i32,
    /// Number of weekly backups to keep.
    pub keep_weekly: i32,
    /// Number of monthly backups to keep.
    pub keep_monthly: i32,
    /// Number of yearly backups to keep.
    pub keep_yearly: i32,
    /// What to know before using it, one sentence or two each.
    pub notes: Vec<String>,
}
