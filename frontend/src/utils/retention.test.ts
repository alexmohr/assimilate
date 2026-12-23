// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { describe, expect, it } from 'vitest'
import { keepCount, MAX_KEEP_COUNT, retentionProblem } from './retention'
import { DEFAULT_SCHEDULE_FORM_STATE } from '../types/scheduleForm'

/** What a cleared `v-model.number` field really holds. */
const CLEARED = '' as unknown as number

describe('keepCount', () => {
  it('reads a cleared field as keeping none', () => {
    expect(keepCount(CLEARED)).toBe(0)
    expect(keepCount(7)).toBe(7)
  })
})

describe('retentionProblem', () => {
  it.each([0, 7, MAX_KEEP_COUNT, CLEARED])('accepts %s', (count) => {
    expect(retentionProblem({ ...DEFAULT_SCHEDULE_FORM_STATE, keep_daily: count })).toBeNull()
  })

  it.each([
    ['keep_hourly', 'Hourly'],
    ['keep_daily', 'Daily'],
    ['keep_weekly', 'Weekly'],
    ['keep_monthly', 'Monthly'],
    ['keep_yearly', 'Yearly'],
  ] as const)('names %s when it is out of range', (field, label) => {
    for (const count of [-1, 1.5, MAX_KEEP_COUNT + 1, Number.NaN]) {
      expect(retentionProblem({ ...DEFAULT_SCHEDULE_FORM_STATE, [field]: count })).toBe(
        `a whole number from 0 to 1000000 for ${label}`,
      )
    }
  })
})
