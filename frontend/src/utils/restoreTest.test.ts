// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { describe, expect, it } from 'vitest'
import { makeRestoreTest } from '../test-utils/restoreTest'
import { formatDateShort } from './format'
import { inScope, restoreTestBadge, restoreTestResult } from './restoreTest'

const NEWER = '2026-05-31T10:00:00Z'
const OLDER = '2026-05-03T10:00:00Z'

describe('restoreTestBadge', () => {
  it('shows no badge where nothing is tested', () => {
    expect(restoreTestBadge([])).toBeNull()
  })

  it('dates a badge for several targets by the oldest passed test', () => {
    const badge = restoreTestBadge([
      makeRestoreTest({ verified_at: NEWER }),
      makeRestoreTest({ hostname: 'db-01', verified_at: OLDER }),
    ])
    expect(badge?.tone).toBe('success')
    expect(badge?.label).toBe(`Verified restorable · ${formatDateShort(OLDER)}`)
    expect(badge?.title.split('\n')).toEqual([
      `web-01 in nas-daily: Verified restorable · ${formatDateShort(NEWER)}`,
      `db-01 in nas-daily: Verified restorable · ${formatDateShort(OLDER)}`,
    ])
  })

  it('lets the worst target decide', () => {
    const verified = makeRestoreTest()
    const pending = makeRestoreTest({ state: 'pending', verified_at: null })
    const stale = makeRestoreTest({ state: 'stale' })
    const failed = makeRestoreTest({ state: 'failed' })
    expect(restoreTestBadge([verified, pending])).toMatchObject({
      tone: 'neutral',
      label: 'Restore test pending',
    })
    expect(restoreTestBadge([verified, pending, stale])).toMatchObject({
      tone: 'warning',
      label: 'Restore test overdue',
    })
    expect(restoreTestBadge([verified, pending, stale, failed])).toMatchObject({
      tone: 'danger',
      label: 'Restore test failed',
    })
  })
})

describe('inScope', () => {
  it('matches the schedule, host and repository it names', () => {
    const target = makeRestoreTest()
    expect(inScope(target, {})).toBe(true)
    expect(inScope(target, { scheduleId: 1, hostname: 'web-01', repoId: 5 })).toBe(true)
    expect(inScope(target, { scheduleId: 2 })).toBe(false)
    expect(inScope(target, { hostname: 'web-02' })).toBe(false)
    expect(inScope(target, { repoId: 6 })).toBe(false)
  })
})

describe('restoreTestResult', () => {
  it('says what the latest test found', () => {
    expect(restoreTestResult(makeRestoreTest())).toBe('50 files verified, 1.0 MB')
    expect(restoreTestResult(makeRestoreTest({ last_files: null, last_bytes: null }))).toBe(
      '0 files verified, 0 B',
    )
    const reason = { last_error: 'etc/hosts: size differs' }
    expect(restoreTestResult(makeRestoreTest({ last_status: 'failed', ...reason }))).toBe(
      'etc/hosts: size differs',
    )
    expect(restoreTestResult(makeRestoreTest({ last_status: 'failed' }))).toBe('Failed')
    expect(restoreTestResult(makeRestoreTest({ last_status: 'not_run', ...reason }))).toBe(
      'Could not run: etc/hosts: size differs',
    )
    expect(restoreTestResult(makeRestoreTest({ last_status: 'not_run' }))).toBe(
      'Could not run: no reason given',
    )
    expect(restoreTestResult(makeRestoreTest({ last_status: null }))).toBe('Not tested yet')
  })
})
