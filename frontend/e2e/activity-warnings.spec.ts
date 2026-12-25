// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { expect, loginAsAdmin, seededIdByName, test } from './fixtures'
import type { Locator, Page, Route } from '@playwright/test'

function makeWarningReport(): object {
  return {
    id: 9999,
    agent_id: 1,
    repo_id: 1,
    schedule_id: null,
    started_at: new Date(Date.now() - 3600_000).toISOString(),
    finished_at: new Date().toISOString(),
    status: 'warning',
    original_size: 1024,
    compressed_size: 512,
    deduplicated_size: 128,
    files_processed: 150,
    duration_secs: 300,
    error_message:
      'file changed while being read: /var/www/config.php; slow read on /var/log/nginx/access.log',
    warnings: [
      'file changed while being read: /var/www/config.php',
      'slow read on /var/log/nginx/access.log',
    ],
    borg_version: null,
    archive_name: null,
    borg_command: null,
    hostname: 'web-server-01',
    repo_name: null,
    schedule_name: null,
  }
}

function makeHookFailureReport(): object {
  return {
    id: 8888,
    agent_id: 1,
    repo_id: 1,
    schedule_id: null,
    started_at: new Date(Date.now() - 3600_000).toISOString(),
    finished_at: new Date().toISOString(),
    status: 'failed',
    original_size: 0,
    compressed_size: 0,
    deduplicated_size: 0,
    files_processed: 0,
    duration_secs: 12,
    error_message:
      'pre-backup hook command exited with code 1\nstdout:\ncreating LVM snapshot media-snap-1768000000\nstderr:\nlvcreate: Snapshot origin volume /dev/vg0/media not found.',
    warnings: [],
    borg_version: null,
    archive_name: null,
    borg_command: null,
    hostname: 'web-server-01',
    repo_name: null,
    schedule_name: null,
  }
}

function makeFailedActivityRow(): object {
  return {
    id: 8888,
    hostname: 'web-server-01',
    target_name: 'server-daily',
    started_at: new Date(Date.now() - 3600_000).toISOString(),
    finished_at: new Date().toISOString(),
    status: 'failed',
    duration_secs: 12,
    schedule_id: null,
    schedule_name: null,
    run_id: null,
    acknowledged: false,
  }
}

function makeActivityRow(acknowledged = false): object {
  return {
    id: 9999,
    hostname: 'web-server-01',
    target_name: 'server-daily',
    started_at: new Date(Date.now() - 3600_000).toISOString(),
    finished_at: new Date().toISOString(),
    status: 'warning',
    duration_secs: 300,
    schedule_id: null,
    schedule_name: null,
    run_id: null,
    acknowledged,
  }
}

function makeSyncFailedEvent(acknowledged = false): object {
  return {
    id: 4242,
    created_at: new Date().toISOString(),
    event_type: 'repo_sync_failed',
    severity: 'failed',
    acknowledgeable: true,
    acknowledged,
    hostname: 'web-server-01',
    message: 'Repository sync failed: connection refused',
  }
}

function json(route: Route, payload: unknown): Promise<void> {
  return route.fulfill({
    status: 200,
    contentType: 'application/json',
    body: JSON.stringify(payload),
  })
}

/**
 * Stubs everything the Activity Log loads on mount. `activity` and
 * `systemEvents` receive the `acknowledged` filter the view asked for, so a
 * test can mirror the server's own "hidden unless you ask" behavior.
 */
async function stubActivityLog(
  page: Page,
  handlers: {
    activity?: (acknowledged: string | null) => unknown
    systemEvents?: (acknowledged: string | null) => unknown
    reports?: () => unknown
    outstanding?: () => { backup_reports: number; system_events: number }
  } = {},
): Promise<void> {
  const {
    activity = () => [],
    systemEvents = () => [],
    reports,
    outstanding = () => ({ backup_reports: 0, system_events: 0 }),
  } = handlers
  const filterOf = (route: Route): string | null =>
    new URL(route.request().url()).searchParams.get('acknowledged')

  await page.route('**/api/agents', (route) => json(route, []))
  await page.route('**/api/schedules', (route) => json(route, []))
  await page.route('**/api/stats/activity?**', (route) => json(route, activity(filterOf(route))))
  await page.route('**/api/stats/activity/outstanding', (route) => json(route, outstanding()))
  await page.route('**/api/stats/system-events**', (route) =>
    json(route, systemEvents(filterOf(route))),
  )
  if (reports) {
    await page.route('**/api/agents/web-server-01/reports**', (route) => json(route, reports()))
  }
}

/** The Acknowledged filter is the only select offering "Only acknowledged". */
function acknowledgedFilter(page: Page): Locator {
  return page
    .locator('select.select-input')
    .filter({ has: page.locator('option', { hasText: 'Only acknowledged' }) })
}

/** Backup rows of the log whose dot says they warned; the row names no status in words. */
function warningRows(page: Page): Locator {
  return page
    .locator('.log-row:not(.run-card-system)')
    .filter({ has: page.locator('.log-row-dot.status-dot--warning') })
}

function failedRows(page: Page): Locator {
  return page
    .locator('.log-row:not(.run-card-system)')
    .filter({ has: page.locator('.log-row-dot.status-dot--danger') })
}

/** Opens a log row, unless it is open: its actions (Acknowledge) and output are inside. */
async function openRow(row: Locator): Promise<void> {
  const summary = row.locator('.log-row-summary')
  if ((await summary.getAttribute('aria-expanded')) !== 'true') await summary.click()
  await expect(summary).toHaveAttribute('aria-expanded', 'true')
}

test('expands warning report row and shows warning messages', async ({ page }: { page: Page }) => {
  await loginAsAdmin(page)
  await stubActivityLog(page, {
    activity: () => [makeActivityRow()],
    reports: () => ({ reports: [makeWarningReport()], total: 1 }),
  })

  await page.goto('/activity')
  await page.waitForTimeout(1000)

  const warningRow = warningRows(page)
  await expect(warningRow.first()).toBeVisible({ timeout: 10_000 })

  await openRow(warningRow.first())

  const warningText = page.locator('.warning-pre')
  await expect(warningText).toBeVisible({ timeout: 10_000 })
  await expect(warningText).toContainText('file changed while being read')
  await expect(warningText).toContainText('slow read on /var/log/nginx/access.log')

  // A warning-only report must not also render a duplicate Error box.
  await expect(page.locator('.error-pre')).toHaveCount(0)
})

test('a run whose prune lost the SSH relay reads as a warning that names the relay', async ({
  page,
}: {
  page: Page
}) => {
  // The server restarted as borg prune logged in, after borg create had
  // written the archive: the run warns instead of failing, and says why in
  // terms of the relay rather than ssh's "Permission denied (publickey)".
  const relayLost =
    "borg prune could not log in to the repository host: the agent's connection to the server " +
    'dropped, taking the SSH relay that lends it the login key with it (tried 4 time(s)). The ' +
    'archive was written; old archives were not pruned; the next run does it.'
  await loginAsAdmin(page)
  await stubActivityLog(page, {
    activity: () => [makeActivityRow()],
    reports: () => ({
      reports: [{ ...makeWarningReport(), error_message: relayLost, warnings: [relayLost] }],
      total: 1,
    }),
  })

  await page.goto('/activity')

  const warningRow = warningRows(page)
  await expect(warningRow.first()).toBeVisible({ timeout: 10_000 })
  await expect(failedRows(page)).toHaveCount(0)

  await openRow(warningRow.first())

  const warningText = page.locator('.warning-pre')
  await expect(warningText).toBeVisible({ timeout: 10_000 })
  await expect(warningText).toContainText('SSH relay')
  await expect(warningText).toContainText('The archive was written')
  await expect(warningText).not.toContainText('Permission denied')
  await expect(page.locator('.error-pre')).toHaveCount(0)
})

test('a run whose canary check failed reads as a warning that says why', async ({
  page,
}: {
  page: Page
}) => {
  const canary =
    "canary check of archive 'web-server-01-2026-09-17' failed, it may not restore: " +
    'borg extract canary exited with code 2'
  await loginAsAdmin(page)
  await stubActivityLog(page, {
    activity: () => [makeActivityRow()],
    reports: () => ({
      reports: [
        {
          ...makeWarningReport(),
          error_message: canary,
          warnings: [canary],
          canary_passed: false,
        },
      ],
      total: 1,
    }),
  })

  await page.goto('/activity')

  const warningRow = warningRows(page)
  await expect(warningRow.first()).toBeVisible({ timeout: 10_000 })
  await openRow(warningRow.first())

  await expect(page.locator('.warning-pre')).toContainText(canary)
  const check = page.locator('dt', { hasText: 'Canary check' })
  await expect(check.locator('xpath=following-sibling::dd[1]')).toHaveText('Failed')
})

test('expands failed report row and shows the hook command stdout and stderr', async ({
  page,
}: {
  page: Page
}) => {
  await loginAsAdmin(page)
  await stubActivityLog(page, {
    activity: () => [makeFailedActivityRow()],
    reports: () => ({ reports: [makeHookFailureReport()], total: 1 }),
  })

  await page.goto('/activity')
  await page.waitForTimeout(1000)

  const failedRow = failedRows(page)
  await expect(failedRow.first()).toBeVisible({ timeout: 10_000 })

  await openRow(failedRow.first())

  const errorText = page.locator('.error-pre')
  await expect(errorText).toBeVisible({ timeout: 10_000 })
  await expect(errorText).toContainText('pre-backup hook command exited with code 1')
  await expect(errorText).toContainText('stdout:')
  await expect(errorText).toContainText('creating LVM snapshot media-snap-1768000000')
  await expect(errorText).toContainText('stderr:')
  await expect(errorText).toContainText(
    'lvcreate: Snapshot origin volume /dev/vg0/media not found.',
  )
})

test('leads from a failed command to the schedule that defines it', async ({
  page,
}: {
  page: Page
}) => {
  await loginAsAdmin(page)

  // media-store-01 has commands of its own, but this schedule has its own
  // files, so only the schedule's commands run.
  const name = 'Catch-up on an offline repository demo'
  const scheduleId = await seededIdByName(page, '/api/schedules', name)
  await stubActivityLog(page, {
    activity: () => [makeFailedActivityRow()],
    reports: () => ({
      reports: [
        {
          ...makeHookFailureReport(),
          schedule_id: scheduleId,
          failed_command_source: 'schedule',
          error_message:
            'pre-backup command 1 of 1 failed: command not found (exit code 127)\n' +
            `Defined in: schedule "${name}" (own files). ` +
            'The commands set on host media-store-01 are not used.',
        },
      ],
      total: 1,
    }),
  })
  await page.goto('/activity')
  await openRow(failedRows(page).first())

  await expect(page.locator('.error-pre')).toContainText(
    'Defined in: schedule "Catch-up on an offline repository demo" (own files)',
  )
  await page.getByRole('link', { name: 'Edit command' }).click()
  await expect(page).toHaveURL(
    new RegExp(`/schedules/${scheduleId}\\?tab=settings&section=sources`),
  )
  await expect(page.getByText('echo Preparing the media snapshot')).toBeVisible()
})

test('acknowledges a warning row, hides it, and can undo it via the filter', async ({
  page,
}: {
  page: Page
}) => {
  await loginAsAdmin(page)

  // The server hides acknowledged entries unless the caller asks for them, so
  // the stub has to honour the filter for the round trip to mean anything.
  let acknowledged = false
  await stubActivityLog(page, {
    activity: (filter) =>
      filter === 'unacknowledged' && acknowledged ? [] : [makeActivityRow(acknowledged)],
  })
  let ackRequests = 0
  await page.route('**/api/stats/activity/9999/acknowledge', async (route) => {
    ackRequests += 1
    acknowledged = route.request().method() === 'POST'
    await route.fulfill({ status: 204, body: '' })
  })

  await page.goto('/activity')
  await page.waitForTimeout(1000)

  const warningRow = warningRows(page)
  await expect(warningRow.first()).toBeVisible({ timeout: 10_000 })

  await openRow(warningRow.first())
  await warningRow.first().getByRole('button', { name: 'Acknowledge', exact: true }).click()
  await expect(warningRow).toHaveCount(0, { timeout: 10_000 })

  await acknowledgedFilter(page).selectOption('all')
  await expect(warningRow.first()).toBeVisible({ timeout: 10_000 })
  await expect(warningRow.first().getByText('Acknowledged', { exact: true })).toBeVisible()

  await openRow(warningRow.first())
  await warningRow.first().getByRole('button', { name: 'Unacknowledge' }).click()
  await expect(warningRow.first().getByText('Acknowledged', { exact: true })).not.toBeVisible({
    timeout: 10_000,
  })
  await openRow(warningRow.first())
  await expect(
    warningRow.first().getByRole('button', { name: 'Acknowledge', exact: true }),
  ).toBeVisible()
  expect(ackRequests).toBe(2)
})

test('acknowledges a failed periodic sync and clears it from the feed', async ({
  page,
}: {
  page: Page
}) => {
  await loginAsAdmin(page)

  let acknowledged = false
  await stubActivityLog(page, {
    systemEvents: (filter) =>
      filter === 'unacknowledged' && acknowledged ? [] : [makeSyncFailedEvent(acknowledged)],
  })
  await page.route('**/api/stats/system-events/4242/acknowledge', async (route) => {
    acknowledged = route.request().method() === 'POST'
    await route.fulfill({ status: 204, body: '' })
  })

  await page.goto('/activity')
  await page.waitForTimeout(1000)

  const syncEvent = page.locator('.run-card-system').filter({ hasText: 'Repository sync failed' })
  await expect(syncEvent.first()).toBeVisible({ timeout: 10_000 })

  await openRow(syncEvent.first())
  await syncEvent.first().getByRole('button', { name: 'Acknowledge', exact: true }).click()
  await expect(syncEvent).toHaveCount(0, { timeout: 10_000 })
})

test('acknowledges everything outstanding in one click', async ({ page }: { page: Page }) => {
  await loginAsAdmin(page)

  let acknowledgedAll = false
  await stubActivityLog(page, {
    activity: () => (acknowledgedAll ? [] : [makeActivityRow()]),
    // The button is driven by this unfiltered count, not by the rows.
    outstanding: () => ({ backup_reports: acknowledgedAll ? 0 : 1, system_events: 0 }),
  })
  await page.route('**/api/stats/activity/acknowledge-all', async (route) => {
    acknowledgedAll = true
    await json(route, { backup_reports: 1, system_events: 0 })
  })

  await page.goto('/activity')
  await page.waitForTimeout(1000)

  const warningRow = warningRows(page)
  await expect(warningRow.first()).toBeVisible({ timeout: 10_000 })

  await page.getByRole('button', { name: 'Acknowledge all' }).click()
  await expect(warningRow).toHaveCount(0, { timeout: 10_000 })
  await expect(page.getByRole('button', { name: 'Acknowledge all' })).toHaveCount(0)
})
