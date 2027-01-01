// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { describe, expect, it } from 'vitest'
import { makeProtection, makeRule } from '../test-utils/protection'
import {
  compareScores,
  fixRoute,
  missingRules,
  outcomeLabel,
  outcomeTone,
  protectionTone,
  rankedRules,
  rulePoints,
  scoreLabel,
} from './protection'

describe('rules', () => {
  it('ranks what to fix first, by value, and what does not count last', () => {
    const rules = [
      makeRule({ rule: 'databases', outcome: 'not_applicable', points: 10 }),
      makeRule({ rule: 'recent_backup', outcome: 'met', points: 40 }),
      makeRule({ rule: 'restore_test', outcome: 'missing', points: 10 }),
      makeRule({ rule: 'offsite_copy', outcome: 'unknown', points: 15 }),
      makeRule({ rule: 'second_copy', outcome: 'missing', points: 15 }),
    ]
    expect(rankedRules(rules).map((r) => r.rule)).toEqual([
      'second_copy',
      'restore_test',
      'offsite_copy',
      'recent_backup',
      'databases',
    ])
  })

  it('shows points only where they count', () => {
    expect(rulePoints(makeRule({ outcome: 'met', points: 15 }))).toBe('15 of 15')
    expect(rulePoints(makeRule({ outcome: 'missing', points: 15 }))).toBe('0 of 15')
    expect(rulePoints(makeRule({ outcome: 'unknown' }))).toBe('-')
    expect(rulePoints(makeRule({ outcome: 'not_applicable' }))).toBe('-')
  })

  it('marks only a missing rule as a problem', () => {
    expect(outcomeTone('missing')).toBe('danger')
    expect(outcomeTone('unknown')).toBe('neutral')
    expect(outcomeLabel('not_applicable')).toBe('Not needed')
  })

  it('names what is missing, and claims nothing while the score is unknown', () => {
    expect(missingRules(makeProtection())).toBe('Second copy')
    expect(missingRules(makeProtection({ rules: [makeRule()], score: 100 }))).toBe('Nothing')
    expect(missingRules(makeProtection({ rules: [], score: null }))).toBe('-')
  })
})

describe('scores', () => {
  it('have a tone and a label', () => {
    expect([null, 0, 49, 50, 79, 80, 100].map(protectionTone)).toEqual([
      'neutral',
      'danger',
      'danger',
      'warning',
      'warning',
      'success',
      'success',
    ])
    expect(scoreLabel(makeProtection({ score: 0 }))).toBe('0%')
    expect(scoreLabel(makeProtection({ score: null }))).toBe('-')
    expect(scoreLabel(undefined)).toBe('-')
  })

  it('sort in either direction, with unknown ones last', () => {
    const [low, high, none] = [10, 90, null].map((score) => makeProtection({ score }))
    expect(compareScores(low, high, 1)).toBeLessThan(0)
    expect(compareScores(low, high, -1)).toBeGreaterThan(0)
    for (const sign of [1, -1]) {
      expect(compareScores(none, low, sign)).toBeGreaterThan(0)
      expect(compareScores(low, undefined, sign)).toBeLessThan(0)
      expect(compareScores(none, undefined, sign)).toBe(0)
    }
  })
})

describe('fixRoute', () => {
  it('opens the page that fixes the point', () => {
    const settings = (path: string, section: string): object => ({
      path,
      query: { tab: 'settings', section },
    })
    expect(fixRoute({ kind: 'new_schedule' }, 3)).toEqual({
      path: '/schedules/new',
      query: { agent_id: '3' },
    })
    expect(fixRoute({ kind: 'schedule', schedule_id: 7 }, 3)).toEqual({ path: '/schedules/7' })
    expect(fixRoute({ kind: 'schedule_targets', schedule_id: 7 }, 3)).toEqual(
      settings('/schedules/7', 'targets'),
    )
    expect(fixRoute({ kind: 'schedule_sources', schedule_id: 7 }, 3)).toEqual({
      path: '/schedules/7',
      query: { tab: 'sources' },
    })
    expect(fixRoute({ kind: 'schedule_advanced', schedule_id: 7 }, 3)).toEqual(
      settings('/schedules/7', 'advanced'),
    )
    expect(fixRoute({ kind: 'repository_schedules', repo_id: 5 }, 3)).toEqual({
      path: '/repos/5',
      query: { tab: 'schedules' },
    })
    expect(fixRoute({ kind: 'repository_append_only', repo_id: 5 }, 3)).toEqual(
      settings('/repos/5', 'append-only'),
    )
    expect(fixRoute({ kind: 'repository_offsite_copy', repo_id: 5 }, 3)).toEqual(
      settings('/repos/5', 'offsite'),
    )
    expect(fixRoute({ kind: 'server_backup' }, 3)).toEqual({ path: '/server-backup' })
  })
})
