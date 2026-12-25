// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { describe, expect, it } from 'vitest'
import { CHANNEL_TYPES } from './notificationEvents'
import { carriesReports, reportScheduleLabel } from './summaryReport'

describe('summary report', () => {
  it('names when a report is sent', () => {
    const at = { weekday: 'friday', time: '06:30' } as const
    expect(reportScheduleLabel({ frequency: 'off', ...at })).toBe('Off')
    expect(reportScheduleLabel({ frequency: 'daily', ...at })).toBe('Daily at 06:30')
    expect(reportScheduleLabel({ frequency: 'weekly', ...at })).toBe('Weekly on Friday at 06:30')
  })

  it('leaves out the channels whose messages are too short', () => {
    expect(CHANNEL_TYPES.filter((type) => !carriesReports(type))).toEqual(['web_push', 'pushover'])
  })
})
