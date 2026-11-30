// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import type { BadgeTone } from './badge'
import { missedBackupStreak, scheduleRunStatus, type ScheduleHealthEntry } from './scheduleHealth'
import { catchUpPendingTitle } from './scheduleStatus'

/** Everything the Schedules list knows about one schedule's state. */
export interface ScheduleRowHealthInput {
  enabled: boolean
  /** `scheduleDisabledLabel()`: "Disabled", or why it was disabled automatically. */
  disabledLabel: string
  /** Disabled by the scheduler after repeated misses or errors, not by a person. */
  autoDisabled: boolean
  /** `scheduleCronError()`: why the saved cron expression no longer parses. */
  cronError: string | null
  running: boolean
  /** Every `/stats/health` entry of the schedule, one per target. */
  entries: readonly ScheduleHealthEntry[]
  /** Which targets are overdue and when each last backed up, one per line. */
  overdueTitle: string
  /** Target agents that are currently disconnected, with when they were last seen. */
  offlineAgents: readonly string[]
  catchUpPendingCount: number
  /** Agents whose runs write to the same repository at the same time as this one's. */
  overlapAgents: readonly string[]
}

/** The one chip a schedule row shows, and the status dot beside its name. */
export interface ScheduleRowHealth {
  label: string
  tone: BadgeTone
  /** Hover detail; empty when the label says it all. */
  title: string
  /** Needs attention: sorts the row to the top of its group. */
  problem: boolean
  /** The last run failed or warned, so the label leads to that run's output. */
  runIssue?: 'failed' | 'warning'
}

/**
 * Folds a schedule's state into a single chip. Problems that can coexist -
 * overdue, a failed or warned run, missed runs, an overlap with another agent
 * - are joined into one label ("Overdue · 1/3 missed") so a row never carries
 * a row of chips; otherwise the most telling state wins: running, a cron
 * expression that no longer parses, disabled, an offline agent, a pending
 * catch-up, and finally Healthy.
 */
export function scheduleRowHealth(input: ScheduleRowHealthInput): ScheduleRowHealth {
  if (input.running) {
    return { label: 'Running', tone: 'accent', title: '', problem: false }
  }
  // Checked before "Disabled": such a schedule never comes due again, whether
  // or not it is switched on, until its expression is corrected.
  if (input.cronError !== null) {
    return { label: 'Invalid cron', tone: 'danger', title: input.cronError, problem: true }
  }
  if (!input.enabled) {
    return {
      label: input.disabledLabel,
      tone: input.autoDisabled ? 'danger' : 'neutral',
      title: '',
      problem: input.autoDisabled,
    }
  }

  const parts: string[] = []
  const titles: string[] = []
  let tone: BadgeTone = 'warning'
  let runIssue: 'failed' | 'warning' | undefined

  if (input.entries.some((h) => h.is_overdue)) {
    parts.push('Overdue')
    titles.push(input.overdueTitle)
  }
  const failed = input.entries.find((h) => scheduleRunStatus(h) === 'failed')
  const warned = input.entries.find((h) => scheduleRunStatus(h) === 'warning')
  if (failed) {
    parts.push('Failed')
    tone = 'danger'
    runIssue = 'failed'
    if (failed.last_error_message) titles.push(failed.last_error_message)
  } else if (warned) {
    parts.push('Warning')
    runIssue = 'warning'
    if (warned.last_error_message) titles.push(warned.last_error_message)
  }
  const missed = missedBackupStreak(input.entries[0])
  if (missed) {
    parts.push(missed.label)
    titles.push(missed.title)
  }
  for (const agent of input.overlapAgents) {
    parts.push(`Overlaps ${agent}`)
    titles.push(`Writes to the same repository as ${agent} at the same time`)
  }
  if (parts.length > 0) {
    // A pending catch-up explains an overdue or missed run, so it stays on
    // the chip beside the problem rather than being hidden by it.
    if (input.catchUpPendingCount > 0) {
      parts.push('Catch-up pending')
      titles.push(catchUpPendingTitle(input.catchUpPendingCount))
    }
    return {
      label: parts.join(' · '),
      tone,
      title: titles.join('\n'),
      problem: true,
      ...(runIssue ? { runIssue } : {}),
    }
  }

  // Checked before "Agent offline": a catch-up is pending precisely because
  // the agent or host is away, and it is the more specific of the two.
  if (input.catchUpPendingCount > 0) {
    return {
      label: 'Catch-up pending',
      tone: 'info',
      title: catchUpPendingTitle(input.catchUpPendingCount),
      problem: false,
    }
  }
  if (input.offlineAgents.length > 0) {
    return {
      label: 'Agent offline',
      tone: 'warning',
      title: input.offlineAgents.join('\n'),
      problem: true,
    }
  }
  if (input.entries.every((h) => scheduleRunStatus(h) === null)) {
    return { label: 'Not run yet', tone: 'neutral', title: '', problem: false }
  }
  return { label: 'Healthy', tone: 'success', title: '', problem: false }
}
