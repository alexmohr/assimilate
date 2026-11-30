// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { describe, expect, it } from 'vitest'
import { scheduleCronError, scheduleDisabledLabel } from './scheduleStatus'

describe('scheduleDisabledLabel', () => {
  it('renders an enabled schedule as Enabled regardless of stale failure fields', () => {
    expect(
      scheduleDisabledLabel({
        enabled: true,
        auto_disabled_agent_unreachable: false,
        consecutive_failures: 0,
      }),
    ).toBe('Enabled')
  })

  it('flags a schedule the scheduler disabled for an unreachable agent', () => {
    expect(
      scheduleDisabledLabel({
        enabled: false,
        auto_disabled_agent_unreachable: true,
        consecutive_failures: 3,
      }),
    ).toBe('Auto-disabled · agent unreachable')
  })

  it('flags a schedule the scheduler disabled for a local/config error', () => {
    expect(
      scheduleDisabledLabel({
        enabled: false,
        auto_disabled_agent_unreachable: false,
        consecutive_failures: 3,
      }),
    ).toBe('Auto-disabled · error')
  })

  it('falls back to a plain Disabled label for a human/quota disable', () => {
    expect(
      scheduleDisabledLabel({
        enabled: false,
        auto_disabled_agent_unreachable: false,
        consecutive_failures: 0,
      }),
    ).toBe('Disabled')
  })
})

describe('scheduleCronError', () => {
  it('is null for an expression that parses', () => {
    expect(scheduleCronError({ cron_status: { status: 'valid' } })).toBeNull()
  })

  it('gives the parser reason for one that no longer does', () => {
    expect(
      scheduleCronError({
        cron_status: { status: 'invalid', reason: 'month name in day-of-week' },
      }),
    ).toBe('month name in day-of-week')
  })
})
