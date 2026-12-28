// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import type {
  JobLimitsResponse,
  JobOrigin,
  JobWaitReason,
  QueuedJobResponse,
} from '../types/generated'
import { formatDuration } from './format'

/** What a job does, as a heading for its row. */
export function jobKindLabel(kind: QueuedJobResponse['kind']): string {
  switch (kind) {
    case 'agent_backup':
      return 'Backup'
    case 'agent_check':
      return 'Integrity check'
    case 'agent_verify':
      return 'Verify'
    case 'server_sync':
      return 'Repository sync'
    case 'break_lock':
      return 'Break lock'
    case 'delete_archive':
      return 'Archive deletion'
    case 'undo_deletes':
      return 'Undo deletes'
    case 'compact_repo':
      return 'Compaction'
    case 'maintenance':
      return 'Maintenance'
    case 'mount':
      return 'Mounted archive'
    case 'offsite_copy':
      return 'Offsite copy'
    case 'repo_copy':
      return 'Repository copy'
    case 'server_backup':
      return 'Server backup'
    case 'restore_test':
      return 'Restore test'
  }
}

export function jobOriginLabel(origin: JobOrigin): string {
  switch (origin) {
    case 'schedule':
      return 'Scheduled'
    case 'manual':
      return 'Started by hand'
    case 'catch_up':
      return 'Catch-up'
  }
}

function waitReason(job: QueuedJobResponse, reason: JobWaitReason): string {
  switch (reason) {
    case 'overall_limit':
      return 'the limit of jobs on this server'
    case 'repository_host_limit':
      return `the limit of jobs on ${job.repo_host ?? 'the repository host'}`
    case 'agent_limit':
      return `the limit of jobs on agent ${job.hostname ?? job.agent_id}`
    case 'repository':
      return `repository ${job.repo_name}, which is in use`
  }
}

/** Why a job waits, or that it is about to have its turn. */
export function waitText(job: QueuedJobResponse): string {
  if (job.waiting_for.length === 0) return 'Next in line'
  return `Waits for ${job.waiting_for.map((reason) => waitReason(job, reason)).join(' and ')}`
}

/** Time from `since` to `now`, never negative: clocks differ a little. */
export function elapsedSince(since: string, now: number): string {
  return formatDuration(Math.max(0, Math.floor((now - Date.parse(since)) / 1000)))
}

/** Each limit that is set, like "8 on this server". */
function setLimits(limits: JobLimitsResponse): string[] {
  return [
    limits.overall > 0 ? `${limits.overall} on this server` : null,
    limits.per_repo_host > 0 ? `${limits.per_repo_host} per repository host` : null,
    limits.per_agent > 0 ? `${limits.per_agent} per agent` : null,
  ].filter((part) => part !== null)
}

/** The limits in force in one line, or that there are none. */
export function limitsText(limits: JobLimitsResponse): string {
  const set = setLimits(limits)
  if (set.length === 0) return 'No limit is set, so jobs only wait for their repository.'
  return `Jobs at the same time: at most ${set.join(', ')}.`
}

/** The limits as the System settings hold them; one is NaN while it cannot be saved. */
export interface JobLimitSettings {
  max_concurrent_jobs: number
  max_concurrent_jobs_per_repo_host: number
  max_concurrent_jobs_per_agent: number
}

/**
 * The limits of the System settings in one line, for while they are folded.
 * One that cannot be saved is all it says, since its field and error are hidden.
 */
export function jobLimitsPreview(form: JobLimitSettings): string {
  const limits = {
    overall: form.max_concurrent_jobs,
    per_repo_host: form.max_concurrent_jobs_per_repo_host,
    per_agent: form.max_concurrent_jobs_per_agent,
  }
  if (Object.values(limits).some(Number.isNaN)) return 'A limit needs a valid value'
  const set = setLimits(limits)
  return set.length === 0 ? 'No limit' : `At most ${set.join(', ')}`
}
