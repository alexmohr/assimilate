// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import type { RestoreTestState, RestoreTestTarget } from '../types/generated'
import type { BadgeTone } from './badge'
import { formatBytes, formatDateShort } from './format'

/** The schedule, host or repository whose restore tests are shown. */
export interface RestoreTestScope {
  scheduleId?: number
  hostname?: string
  repoId?: number
}

export interface RestoreTestBadge {
  tone: BadgeTone
  label: string
  title: string
}

/** The longest restore test interval the server takes, in days. */
export const MAX_RESTORE_TEST_INTERVAL_DAYS = 365

/** Worst first: one target that does not restore outweighs all that do. */
const WORST_FIRST: readonly RestoreTestState[] = ['failed', 'stale', 'pending', 'verified']

const TONES: Record<RestoreTestState, BadgeTone> = {
  failed: 'danger',
  stale: 'warning',
  pending: 'neutral',
  verified: 'success',
}

const LABELS: Record<RestoreTestState, string> = {
  failed: 'Restore test failed',
  stale: 'Restore test overdue',
  pending: 'Restore test pending',
  verified: 'Verified restorable',
}

export function inScope(target: RestoreTestTarget, scope: RestoreTestScope): boolean {
  return (
    (scope.scheduleId === undefined || target.schedule_id === scope.scheduleId) &&
    (scope.hostname === undefined || target.hostname === scope.hostname) &&
    (scope.repoId === undefined || target.repo_id === scope.repoId)
  )
}

/** "Verified restorable · Jan 4, 03:00 AM", or what is wrong with the tests. */
export function restoreTestStateLabel(state: RestoreTestState, verifiedAt: string | null): string {
  return state === 'verified' ? `${LABELS[state]} · ${formatDateShort(verifiedAt)}` : LABELS[state]
}

export function restoreTestTone(state: RestoreTestState): BadgeTone {
  return TONES[state]
}

/**
 * One badge for all of `targets`: the worst state among them, and for tests
 * that all passed the date of the oldest. `null` when nothing is tested.
 */
export function restoreTestBadge(targets: readonly RestoreTestTarget[]): RestoreTestBadge | null {
  const state = WORST_FIRST.find((candidate) => targets.some((t) => t.state === candidate))
  if (state === undefined) return null
  const oldest = targets
    .map((t) => t.verified_at)
    .filter((at) => at !== null)
    .sort((a, b) => Date.parse(a) - Date.parse(b))
  return {
    tone: TONES[state],
    label: restoreTestStateLabel(state, oldest[0] ?? null),
    title: targets
      .map(
        (t) => `${t.hostname} in ${t.repo_name}: ${restoreTestStateLabel(t.state, t.verified_at)}`,
      )
      .join('\n'),
  }
}

/** What the latest test of a target did: how much it verified, or why it did not. */
export function restoreTestResult(target: RestoreTestTarget): string {
  switch (target.last_status) {
    case 'passed':
      return `${target.last_files ?? 0} files verified, ${formatBytes(target.last_bytes ?? 0)}`
    case 'failed':
      return target.last_error ?? 'Failed'
    case 'not_run':
      return `Could not run: ${target.last_error ?? 'no reason given'}`
    case 'running':
    case null:
      return 'Not tested yet'
  }
}
