// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { apiClient } from './client'
import type {
  ScheduleFailureAction,
  ScheduleRow,
  ScheduleType,
  ScheduleView,
} from '../types/schedule'
import type {
  CronPreviewResponse,
  DeleteFailedReportsResponse,
  FailedReportCountResponse,
  FsSnapshotMode,
  ScheduleFilesMode,
  HookCommand,
  ReportListResponse,
  ScheduleCatchUpSourcesResponse,
  ScheduleBackupSourcesResponse,
  ScheduleRepoResponse,
  ScheduleTargetResponse,
  ScheduleTemplate,
  ScheduleWakeOverride,
  HealthSummaryResponse,
} from '../types/generated'

export interface ScheduleAgentBackupSourcesOverride {
  agent_id: number
  paths: string[]
}

export interface ScheduleAgentTextOverride {
  agent_id: number
  raw_text: string
}

export interface ScheduleAgentCommandsOverride {
  agent_id: number
  pre_backup_commands: HookCommand[]
  post_backup_commands: HookCommand[]
}

/** One repository a schedule writes into, as sent to the API. */
export interface ScheduleRepoTarget {
  repo_id: number
  /**
   * Whether a failure on this repository fails the whole run. A best-effort
   * target (`false`) is reported as a warning and never stops the run.
   */
  required: boolean
}

export interface CreateScheduleRequest {
  name: string
  cron_expression: string
  enabled: boolean
  canary_enabled: boolean
  vm_snapshot_enabled?: boolean
  database_backup_enabled?: boolean
  fs_snapshot?: FsSnapshotMode
  /** Size of an LVM snapshot, in percent of its volume: 1 to 100. */
  lvm_snapshot_percent?: number
  /** Where the files come from: each host's set, the schedule's own, or none. */
  files_mode: ScheduleFilesMode
  /** Whether a schedule taking each host's files runs the hosts' commands. */
  run_host_commands: boolean
  /** Whether a schedule with its own files also runs the hosts' commands. */
  run_host_commands_with_own_files: boolean
  exclude_patterns_raw: string
  include_patterns_raw: string
  file_change_patterns_raw: string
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
  /** Days between restore tests of each host's newest archive; 0 for none. */
  restore_test_interval_days: number
  backup_sources: string[]
  backup_sources_per_agent?: ScheduleAgentBackupSourcesOverride[]
  exclude_patterns_per_agent?: ScheduleAgentTextOverride[]
  include_patterns_per_agent?: ScheduleAgentTextOverride[]
  file_change_patterns_per_agent?: ScheduleAgentTextOverride[]
  commands_per_agent?: ScheduleAgentCommandsOverride[]
  agent_ids: number[]
  /**
   * The schedule's primary repository. Kept alongside `repo_targets` because
   * everything that reads a schedule's repository (health, quotas, reports)
   * still keys off this one; the backend re-points it at the first target.
   */
  repo_id: number
  /** Every repository this schedule writes into, in write order. */
  repo_targets: ScheduleRepoTarget[]
  schedule_type: ScheduleType
  on_failure: ScheduleFailureAction
}

// The detail page's save flow builds this incrementally (only the fields
// relevant to the current per-agent override toggles get set) and never
// includes `schedule_type` - it isn't editable after creation. The schedules
// list's inline enable/disable toggle sends an even smaller subset.
//
// `cron_expression` and `enabled` stay required: the backend's
// UpdateScheduleRequest declares `cron_expression` as a non-optional String
// (omitting it fails cron validation) and defaults a missing `enabled` to
// `true` (omitting it would silently re-enable a disabled schedule).
export type UpdateScheduleRequest = Pick<CreateScheduleRequest, 'cron_expression' | 'enabled'> &
  Partial<Omit<CreateScheduleRequest, 'schedule_type' | 'cron_expression' | 'enabled'>>

export interface RunScheduleRequest {
  agent_ids?: number[]
  /** Only these of the schedule's repositories; a retry names the one that failed. */
  repo_ids?: number[]
}

/**
 * Checks a cron expression with the validator saving a schedule uses and, when it is valid,
 * returns its next runs as the scheduler will fire them in the server's timezone.
 */
export async function previewCron(cronExpression: string): Promise<CronPreviewResponse> {
  const response = await apiClient.get<CronPreviewResponse>('/schedules/cron-preview', {
    params: { cron_expression: cronExpression },
  })
  return response.data
}

/** The workload templates a new backup schedule can start from. */
export async function listScheduleTemplates(): Promise<ScheduleTemplate[]> {
  const response = await apiClient.get<ScheduleTemplate[]>('/schedules/templates')
  return response.data
}

export async function listSchedules(options?: { timeout?: number }): Promise<ScheduleView[]> {
  const response = await apiClient.get<ScheduleView[]>('/schedules', {
    timeout: options?.timeout,
  })
  return response.data
}

export async function getSchedule(id: number | string): Promise<ScheduleView> {
  const response = await apiClient.get<ScheduleView>(`/schedules/${id}`)
  return response.data
}

export async function createSchedule(data: CreateScheduleRequest): Promise<ScheduleView> {
  const response = await apiClient.post<ScheduleView>('/schedules', data)
  return response.data
}

export async function updateSchedule(
  id: number | string,
  data: UpdateScheduleRequest,
): Promise<ScheduleView> {
  const response = await apiClient.put<ScheduleView>(`/schedules/${id}`, data)
  return response.data
}

export async function deleteSchedule(id: number | string): Promise<void> {
  await apiClient.delete(`/schedules/${id}`)
}

export async function runSchedule(
  id: number | string,
  data: RunScheduleRequest = {},
): Promise<void> {
  await apiClient.post(`/schedules/${id}/run`, data)
}

export async function cancelSchedule(id: number | string): Promise<void> {
  await apiClient.post(`/schedules/${id}/cancel`)
}

export async function listScheduleRepos(id: number | string): Promise<ScheduleRepoResponse[]> {
  const response = await apiClient.get<ScheduleRepoResponse[]>(`/schedules/${id}/repos`)
  return response.data
}

export async function listScheduleTargets(id: number | string): Promise<ScheduleTargetResponse[]> {
  const response = await apiClient.get<ScheduleTargetResponse[]>(`/schedules/${id}/targets`)
  return response.data
}

/**
 * Which of a schedule's hosts and repositories are marked as not always online
 * - the ones its catch-up floor applies to.
 */
export async function getScheduleCatchUpSources(
  id: number | string,
): Promise<ScheduleCatchUpSourcesResponse> {
  const response = await apiClient.get<ScheduleCatchUpSourcesResponse>(`/schedules/${id}/catch-up`)
  return response.data
}

export async function getScheduleBackupSources(
  id: number | string,
): Promise<ScheduleBackupSourcesResponse> {
  const response = await apiClient.get<ScheduleBackupSourcesResponse>(`/schedules/${id}/sources`)
  return response.data
}

export async function listScheduleReports(
  id: number | string,
  limit?: number,
  offset?: number,
): Promise<ReportListResponse> {
  const response = await apiClient.get<ReportListResponse>(`/schedules/${id}/reports`, {
    params: { limit, offset },
  })
  return response.data
}

export async function deleteFailedScheduleReports(
  id: number | string,
): Promise<DeleteFailedReportsResponse> {
  const response = await apiClient.delete<DeleteFailedReportsResponse>(
    `/schedules/${id}/reports/failed`,
  )
  return response.data
}

/**
 * Unbounded by the report list's own pagination window - the true count a
 * "clean up failed backups" confirmation is about to delete.
 */
export async function countFailedScheduleReports(id: number | string): Promise<number> {
  const response = await apiClient.get<FailedReportCountResponse>(
    `/schedules/${id}/reports/failed/count`,
  )
  return response.data.count
}

export async function listRepoSchedules(repoId: number | string): Promise<ScheduleRow[]> {
  const response = await apiClient.get<ScheduleRow[]>(`/repos/${repoId}/schedules`)
  return response.data
}

/**
 * Backup health per (schedule, target host).
 *
 * `scheduleId` narrows it to a single schedule server-side. A page that only
 * renders one schedule's hosts should always pass it: unfiltered, the endpoint
 * walks every schedule target in the installation and does two lookups into
 * the report history for each.
 */
export async function getScheduleHealth(options?: {
  timeout?: number
  scheduleId?: number | string
}): Promise<HealthSummaryResponse[]> {
  const response = await apiClient.get<HealthSummaryResponse[]>('/stats/health', {
    timeout: options?.timeout,
    params: options?.scheduleId == null ? undefined : { schedule_id: options.scheduleId },
  })
  return response.data
}
