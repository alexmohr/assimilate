// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { describe, it, expect } from 'vitest'
import { buildHelperCron, classifyCron, cronToHuman, parseHelperCron } from './cron'
import type { HelperSchedule } from './cron'

describe('cronToHuman', () => {
  it('describes an hourly cadence', () => {
    expect(cronToHuman('0 */1 * * *')).toBe('Every hour')
    expect(cronToHuman('0 */6 * * *')).toBe('Every 6 hours')
  })

  it('describes an hourly cadence at a minute past the hour', () => {
    expect(cronToHuman('30 */6 * * *')).toBe('Every 6 hours at :30')
    expect(cronToHuman('5 * * * *')).toBe('Every hour at :05')
    expect(cronToHuman('* */6 * * *')).toBe('')
  })

  it('describes a daily cadence', () => {
    expect(cronToHuman('30 4 * * *')).toBe('Daily at 04:30')
  })

  it('describes a weekly cadence on one or more weekdays', () => {
    expect(cronToHuman('0 1 * * 2')).toBe('Tue at 01:00')
    expect(cronToHuman('0 1 * * 1,3,5')).toBe('Mon, Wed, Fri at 01:00')
  })

  it('names a weekday range instead of reading only its first day', () => {
    expect(cronToHuman('0 9 * * 1-5')).toBe('Mon–Fri at 09:00')
    expect(cronToHuman('0 9 * * 0,6')).toBe('Sun, Sat at 09:00')
    expect(cronToHuman('0 9 * * 1-3,5')).toBe('Mon–Wed, Fri at 09:00')
    // 7 is Sunday too.
    expect(cronToHuman('0 9 * * 5-7')).toBe('Fri–Sun at 09:00')
  })

  it('shows a weekday part it cannot read as written', () => {
    expect(cronToHuman('0 9 * * 1-9')).toBe('1-9 at 09:00')
    expect(cronToHuman('0 9 * * */2')).toBe('*/2 at 09:00')
    expect(cronToHuman('0 9 * * MON-FRI')).toBe('MON-FRI at 09:00')
  })

  it('falls back to the raw token for an out-of-range weekday number', () => {
    expect(cronToHuman('0 1 * * 9')).toBe('9 at 01:00')
  })

  it('describes a monthly cadence', () => {
    expect(cronToHuman('0 3 15 * *')).toBe('Monthly on day 15 at 03:00')
  })

  it('returns an empty string for a malformed or ambiguous expression', () => {
    expect(cronToHuman('not a cron')).toBe('')
    expect(cronToHuman('0 x * * *')).toBe('')
    // Both day-of-month and day-of-week fixed - no single supported shape.
    expect(cronToHuman('0 3 15 * 2')).toBe('')
  })
})

describe('cronToHuman with a minute or hour that is not one value', () => {
  // `parseInt` reads `0,30` as `0`: these used to be described as running
  // once where they run several times, so they now get no description.
  it.each([
    ['0,30 */6 * * *', 'a list of minutes on an hourly cadence'],
    ['*/15 * * * *', 'a step of minutes'],
    ['0-5 * * * *', 'a range of minutes'],
    ['0 9,17 * * *', 'a list of hours'],
    ['0 9-17 * * 1-5', 'a range of hours'],
    ['0 */2 1 * *', 'a step of hours on a monthly cadence'],
    ['60 * * * *', 'a minute past 59'],
    ['0 24 * * *', 'an hour past 23'],
  ])('%s (%s)', (expr) => {
    expect(classifyCron(expr)).toBeNull()
    expect(cronToHuman(expr)).toBe('')
  })

  it('still reads one fixed minute and hour', () => {
    expect(cronToHuman('30 */6 * * *')).toBe('Every 6 hours at :30')
    expect(classifyCron('59 23 * * *')).toEqual({ kind: 'daily', hourNum: 23, minNum: 59 })
  })
})

describe('classifyCron', () => {
  it('returns null for anything cronToHuman cannot describe', () => {
    expect(classifyCron('not a cron')).toBeNull()
    expect(classifyCron('0 3 15 * 2')).toBeNull()
  })
})

describe('an expression limited to some months', () => {
  it.each(['0 2 * 6 *', '0 */6 * 1-3 *', '0 2 * */2 1', '0 2 1 JAN *'])(
    'gives %s no description, as none would name the months',
    (expr) => {
      expect(classifyCron(expr)).toBeNull()
      expect(cronToHuman(expr)).toBe('')
    },
  )
})

describe('the cron helper', () => {
  /** The values a cron field matches, worked out apart from the code under test. */
  function matches(field: string, min: number, max: number): number[] {
    const values = Array.from({ length: max - min + 1 }, (_, i) => min + i)
    return values.filter((value) =>
      field.split(',').some((part) => {
        const [range = '', step = '1'] = part.split('/')
        const [from = '', to = from] = range === '*' ? [`${min}`, `${max}`] : range.split('-')
        return value >= +from && value <= +to && (value - +from) % +step === 0
      }),
    )
  }

  /** Everything that decides when an expression runs; equal means equivalent. */
  function runsAt(expr: string): unknown {
    const [min = '', hour = '', dom = '', month = '', dow = ''] = expr.trim().split(/\s+/)
    const weekdays = matches(dow, 0, 7).map((day) => day % 7)
    return {
      minutes: matches(min, 0, 59),
      hours: matches(hour, 0, 23),
      days: matches(dom, 1, 31),
      months: matches(month, 1, 12),
      weekdays: [...new Set(weekdays)].sort(),
      // Two restricted day fields match either one, so a `*` is not just "every day".
      anyDay: dom === '*',
      anyWeekday: dow === '*',
    }
  }

  it('rebuilds every expression it reads into an equivalent one', () => {
    const minutes = ['*', '0', '00', '7', '59', '60', '-1', '0,30', '0-5', '*/15', '1.5', '5x']
    const hours = ['*', '0', '02', '23', '24', '9,17', '9-17', '*/1', '*/6', '*/23', '*/0', '*/24']
    const doms = ['*', '0', '1', '31', '32', '1,15', '1-7', '*/2', 'L', '15W', '?']
    const months = ['*', '1', '6', '1,7', '*/2', 'JAN']
    const dows = ['*', '0', '1', '7', '8', '0,7', '5,1', '1,1', '1-5', '1,3-5', '*/2']
    dows.push('MON', '1,MON', '5L', '1#2', '?', '+1', '1,', ',')

    let read = 0
    const wrong: string[] = []
    for (const min of minutes)
      for (const hour of hours)
        for (const dom of doms)
          for (const month of months)
            for (const dow of dows) {
              const expr = ` ${min}  ${hour} ${dom}\t${month} ${dow} `
              const schedule = parseHelperCron(expr)
              if (!schedule) continue
              read += 1
              const rebuilt = buildHelperCron(schedule)
              if (JSON.stringify(runsAt(rebuilt)) !== JSON.stringify(runsAt(expr)))
                wrong.push(`${expr} -> ${rebuilt}`)
            }
    expect(wrong).toEqual([])
    // 4 minutes x 3 hours x (daily, 6 weekday lists, 2 month days), and the
    // 4 whole-hour cadences at 2 spellings of minute 0.
    expect(read).toBe(4 * 3 * 9 + 4 * 2)
  })

  it('reads back everything it builds', () => {
    const schedules: HelperSchedule[] = []
    for (let n = 1; n <= 23; n++) schedules.push({ kind: 'hourly', intervalHours: n })
    for (let hourNum = 0; hourNum <= 23; hourNum++)
      for (let minNum = 0; minNum <= 59; minNum++)
        schedules.push({ kind: 'daily', hourNum, minNum })
    for (let set = 1; set < 128; set++) {
      const days = [1, 2, 3, 4, 5, 6, 0].filter((day) => set & (1 << day))
      schedules.push({ kind: 'weekly', days, hourNum: 2, minNum: 5 })
    }
    for (let monthDay = 1; monthDay <= 31; monthDay++)
      schedules.push({ kind: 'monthly', monthDay, hourNum: 2, minNum: 5 })

    expect(schedules.map((s) => parseHelperCron(buildHelperCron(s)))).toEqual(schedules)
  })

  it.each(['', '   ', '@daily', '0 2 * *', '0 0 2 * * *', '0 2 * * * *'])(
    'does not read %j, which is not five fields',
    (expr) => {
      expect(parseHelperCron(expr)).toBeNull()
    },
  )
})
