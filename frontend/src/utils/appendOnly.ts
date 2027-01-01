// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { formatDate } from './format'
import type { BadgeTone } from './badge'
import type {
  MaintenanceOutcome,
  MaintenanceRunKind,
  MaintenanceRunResponse,
  UndoState,
} from '../types/generated'

// A record keyed by every outcome, so a variant added on the server and missing
// here is a compile error instead of an outcome that quietly fails the narrow.
const MAINTENANCE_OUTCOME_KEYS = {
  ok: true,
  stopped: true,
  check_failed: true,
  failed: true,
} satisfies Record<MaintenanceOutcome, true>

const MAINTENANCE_OUTCOMES: readonly string[] = Object.keys(MAINTENANCE_OUTCOME_KEYS)

/** Narrows the plain string a run row carries to the outcomes the server writes. */
export function isMaintenanceOutcome(value: string): value is MaintenanceOutcome {
  return MAINTENANCE_OUTCOMES.some((outcome) => outcome === value)
}

export interface OutcomeBadge {
  label: string
  tone: BadgeTone
}

function outcomeBadge(outcome: MaintenanceOutcome): OutcomeBadge {
  switch (outcome) {
    case 'ok':
      return { label: 'OK', tone: 'success' }
    case 'stopped':
      return { label: 'Stopped', tone: 'warning' }
    case 'check_failed':
      return { label: 'Check failed', tone: 'danger' }
    case 'failed':
      return { label: 'Failed', tone: 'danger' }
  }
}

/**
 * The badge for a run's outcome. A value this build does not know (a tab left
 * open across a deploy) shows as itself in the neutral tone rather than
 * borrowing the look of a known one.
 */
export function maintenanceOutcomeBadge(
  run: Pick<MaintenanceRunResponse, 'outcome'>,
): OutcomeBadge {
  return isMaintenanceOutcome(run.outcome)
    ? outcomeBadge(run.outcome)
    : { label: run.outcome, tone: 'neutral' }
}

/** The badge for where undoing a repository's deletes stands. */
export function undoStateBadge(state: UndoState): OutcomeBadge {
  switch (state) {
    case 'running':
      return { label: 'Running', tone: 'info' }
    case 'done':
      return { label: 'Undone', tone: 'success' }
    case 'failed':
      return { label: 'Failed', tone: 'danger' }
    case 'put_back':
      return { label: 'Put back', tone: 'neutral' }
  }
}

/** The most days a deleted archive can be kept, as the server allows. */
export const MAX_DELETION_DELAY_DAYS = 90

/** Said of an archive whose deletion is scheduled. */
export function deletionDateText(dueAt: string): string {
  return `Will be deleted on ${formatDate(dueAt)}`
}

/** Said of an archive on the deletion queue; `dueAt` is null once that is over. */
export function queuedDeletionText(dueAt: string | null): string {
  return dueAt === null ? 'Removed at next maintenance' : deletionDateText(dueAt)
}

/** What a run did: everything, or only the deletions somebody asked for. */
export function maintenanceRunLabel(kind: MaintenanceRunKind): string {
  switch (kind) {
    case 'full':
      return 'Maintenance'
    case 'deletion':
      return 'Deletion only'
  }
}

/** Seconds a run took, or null while it is still going. */
export function maintenanceRunSeconds(
  run: Pick<MaintenanceRunResponse, 'started_at' | 'finished_at'>,
): number | null {
  if (run.finished_at === null) return null
  const secs = (Date.parse(run.finished_at) - Date.parse(run.started_at)) / 1000
  return Number.isFinite(secs) && secs >= 0 ? Math.round(secs) : null
}
