// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import type {
  FsSnapshotMode,
  HookCommand,
  ScheduleFilesMode,
  ScheduleWakeOverride,
} from './generated'

export type { ScheduleFilesMode }

/**
 * The editable shape behind the schedule detail form. Lives here rather than
 * inline in the view so the tab components can be typed against it.
 */

export interface ScheduleFormState {
  name: string
  cron_expression: string
  enabled: boolean
  canary_enabled: boolean
  vm_snapshot_enabled: boolean
  database_backup_enabled: boolean
  fs_snapshot: FsSnapshotMode
  lvm_snapshot_percent: number
  exclude_patterns: string
  include_patterns: string
  file_change_patterns: string
  ignore_global_excludes: boolean
  keep_hourly: number
  keep_daily: number
  keep_weekly: number
  keep_monthly: number
  keep_yearly: number
  compact_enabled: boolean
  rate_limit_kbps: number
  pre_backup_commands: HookCommand[]
  post_backup_commands: HookCommand[]
  hook_timeout_seconds: number
  missed_backup_threshold: number
  wake_override: ScheduleWakeOverride
  catch_up_min_lead_minutes: number
  /** Days between restore tests; 0 leaves them off. */
  restore_test_interval_days: number
  backup_sources: string
  files_mode: ScheduleFilesMode
  /** Whether each host's own pre/post-backup commands run around the files. */
  run_host_commands: boolean
  /** Whether a schedule with its own files also runs each host's commands. */
  run_host_commands_with_own_files: boolean
}

/**
 * The form's starting shape: what a new schedule looks like before anything
 * is typed into it, and what a loaded schedule's fields fall back to before
 * `populateForm()` overwrites them. Exported so tests can build fixtures
 * against the same defaults instead of re-typing them.
 */
export const DEFAULT_SCHEDULE_FORM_STATE: ScheduleFormState = {
  name: '',
  cron_expression: '0 2 * * *',
  enabled: true,
  canary_enabled: true,
  vm_snapshot_enabled: false,
  database_backup_enabled: false,
  fs_snapshot: 'off',
  lvm_snapshot_percent: 10,
  exclude_patterns: '',
  include_patterns: '',
  file_change_patterns: '',
  ignore_global_excludes: false,
  keep_hourly: 24,
  keep_daily: 7,
  keep_weekly: 4,
  keep_monthly: 12,
  keep_yearly: 10,
  compact_enabled: true,
  rate_limit_kbps: 0,
  pre_backup_commands: [],
  post_backup_commands: [],
  hook_timeout_seconds: 60,
  missed_backup_threshold: 3,
  wake_override: 'host_default',
  catch_up_min_lead_minutes: 120,
  restore_test_interval_days: 0,
  backup_sources: '',
  files_mode: 'host',
  run_host_commands: true,
  run_host_commands_with_own_files: false,
}

/**
 * Per-agent overrides for a multi-host schedule. Each record is keyed by agent
 * id; a missing or empty entry means "fall back to the schedule-level value".
 */
export interface ScheduleAgentOverrides {
  usePerHostExcludes: boolean
  perHostExcludes: Record<number, string>
  usePerHostIncludes: boolean
  perHostIncludes: Record<number, string>
  usePerHostFileChangePatterns: boolean
  perHostFileChangePatterns: Record<number, string>
  usePerAgentCmds: boolean
  perAgentPreCmds: Record<number, HookCommand[]>
  perAgentPostCmds: Record<number, HookCommand[]>
  /**
   * Set when the user asked every host to use the schedule's shared values:
   * the next save deletes the per-host rows rather than leaving them alone.
   */
  clearPerHost?: boolean
}
