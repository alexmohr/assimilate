// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import type { HostProtection, RuleResult } from '../types/generated'

export function makeRule(overrides: Partial<RuleResult> = {}): RuleResult {
  return {
    rule: 'recent_backup',
    outcome: 'met',
    points: 40,
    detail: 'Every schedule backed up on time',
    fix: null,
    ...overrides,
  }
}

/** A host that is backed up but has a single copy. */
export function makeProtection(overrides: Partial<HostProtection> = {}): HostProtection {
  return {
    agent_id: 3,
    hostname: 'web-01',
    domain: null,
    score: 72,
    limited_view: false,
    rules: [
      makeRule(),
      makeRule({
        rule: 'second_copy',
        outcome: 'missing',
        points: 15,
        detail: 'nightly backs up to nas alone',
        fix: { kind: 'schedule_targets', schedule_id: 7 },
      }),
    ],
    ...overrides,
  }
}
