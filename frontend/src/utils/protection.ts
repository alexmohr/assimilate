// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import type { RouteLocationRaw } from 'vue-router'
import type {
  HostProtection,
  ProtectionFix,
  ProtectionRule,
  RuleOutcome,
  RuleResult,
} from '../types/generated'
import type { BadgeTone } from './badge'

const RULE_LABELS: Record<ProtectionRule, string> = {
  recent_backup: 'Recent backup',
  second_copy: 'Second copy',
  offsite_copy: 'Offsite copy',
  append_only_copy: 'Append-only copy',
  repository_check: 'Repository check',
  restore_test: 'Restore test',
  key_escrow: 'Key escrow',
  virtual_machines: 'Virtual machines',
  databases: 'Databases',
  consistent_files: 'Consistent files',
}

const OUTCOMES: Record<RuleOutcome, { label: string; tone: BadgeTone }> = {
  met: { label: 'OK', tone: 'success' },
  missing: { label: 'Missing', tone: 'danger' },
  unknown: { label: 'Unknown', tone: 'neutral' },
  not_applicable: { label: 'Not needed', tone: 'neutral' },
}

/** What to fix comes first, what does not concern the host last. */
const OUTCOME_ORDER: readonly RuleOutcome[] = ['missing', 'unknown', 'met', 'not_applicable']

export function ruleLabel(rule: ProtectionRule): string {
  return RULE_LABELS[rule]
}

export function outcomeLabel(outcome: RuleOutcome): string {
  return OUTCOMES[outcome].label
}

export function outcomeTone(outcome: RuleOutcome): BadgeTone {
  return OUTCOMES[outcome].tone
}

/** The points a rule earned, or a dash where it does not count. */
export function rulePoints(result: RuleResult): string {
  switch (result.outcome) {
    case 'met':
      return `${result.points} of ${result.points}`
    case 'missing':
      return `0 of ${result.points}`
    case 'unknown':
    case 'not_applicable':
      return '-'
  }
}

/** The rules of a breakdown, what to fix first and the most valuable of it first. */
export function rankedRules(rules: readonly RuleResult[]): RuleResult[] {
  return [...rules].sort(
    (a, b) =>
      OUTCOME_ORDER.indexOf(a.outcome) - OUTCOME_ORDER.indexOf(b.outcome) || b.points - a.points,
  )
}

/** Below 50 is what the server reports under Needs attention. */
export function protectionTone(score: number | null): BadgeTone {
  if (score === null) return 'neutral'
  if (score < 50) return 'danger'
  return score < 80 ? 'warning' : 'success'
}

/** "72%", or a dash while the score is not known. */
export function scoreLabel(host: HostProtection | undefined): string {
  return typeof host?.score === 'number' ? `${host.score}%` : '-'
}

/** The names of the rules a host misses, or that it is known to miss none. */
export function missingRules(host: HostProtection): string {
  const missing = rankedRules(host.rules).filter((result) => result.outcome === 'missing')
  if (missing.length === 0) return host.score === null ? '-' : 'Nothing'
  return missing.map((result) => ruleLabel(result.rule)).join(', ')
}

/**
 * Orders hosts by score: ascending for a positive `sign`, descending for a
 * negative one, and those without a score last either way.
 */
export function compareScores(
  a: HostProtection | undefined,
  b: HostProtection | undefined,
  sign: number,
): number {
  const [left, right] = [a?.score ?? null, b?.score ?? null]
  if (left === null || right === null) return Number(left === null) - Number(right === null)
  return (left - right) * sign
}

/** The page on which a missing point is fixed. */
export function fixRoute(fix: ProtectionFix, agentId: number): RouteLocationRaw {
  const settings = (path: string, section: string): RouteLocationRaw => ({
    path,
    query: { tab: 'settings', section },
  })
  switch (fix.kind) {
    case 'new_schedule':
      return { path: '/schedules/new', query: { agent_id: String(agentId) } }
    case 'schedule':
      return { path: `/schedules/${fix.schedule_id}` }
    case 'schedule_targets':
      return settings(`/schedules/${fix.schedule_id}`, 'targets')
    case 'schedule_sources':
      return { path: `/schedules/${fix.schedule_id}`, query: { tab: 'sources' } }
    case 'schedule_advanced':
      return settings(`/schedules/${fix.schedule_id}`, 'advanced')
    case 'repository_schedules':
      return { path: `/repos/${fix.repo_id}`, query: { tab: 'schedules' } }
    case 'repository_append_only':
      return settings(`/repos/${fix.repo_id}`, 'append-only')
    case 'repository_offsite_copy':
      return settings(`/repos/${fix.repo_id}`, 'offsite')
    case 'server_backup':
      return { path: '/server-backup' }
  }
}
