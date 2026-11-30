// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { describe, expect, it } from 'vitest'
import { scheduleRowHealth, type ScheduleRowHealthInput } from './scheduleRowHealth'
import type { ScheduleHealthEntry } from './scheduleHealth'

function entry(overrides: Partial<ScheduleHealthEntry> = {}): ScheduleHealthEntry {
  return {
    repo_id: 20,
    schedule_id: 1,
    hostname: 'web-01',
    target_name: 'server-daily',
    last_status: 'success',
    last_backup_at: '2026-11-04T02:00:00Z',
    last_backup_status: 'success',
    last_success_at: '2026-11-04T02:00:00Z',
    is_overdue: false,
    last_error_message: null,
    cron_expression: '0 2 * * *',
    schedule_enabled: true,
    consecutive_missed_backups: 0,
    missed_backup_threshold: 3,
    ...overrides,
  }
}

function input(overrides: Partial<ScheduleRowHealthInput> = {}): ScheduleRowHealthInput {
  return {
    enabled: true,
    disabledLabel: 'Enabled',
    autoDisabled: false,
    cronError: null,
    running: false,
    entries: [entry()],
    overdueTitle: 'web-01 — last backup: Nov 1',
    offlineAgents: [],
    catchUpPendingCount: 0,
    overlapAgents: [],
    ...overrides,
  }
}

describe('scheduleRowHealth', () => {
  it('reads Healthy for a schedule whose last run passed', () => {
    expect(scheduleRowHealth(input())).toEqual({
      label: 'Healthy',
      tone: 'success',
      title: '',
      problem: false,
    })
  })

  it('reads Not run yet when no target has run', () => {
    expect(scheduleRowHealth(input({ entries: [] })).label).toBe('Not run yet')
    expect(scheduleRowHealth(input({ entries: [entry({ last_status: null })] })).tone).toBe(
      'neutral',
    )
  })

  it('says Running while a run is in flight, whatever else is true', () => {
    const health = scheduleRowHealth(
      input({ running: true, entries: [entry({ is_overdue: true })] }),
    )
    expect(health).toMatchObject({ label: 'Running', tone: 'accent', problem: false })
  })

  it('shows the disabled label, as a problem only when the scheduler disabled it', () => {
    expect(scheduleRowHealth(input({ enabled: false, disabledLabel: 'Disabled' }))).toMatchObject({
      label: 'Disabled',
      tone: 'neutral',
      problem: false,
    })
    expect(
      scheduleRowHealth(
        input({ enabled: false, disabledLabel: 'Auto-disabled · error', autoDisabled: true }),
      ),
    ).toMatchObject({ label: 'Auto-disabled · error', tone: 'danger', problem: true })
  })

  it('combines overdue and missed runs into one warning chip', () => {
    const health = scheduleRowHealth(
      input({ entries: [entry({ is_overdue: true, consecutive_missed_backups: 1 })] }),
    )
    expect(health.label).toBe('Overdue · 1/3 missed')
    expect(health.tone).toBe('warning')
    expect(health.problem).toBe(true)
    expect(health.title).toContain('web-01 — last backup: Nov 1')
    expect(health.title).toContain('1 consecutive missed backup (agent or target unreachable)')
  })

  it('turns danger when a target failed, carrying its error in the title', () => {
    const health = scheduleRowHealth(
      input({
        entries: [
          entry({ is_overdue: true }),
          entry({ hostname: 'db-01', last_status: 'failed', last_error_message: 'Lock timeout' }),
        ],
      }),
    )
    expect(health.label).toBe('Overdue · Failed')
    expect(health.tone).toBe('danger')
    expect(health.title).toContain('Lock timeout')
  })

  it('names a warned run when none failed', () => {
    const health = scheduleRowHealth(
      input({ entries: [entry({ last_status: 'warning', last_error_message: 'file changed' })] }),
    )
    expect(health).toMatchObject({ label: 'Warning', tone: 'warning', title: 'file changed' })
  })

  it('leaves out a missed streak that already reached the threshold', () => {
    const health = scheduleRowHealth(
      input({ entries: [entry({ consecutive_missed_backups: 3, missed_backup_threshold: 3 })] }),
    )
    expect(health.label).toBe('Healthy')
  })

  it('names each agent the schedule overlaps with', () => {
    const health = scheduleRowHealth(input({ overlapAgents: ['db-01', 'media-01'] }))
    expect(health.label).toBe('Overlaps db-01 · Overlaps media-01')
    expect(health.tone).toBe('warning')
    expect(health.title).toContain('same repository as db-01')
  })

  it('flags an offline agent on an otherwise healthy schedule', () => {
    const health = scheduleRowHealth(input({ offlineAgents: ['web-01 (last seen Nov 2, 10:00)'] }))
    expect(health).toMatchObject({
      label: 'Agent offline',
      tone: 'warning',
      title: 'web-01 (last seen Nov 2, 10:00)',
      problem: true,
    })
  })

  it('says a catch-up is pending when nothing is wrong', () => {
    const health = scheduleRowHealth(input({ catchUpPendingCount: 1 }))
    expect(health).toMatchObject({ label: 'Catch-up pending', tone: 'info', problem: false })
    expect(health.title).toContain('One host missed a run')
  })

  it('lets a failure outrank an offline agent, keeping a pending catch-up beside it', () => {
    const health = scheduleRowHealth(
      input({
        entries: [entry({ last_status: 'failed' })],
        offlineAgents: ['web-01'],
        catchUpPendingCount: 2,
      }),
    )
    expect(health.label).toBe('Failed · Catch-up pending')
    expect(health.tone).toBe('danger')
  })

  it('names a pending catch-up rather than the offline agent it is waiting for', () => {
    const health = scheduleRowHealth(input({ offlineAgents: ['web-01'], catchUpPendingCount: 1 }))
    expect(health).toMatchObject({ label: 'Catch-up pending', tone: 'info' })
  })

  it('keeps a pending catch-up on an overlap chip', () => {
    const health = scheduleRowHealth(input({ overlapAgents: ['web-02'], catchUpPendingCount: 1 }))
    expect(health.label).toBe('Overlaps web-02 · Catch-up pending')
    expect(health.title).toContain('One host missed a run')
  })
})

/**
 * `runIssue`: whether the row's chip leads to the output of a failed or
 * warned last run. Kept apart from the label tests so each case says only
 * what decides the link.
 */
describe('scheduleRowHealth runIssue', () => {
  it('marks a failed last run, so the chip leads to its output', () => {
    const health = scheduleRowHealth(input({ entries: [entry({ last_status: 'failed' })] }))
    expect(health).toMatchObject({ label: 'Failed', tone: 'danger', runIssue: 'failed' })
  })

  it('reads any unknown status as a failure', () => {
    const health = scheduleRowHealth(input({ entries: [entry({ last_status: 'exploded' })] }))
    expect(health.runIssue).toBe('failed')
  })

  it('marks a warned last run, keeping the warning tone', () => {
    const health = scheduleRowHealth(input({ entries: [entry({ last_status: 'warning' })] }))
    expect(health).toMatchObject({ label: 'Warning', tone: 'warning', runIssue: 'warning' })
  })

  it('prefers the failure when one target failed and another warned', () => {
    const health = scheduleRowHealth(
      input({
        entries: [
          entry({ last_status: 'warning', last_error_message: 'some files vanished' }),
          entry({ repo_id: 21, last_status: 'failed', last_error_message: 'repo locked' }),
        ],
      }),
    )
    expect(health.runIssue).toBe('failed')
    expect(health.title).toBe('repo locked')
  })

  it('keeps the run issue when other problems share the chip', () => {
    const health = scheduleRowHealth(
      input({
        entries: [entry({ last_status: 'warning', is_overdue: true })],
        overlapAgents: ['db-01'],
        catchUpPendingCount: 1,
      }),
    )
    expect(health.label).toBe('Overdue · Warning · Overlaps db-01 · Catch-up pending')
    expect(health.runIssue).toBe('warning')
  })

  it.each([
    ['a healthy run', input()],
    ['no run yet', input({ entries: [] })],
    ['an overdue run that passed', input({ entries: [entry({ is_overdue: true })] })],
    ['an overlap alone', input({ overlapAgents: ['db-01'] })],
    ['an offline agent', input({ offlineAgents: ['web-01 — last seen 2h ago'] })],
    ['a pending catch-up', input({ catchUpPendingCount: 2 })],
    ['a run still in progress', input({ entries: [entry({ last_status: 'started' })] })],
    ['a skipped run', input({ entries: [entry({ last_status: 'skipped' })] })],
  ])('leaves no run issue for %s', (_name, value) => {
    expect('runIssue' in scheduleRowHealth(value)).toBe(false)
  })

  it('leaves no run issue while it runs or when it is disabled, even after a failure', () => {
    const failed = [entry({ last_status: 'failed' })]
    expect(scheduleRowHealth(input({ running: true, entries: failed })).runIssue).toBeUndefined()
    expect(
      scheduleRowHealth(input({ enabled: false, disabledLabel: 'Disabled', entries: failed }))
        .runIssue,
    ).toBeUndefined()
  })

  it('reads Invalid cron for an expression that no longer parses, even when disabled', () => {
    const cronError = 'invalid cron expression: bare L in day-of-week'
    for (const overrides of [{}, { enabled: false, disabledLabel: 'Disabled' }]) {
      expect(scheduleRowHealth(input({ ...overrides, cronError }))).toEqual({
        label: 'Invalid cron',
        tone: 'danger',
        title: cronError,
        problem: true,
      })
    }
  })
})
