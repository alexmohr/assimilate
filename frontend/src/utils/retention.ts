// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import type { ScheduleFormState } from '../types/scheduleForm'

/** The most archives one interval may keep, mirroring `MAX_KEEP_COUNT` on the server. */
export const MAX_KEEP_COUNT = 1_000_000

type RetentionForm = Pick<
  ScheduleFormState,
  'keep_hourly' | 'keep_daily' | 'keep_weekly' | 'keep_monthly' | 'keep_yearly'
>

/**
 * A retention field's count as the server takes it. A cleared number field
 * holds an empty string at runtime, which keeps none of its interval.
 */
export function keepCount(value: number): number {
  return Number(value)
}

/**
 * What a schedule form still needs before its retention can be saved, or
 * null. The server refuses the same range: a negative count is not a number
 * of archives, and borg's `-1` for "no limit" is not taken.
 */
export function retentionProblem(form: RetentionForm): string | null {
  const intervals: [string, number][] = [
    ['Hourly', form.keep_hourly],
    ['Daily', form.keep_daily],
    ['Weekly', form.keep_weekly],
    ['Monthly', form.keep_monthly],
    ['Yearly', form.keep_yearly],
  ]
  const invalid = intervals.find(([, value]) => {
    const count = keepCount(value)
    return !Number.isInteger(count) || count < 0 || count > MAX_KEEP_COUNT
  })
  return invalid ? `a whole number from 0 to ${MAX_KEEP_COUNT} for ${invalid[0]}` : null
}
