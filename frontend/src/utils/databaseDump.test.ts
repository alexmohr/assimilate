// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import type { DumpProgress } from '../types/generated/DumpProgress'
import { describeDump, runningDump } from './databaseDump'

const influx: DumpProgress = {
  source: { runtime: 'docker', namespace: '', name: 'influxdb' },
  database: 'instance',
  phase: 'preparing',
  elapsed_secs: 2160,
  bytes: 0,
}

describe('running database dumps', () => {
  beforeEach(() => {
    vi.useFakeTimers()
    vi.setSystemTime(new Date('2026-12-24T12:00:00Z'))
  })
  afterEach(() => {
    vi.useRealTimers()
  })

  it('names a dump that prepares, with its time moving on between reports', () => {
    const running = runningDump(influx, null)!
    expect(describeDump(running, Date.now())).toBe('influxdb / instance, preparing for 36m 0s')
    expect(describeDump(running, Date.now() + 5_000)).toContain('36m 5s')
  })

  it('never steps back in time while one dump runs', () => {
    const first = runningDump(influx, null)
    vi.advanceTimersByTime(5_900)
    // Its real time is 36m 5.9s, which the agent rounds down.
    const next = runningDump({ ...influx, elapsed_secs: 2165 }, first)!
    vi.advanceTimersByTime(200)
    expect(describeDump(next, Date.now())).toContain('36m 6s')

    const other = runningDump({ ...influx, database: 'other', elapsed_secs: 0 }, next)!
    expect(describeDump(other, Date.now())).toBe('influxdb / other, preparing for 0s')
  })

  it('shows how much a dump has sent', () => {
    const running = runningDump(
      {
        ...influx,
        source: { runtime: 'kubernetes', namespace: 'shop', name: 'orders-db' },
        database: 'orders',
        phase: 'sending',
        elapsed_secs: 60,
        bytes: 2 * 1024 ** 3,
      },
      null,
    )!
    expect(describeDump(running, Date.now())).toBe('shop/orders-db / orders, 2.0 GB in 1m 0s')
  })

  it('counts from zero when the page clock lags behind the report', () => {
    const running = runningDump({ ...influx, elapsed_secs: 0 }, null)!
    expect(describeDump(running, Date.now() - 900)).toContain('preparing for 0s')
  })

  it.each(['finished', 'failed'] as const)('leaves nothing running once it %s', (phase) => {
    expect(runningDump({ ...influx, phase }, null)).toBeNull()
  })
})
