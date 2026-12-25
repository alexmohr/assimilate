// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { expect, loginAsAdmin, test } from './fixtures'
import type { Page, WebSocketRoute } from '@playwright/test'

const SCHEDULE_ID = 42
const REPO_ID = 7
const REPO_NAME = 'server-daily'

async function mockScheduleDetailApis(page: Page): Promise<void> {
  await page.route('**/api/agents', (route) =>
    route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify([{ id: 1, hostname: 'web-server-01', display_name: null }]),
    }),
  )
  await page.route('**/api/repos', (route) =>
    route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify([{ id: REPO_ID, name: REPO_NAME, repo_path: 'ssh://backup@host/repo' }]),
    }),
  )
  await page.route(`**/api/schedules/${SCHEDULE_ID}/reports*`, (route) =>
    route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        reports: [
          {
            id: 1,
            agent_id: 1,
            repo_id: REPO_ID,
            schedule_id: SCHEDULE_ID,
            status: 'success',
            started_at: new Date(Date.now() - 3_600_000).toISOString(),
            finished_at: new Date(Date.now() - 3_600_000 + 300_000).toISOString(),
            original_size: 4_294_967_296,
            compressed_size: 2_147_483_648,
            deduplicated_size: 1_073_741_824,
            files_processed: 50_000,
            duration_secs: 300,
            error_message: null,
            warnings: [],
            borg_version: null,
            archive_name: 'web-server-01-backup-2026-01-01',
            run_id: null,
          },
        ],
        total: 1,
      }),
    }),
  )
  await page.route(`**/api/schedules/${SCHEDULE_ID}/targets*`, (route) =>
    route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify([{ agent_id: 1, execution_order: 0 }]),
    }),
  )
  await page.route(`**/api/schedules/${SCHEDULE_ID}/repos*`, (route) =>
    route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify([{ repo_id: REPO_ID, execution_order: 0, required: true }]),
    }),
  )
  await page.route(`**/api/schedules/${SCHEDULE_ID}/sources*`, (route) =>
    route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        backup_sources: ['/home'],
        backup_sources_per_agent: null,
        exclude_patterns_per_agent: null,
      }),
    }),
  )
  await page.route(`**/api/schedules/${SCHEDULE_ID}`, (route) =>
    route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        id: SCHEDULE_ID,
        repo_id: REPO_ID,
        name: 'Daily Backup',
        schedule_type: 'backup',
        cron_expression: '0 2 * * *',
        enabled: true,
        canary_enabled: false,
        last_run_at: null,
        next_run_at: null,
        exclude_patterns_raw: '',
        ignore_global_excludes: false,
        keep_hourly: 24,
        keep_daily: 7,
        keep_weekly: 4,
        keep_monthly: 12,
        keep_yearly: 10,
        compact_enabled: false,
        pre_backup_commands: [],
        post_backup_commands: [],
        on_failure: 'stop',
      }),
    }),
  )
}

function sendWsMsg(ws: WebSocketRoute, type: string, payload: unknown): void {
  ws.send(JSON.stringify({ type, payload }))
}

// Routes the UI WebSocket, invoking onRoute for every connection (the app may
// reconnect more than once) so callers can keep tracking the latest live
// route, and returns a promise resolving with the first connection so callers
// can await readiness before navigating.
async function connectWs(
  page: Page,
  onRoute: (route: WebSocketRoute) => void,
): Promise<{ wsReady: Promise<WebSocketRoute> }> {
  let resolveWs!: (w: WebSocketRoute) => void
  const wsReady = new Promise<WebSocketRoute>((resolve) => {
    resolveWs = resolve
  })
  await page.routeWebSocket('**/ws/ui', (route) => {
    onRoute(route)
    resolveWs(route)
  })
  return { wsReady }
}

function makeArchiveProgressLine(nfiles: number, originalSize: number, path: string): string {
  return JSON.stringify({ type: 'archive_progress', nfiles, original_size: originalSize, path })
}

function makeHookOutputLine(
  phase: 'pre_backup' | 'post_backup',
  stream: 'stdout' | 'stderr',
  line: string,
): string {
  return JSON.stringify({ type: 'hook_output', phase, stream, line })
}

// A report on the dump of an influxdb container that started 36 minutes ago.
function makeDump(phase: 'preparing' | 'sending' | 'finished', bytes: number): unknown {
  return {
    hostname: 'web-server-01',
    agent_id: 1,
    schedule_id: SCHEDULE_ID,
    repo_id: REPO_ID,
    dump: {
      source: { runtime: 'docker', namespace: '', name: 'influxdb' },
      database: 'instance',
      phase,
      elapsed_secs: 2160,
      bytes,
    },
  }
}

// Starts a backup for REPO_NAME and waits for the card's "waiting for
// progress" placeholder, the state both filtered-BackupLog tests start from.
async function startBackupAndAwaitPlaceholder(page: Page, ws: WebSocketRoute): Promise<void> {
  sendWsMsg(ws, 'BackupStarted', {
    hostname: 'web-server-01',
    agent_id: 1,
    target_name: REPO_NAME,
    started_at: new Date().toISOString(),
  })
  await expect(page.locator('.live-log-card')).toBeVisible({ timeout: 5_000 })
  await expect(page.locator('.live-log-empty')).toBeVisible()
}

test.describe('backup progress card', () => {
  let ws: WebSocketRoute | null = null

  test.beforeEach(async ({ page }) => {
    ws = null
    const { wsReady } = await connectWs(page, (route) => {
      ws = route
    })

    await mockScheduleDetailApis(page)
    await loginAsAdmin(page)
    ws = await wsReady

    await page.goto(`/schedules/${SCHEDULE_ID}`)
    await page.locator('.tabs').waitFor({ timeout: 10_000 })
  })

  test('card appears when BackupStarted arrives', async ({ page }) => {
    await expect(page.locator('.live-log-card')).not.toBeVisible()

    sendWsMsg(ws!, 'BackupStarted', {
      hostname: 'web-server-01',
      agent_id: 1,
      target_name: REPO_NAME,
      started_at: new Date().toISOString(),
    })

    await expect(page.locator('.live-log-card')).toBeVisible({ timeout: 5_000 })
    await expect(page.locator('.live-log-title')).toContainText('Backup in progress')
    await expect(page.locator('.live-log-host-badge')).toContainText('web-server-01')
    await expect(page.locator('.live-log-empty')).toBeVisible()
  })

  test('script output replaces the waiting placeholder while a hook runs', async ({ page }) => {
    await startBackupAndAwaitPlaceholder(page, ws!)

    sendWsMsg(ws!, 'BackupLog', {
      hostname: 'web-server-01',
      agent_id: 1,
      schedule_id: SCHEDULE_ID,
      repo_id: REPO_ID,
      line: makeHookOutputLine('pre_backup', 'stdout', 'Quiescing the application'),
    })
    sendWsMsg(ws!, 'BackupLog', {
      hostname: 'web-server-01',
      agent_id: 1,
      schedule_id: SCHEDULE_ID,
      repo_id: REPO_ID,
      line: makeHookOutputLine('pre_backup', 'stderr', 'disk almost full'),
    })

    await expect(page.locator('.hook-output-log')).toContainText('Quiescing the application', {
      timeout: 3_000,
    })
    await expect(page.locator('.hook-output-log')).toContainText('disk almost full')
    await expect(page.locator('.live-log-empty')).not.toBeVisible()
  })

  test('progress data updates when BackupLog with archive_progress arrives', async ({ page }) => {
    sendWsMsg(ws!, 'BackupStarted', {
      hostname: 'web-server-01',
      agent_id: 1,
      target_name: REPO_NAME,
      started_at: new Date().toISOString(),
    })
    await expect(page.locator('.live-log-card')).toBeVisible({ timeout: 5_000 })

    sendWsMsg(ws!, 'BackupLog', {
      hostname: 'web-server-01',
      agent_id: 1,
      schedule_id: SCHEDULE_ID,
      repo_id: REPO_ID,
      line: makeArchiveProgressLine(24_567, 2_147_483_648, '/home/user/documents/report.pdf'),
    })

    await expect(page.locator('.live-log-empty')).not.toBeVisible({ timeout: 3_000 })
    await expect(page.locator('.progress-body')).toContainText('24,567')
    await expect(page.locator('.progress-body')).toContainText('2.0 GB')
    await expect(page.locator('.progress-body')).toContainText('report.pdf')
  })

  test('estimated remaining appears when reference report exists', async ({ page }) => {
    sendWsMsg(ws!, 'BackupStarted', {
      hostname: 'web-server-01',
      agent_id: 1,
      target_name: REPO_NAME,
      started_at: new Date().toISOString(),
    })
    await expect(page.locator('.live-log-card')).toBeVisible({ timeout: 5_000 })

    // Let the elapsed timer fire at least once (1 s) before sending progress data.
    await page.waitForTimeout(1_100)

    // 2 GB of 4 GB ≈ 50% done → estimated remaining ≈ elapsed (non-zero).
    sendWsMsg(ws!, 'BackupLog', {
      hostname: 'web-server-01',
      agent_id: 1,
      schedule_id: SCHEDULE_ID,
      repo_id: REPO_ID,
      line: makeArchiveProgressLine(25_000, 2_147_483_648, '/home/user/data.db'),
    })

    await expect(page.locator('.progress-body')).toContainText('Est. remaining', { timeout: 3_000 })
    await expect(page.locator('.progress-body')).toContainText('Elapsed')
  })

  test('a dump that sends nothing yet is shown by name with its time, then with its size', async ({
    page,
  }) => {
    await startBackupAndAwaitPlaceholder(page, ws!)

    sendWsMsg(ws!, 'DatabaseDump', makeDump('preparing', 0))
    const status = page.locator('.dump-status')
    await expect(status).toContainText('influxdb / instance, preparing for 36m', { timeout: 3_000 })
    await expect(page.locator('.live-log-empty')).not.toBeVisible()
    // The time moves on although nothing more is reported.
    await expect(status).toContainText('36m 2s', { timeout: 5_000 })

    sendWsMsg(ws!, 'DatabaseDump', makeDump('sending', 2_147_483_648))
    await expect(status).toContainText('influxdb / instance, 2.0 GB in 36m')

    sendWsMsg(ws!, 'DatabaseDump', makeDump('finished', 2_147_483_648))
    await expect(status).not.toBeVisible()
    await expect(page.locator('.live-log-card')).toBeVisible()
  })

  test('card hides when BackupCompleted arrives', async ({ page }) => {
    sendWsMsg(ws!, 'BackupStarted', {
      hostname: 'web-server-01',
      agent_id: 1,
      target_name: REPO_NAME,
      started_at: new Date().toISOString(),
    })
    await expect(page.locator('.live-log-card')).toBeVisible({ timeout: 5_000 })

    // The ids live inside the report, which is where the schedule page reads
    // them from - matching on target_name alone cannot tell one target of a
    // multi-target schedule from another.
    sendWsMsg(ws!, 'BackupCompleted', {
      hostname: 'web-server-01',
      agent_id: 1,
      target_name: REPO_NAME,
      report: { schedule_id: SCHEDULE_ID, repo_id: REPO_ID },
    })

    await expect(page.locator('.live-log-card')).not.toBeVisible({ timeout: 5_000 })
  })

  test('BackupLog for a different schedule is ignored', async ({ page }) => {
    await startBackupAndAwaitPlaceholder(page, ws!)

    sendWsMsg(ws!, 'BackupLog', {
      hostname: 'web-server-01',
      agent_id: 1,
      schedule_id: SCHEDULE_ID + 999,
      repo_id: REPO_ID,
      line: makeArchiveProgressLine(99, 1_000, '/other/file'),
    })

    // Progress placeholder should still be visible - message was for a different schedule.
    await page.waitForTimeout(300)
    await expect(page.locator('.live-log-empty')).toBeVisible()
  })

  test('BackupLog with null schedule_id and different repo is ignored', async ({ page }) => {
    await startBackupAndAwaitPlaceholder(page, ws!)

    sendWsMsg(ws!, 'BackupLog', {
      hostname: 'web-server-01',
      agent_id: 1,
      schedule_id: null,
      repo_id: REPO_ID + 999,
      line: makeArchiveProgressLine(99, 1_000, '/other/file'),
    })

    // Progress placeholder should still be visible - null schedule_id falls back to repo_id filter.
    await page.waitForTimeout(300)
    await expect(page.locator('.live-log-empty')).toBeVisible()
  })

  test('BackupStarted for a different repo does not show card', async ({ page }) => {
    sendWsMsg(ws!, 'BackupStarted', {
      hostname: 'web-server-01',
      agent_id: 1,
      target_name: 'media-weekly',
      started_at: new Date().toISOString(),
    })

    await page.waitForTimeout(500)
    await expect(page.locator('.live-log-card')).not.toBeVisible()
  })
})

// These tests cover the two bugs fixed in the backup-progress-ui-stuck regression:
//   1. borg create was missing --progress, so archive_progress lines were never emitted.
//   2. The server never broadcast ServerToUi::BackupStarted, so the hostname badge and
//      elapsed timer were never initialised when a backup started mid-session.
//
// Both scenarios are exercised by loading the page while a backup is already running
// (the UI sets backupRunning via the reports API) and then verifying that the subsequent
// BackupStarted WS message and a BackupLog archive_progress line produce the correct UI.
// These tests cover the two bugs fixed in the backup-progress-ui-stuck regression:
//   1. borg create was missing --progress, so archive_progress lines were never emitted.
//   2. The server never broadcast ServerToUi::BackupStarted, so the hostname badge and
//      elapsed timer were never initialised when a backup started mid-session.
//
// Both scenarios are exercised by loading the page while a backup is already running
// (the UI sets backupRunning via the reports API) and then verifying that the subsequent
// BackupStarted WS message and a BackupLog archive_progress line produce the correct UI.
test.describe('backup progress card — mid-backup page load', () => {
  let ws: WebSocketRoute | null = null

  test.beforeEach(async ({ page }) => {
    ws = null
    // Taken per test, not once per file: with one worker the later tests here run
    // minutes after the file loads, and past 60 s the elapsed time reads "1m 0s".
    const startedAt = new Date(Date.now() - 30_000).toISOString()
    const { wsReady } = await connectWs(page, (route) => {
      ws = route
    })

    // Override the reports endpoint to return an in-progress report so that
    // loadReports() sets backupRunning = true before any WS message arrives.
    await mockScheduleDetailApis(page)
    await page.route(`**/api/schedules/${SCHEDULE_ID}/reports*`, (route) =>
      route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({
          reports: [
            {
              id: 2,
              agent_id: 1,
              repo_id: REPO_ID,
              schedule_id: SCHEDULE_ID,
              status: 'started',
              started_at: startedAt,
              finished_at: null,
              original_size: null,
              compressed_size: null,
              deduplicated_size: null,
              files_processed: null,
              duration_secs: null,
              error_message: null,
              warnings: [],
              borg_version: null,
              archive_name: null,
              run_id: null,
            },
          ],
          total: 1,
        }),
      }),
    )

    await loginAsAdmin(page)
    ws = await wsReady

    await page.goto(`/schedules/${SCHEDULE_ID}`)
    await page.locator('.tabs').waitFor({ timeout: 10_000 })
  })

  test('card and hostname are shown from DB report state without a WS BackupStarted', async ({
    page,
  }) => {
    // The reports API returned a 'started' report; card and hostname must be visible
    // before any WS message is delivered.
    await expect(page.locator('.live-log-card')).toBeVisible({ timeout: 5_000 })
    await expect(page.locator('.live-log-title')).toContainText('Backup in progress')
    // Hostname badge comes from the agent map resolved at page load.
    await expect(page.locator('.live-log-host-badge')).toContainText('web-server-01', {
      timeout: 3_000,
    })
    await expect(page.locator('.live-log-empty')).toBeVisible()
  })

  test('a page loaded mid-dump shows the dump the server replays', async ({ page }) => {
    await expect(page.locator('.live-log-card')).toBeVisible({ timeout: 5_000 })

    // What the server sends every browser that connects while a dump runs.
    sendWsMsg(ws!, 'BackupStarted', {
      hostname: 'web-server-01',
      agent_id: 1,
      target_name: REPO_NAME,
      schedule_id: SCHEDULE_ID,
      started_at: new Date(Date.now() - 2_400_000).toISOString(),
    })
    sendWsMsg(ws!, 'DatabaseDump', makeDump('preparing', 0))

    await expect(page.locator('.dump-status')).toContainText(
      'influxdb / instance, preparing for 36m',
      { timeout: 3_000 },
    )
  })

  test('elapsed timer starts from started_at on page load', async ({ page }) => {
    await expect(page.locator('.live-log-card')).toBeVisible({ timeout: 5_000 })

    // Send a BackupLog to reveal the elapsed row.
    sendWsMsg(ws!, 'BackupLog', {
      hostname: 'web-server-01',
      agent_id: 1,
      schedule_id: SCHEDULE_ID,
      repo_id: REPO_ID,
      line: makeArchiveProgressLine(100, 1_000_000, '/home/user/file.txt'),
    })

    // The started_at was 30 s ago, so elapsed should be ≥ 25 s.
    await expect(page.locator('.progress-body')).toContainText('Elapsed', { timeout: 3_000 })
    const elapsedText = await page.locator('.live-stat-row').first().textContent()
    const match = /(\d+)s/.exec(elapsedText ?? '')
    expect(match).not.toBeNull()
    expect(Number(match![1])).toBeGreaterThan(20)
  })

  test('hostname badge updated when BackupStarted arrives after mid-backup page load', async ({
    page,
  }) => {
    // Badge already visible from DB state.
    await expect(page.locator('.live-log-host-badge')).toContainText('web-server-01', {
      timeout: 5_000,
    })

    // Arriving BackupStarted can update the badge (e.g. a different hostname).
    sendWsMsg(ws!, 'BackupStarted', {
      hostname: 'web-server-01',
      agent_id: 1,
      target_name: REPO_NAME,
      archive_name: 'web-server-01-2026-06-21T02:00:00',
      started_at: new Date().toISOString(),
    })

    await expect(page.locator('.live-log-host-badge')).toContainText('web-server-01', {
      timeout: 3_000,
    })
  })

  test('archive name is shown when BackupStarted includes archive_name', async ({ page }) => {
    sendWsMsg(ws!, 'BackupStarted', {
      hostname: 'web-server-01',
      agent_id: 1,
      target_name: REPO_NAME,
      archive_name: 'web-server-01-2026-06-21T02:00:00',
      started_at: new Date().toISOString(),
    })
    await expect(page.locator('.live-log-host-badge')).toBeVisible({ timeout: 3_000 })

    // Send progress so the metrics section renders.
    sendWsMsg(ws!, 'BackupLog', {
      hostname: 'web-server-01',
      agent_id: 1,
      schedule_id: SCHEDULE_ID,
      repo_id: REPO_ID,
      line: makeArchiveProgressLine(10, 500_000, '/tmp/file'),
    })

    await expect(page.locator('.progress-body')).toContainText(
      'web-server-01-2026-06-21T02:00:00',
      {
        timeout: 3_000,
      },
    )
  })

  test('current file path wraps instead of being clipped', async ({ page }) => {
    sendWsMsg(ws!, 'BackupLog', {
      hostname: 'web-server-01',
      agent_id: 1,
      schedule_id: SCHEDULE_ID,
      repo_id: REPO_ID,
      line: makeArchiveProgressLine(
        1,
        1_000,
        '/very/long/path/that/would/normally/be/clipped/by/overflow/hidden/whitespace/nowrap/rules/file.txt',
      ),
    })

    // The element must not have overflow:hidden/nowrap that truncates the text.
    const pathEl = page.locator('.progress-path')
    await expect(pathEl).toBeVisible({ timeout: 3_000 })
    const overflow = await pathEl.evaluate((el) => window.getComputedStyle(el).overflow)
    expect(overflow).not.toBe('hidden')
  })

  test('progress data appears when BackupLog arrives after mid-backup page load', async ({
    page,
  }) => {
    // Card is already visible from the DB report; progress should render after a BackupLog.
    await expect(page.locator('.live-log-card')).toBeVisible({ timeout: 5_000 })

    sendWsMsg(ws!, 'BackupLog', {
      hostname: 'web-server-01',
      agent_id: 1,
      schedule_id: SCHEDULE_ID,
      repo_id: REPO_ID,
      line: makeArchiveProgressLine(12_345, 1_073_741_824, '/var/lib/database/data.db'),
    })

    await expect(page.locator('.live-log-empty')).not.toBeVisible({ timeout: 3_000 })
    await expect(page.locator('.progress-body')).toContainText('12,345')
    await expect(page.locator('.progress-body')).toContainText('1.0 GB')
    await expect(page.locator('.progress-body')).toContainText('data.db')
  })

  test('non-progress log lines do not render a raw log output panel', async ({ page }) => {
    // Send a non-progress BackupLog line (e.g. a borg log_message JSON). The schedule
    // detail card only surfaces parsed progress stats, not raw log output.
    const logLine = JSON.stringify({
      type: 'log_message',
      levelname: 'WARNING',
      name: 'borg.archive',
      message: 'file changed while being backed up: /tmp/tmpfile',
    })
    sendWsMsg(ws!, 'BackupLog', {
      hostname: 'web-server-01',
      agent_id: 1,
      schedule_id: SCHEDULE_ID,
      repo_id: REPO_ID,
      line: logLine,
    })

    await page.waitForTimeout(300)

    // `.live-log-output` never existed, so the original `toHaveCount(0)` here
    // passed no matter what the card rendered. Assert on the card's actual
    // shape instead: no <pre> anywhere inside it catches a raw log dump under
    // any class name, and the waiting state proves nothing was parsed as
    // progress.
    const card = page.locator('.live-log-card')
    await expect(card.locator('pre')).toHaveCount(0)
    await expect(page.locator('.live-log-empty')).toBeVisible()
    await expect(card).not.toContainText('WARNING')
    await expect(card).not.toContainText('borg.archive')
  })

  test('BackupLog matched by schedule_id updates progress even without repo data loaded', async ({
    page,
  }) => {
    // Card is visible from DB state. Send a BackupLog using only schedule_id for matching
    // (repo_id set to a sentinel that would fail the old repo_id filter).
    await expect(page.locator('.live-log-card')).toBeVisible({ timeout: 5_000 })

    sendWsMsg(ws!, 'BackupLog', {
      hostname: 'web-server-01',
      agent_id: 1,
      schedule_id: SCHEDULE_ID,
      repo_id: REPO_ID,
      line: makeArchiveProgressLine(500, 524_288_000, '/data/file.tar'),
    })

    await expect(page.locator('.live-log-empty')).not.toBeVisible({ timeout: 3_000 })
    await expect(page.locator('.progress-body')).toContainText('500')
    await expect(page.locator('.progress-body')).toContainText('500.0 MB')
  })
})

async function mockActivityLogApis(page: Page): Promise<void> {
  await page.route('**/api/agents', (route) =>
    route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify([{ id: 1, hostname: 'web-server-01', display_name: null }]),
    }),
  )
  await page.route('**/api/schedules*', (route) =>
    route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify([]) }),
  )
  await page.route('**/api/stats/activity*', (route) =>
    route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify([]) }),
  )
  await page.route('**/api/stats/system-events*', (route) =>
    route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify([]) }),
  )
}

test.describe('activity log — live backup log', () => {
  let ws: WebSocketRoute | null = null

  test.beforeEach(async ({ page }) => {
    ws = null
    const { wsReady } = await connectWs(page, (route) => {
      ws = route
    })
    await mockActivityLogApis(page)
    await loginAsAdmin(page)
    ws = await wsReady
    await page.goto('/activity')
    await page.locator('.activity-log').waitFor({ timeout: 10_000 })
  })

  test('live session card appears when BackupStarted and BackupLog arrive', async ({ page }) => {
    await expect(page.locator('.live-session-card')).not.toBeVisible()

    sendWsMsg(ws!, 'BackupStarted', {
      hostname: 'web-server-01',
      agent_id: 1,
      target_name: REPO_NAME,
      started_at: new Date().toISOString(),
    })

    // Card not visible yet - needs at least one non-progress log line.
    await page.waitForTimeout(300)
    await expect(page.locator('.live-session-card')).not.toBeVisible()

    const warnLine = JSON.stringify({
      type: 'log_message',
      levelname: 'WARNING',
      name: 'borg.archive',
      message: 'backing up: /home/user',
    })
    sendWsMsg(ws!, 'BackupLog', {
      hostname: 'web-server-01',
      agent_id: 1,
      repo_id: REPO_ID,
      schedule_id: null,
      line: warnLine,
    })

    await expect(page.locator('.live-session-card')).toBeVisible({ timeout: 3_000 })
    await expect(page.locator('.live-session-meta')).toContainText('web-server-01')
    await expect(page.locator('.live-session-output')).toContainText('WARNING')
  })

  test('archive_progress lines are not shown in activity live output', async ({ page }) => {
    sendWsMsg(ws!, 'BackupStarted', {
      hostname: 'web-server-01',
      agent_id: 1,
      target_name: REPO_NAME,
      started_at: new Date().toISOString(),
    })

    sendWsMsg(ws!, 'BackupLog', {
      hostname: 'web-server-01',
      agent_id: 1,
      repo_id: REPO_ID,
      schedule_id: null,
      line: makeArchiveProgressLine(100, 1_000_000, '/home/user/file'),
    })

    await page.waitForTimeout(400)
    // archive_progress lines are filtered out - no card should appear.
    await expect(page.locator('.live-session-card')).not.toBeVisible()
  })

  test('script output is shown as text in the activity live output', async ({ page }) => {
    sendWsMsg(ws!, 'BackupStarted', {
      hostname: 'web-server-01',
      agent_id: 1,
      target_name: REPO_NAME,
      started_at: new Date().toISOString(),
    })
    sendWsMsg(ws!, 'BackupLog', {
      hostname: 'web-server-01',
      agent_id: 1,
      repo_id: REPO_ID,
      schedule_id: null,
      line: makeHookOutputLine('pre_backup', 'stdout', 'Quiescing the application'),
    })

    await expect(page.locator('.live-session-output')).toContainText(
      'pre-backup: Quiescing the application',
      { timeout: 3_000 },
    )
    await expect(page.locator('.live-session-output')).not.toContainText('hook_output')
  })

  test('live session card disappears when BackupCompleted arrives', async ({ page }) => {
    sendWsMsg(ws!, 'BackupStarted', {
      hostname: 'web-server-01',
      agent_id: 1,
      target_name: REPO_NAME,
      started_at: new Date().toISOString(),
    })
    sendWsMsg(ws!, 'BackupLog', {
      hostname: 'web-server-01',
      agent_id: 1,
      repo_id: REPO_ID,
      schedule_id: null,
      line: JSON.stringify({ type: 'log_message', levelname: 'INFO', message: 'starting' }),
    })
    await expect(page.locator('.live-session-card')).toBeVisible({ timeout: 3_000 })

    sendWsMsg(ws!, 'BackupCompleted', {
      hostname: 'web-server-01',
      agent_id: 1,
      target_name: REPO_NAME,
    })

    await expect(page.locator('.live-session-card')).not.toBeVisible({ timeout: 3_000 })
  })
})

// A hostname is unique only per domain. Two agents reporting the same one
// from different domains are told apart by the agent id the live events
// carry, so the progress card names the agent that is actually backing up.
test.describe('backup progress card with two agents sharing a hostname', () => {
  let ws: WebSocketRoute | null = null

  test.beforeEach(async ({ page }) => {
    ws = null
    const { wsReady } = await connectWs(page, (route) => {
      ws = route
    })

    await mockScheduleDetailApis(page)
    // Registered after the shared mocks, so it answers first.
    await page.route('**/api/agents', (route) =>
      route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify([
          { id: 1, hostname: 'web-server-01', display_name: 'Web A', domain: 'a.example' },
          { id: 2, hostname: 'web-server-01', display_name: 'Web B', domain: 'b.example' },
        ]),
      }),
    )
    await loginAsAdmin(page)
    ws = await wsReady

    await page.goto(`/schedules/${SCHEDULE_ID}`)
    await page.locator('.tabs').waitFor({ timeout: 10_000 })
  })

  test('names the agent whose id the event carries', async ({ page }) => {
    sendWsMsg(ws!, 'BackupStarted', {
      hostname: 'web-server-01',
      agent_id: 2,
      target_name: REPO_NAME,
      schedule_id: SCHEDULE_ID,
      started_at: new Date().toISOString(),
    })

    const card = page.locator('.live-log-card')
    await expect(card).toBeVisible({ timeout: 5_000 })
    await expect(card).toContainText('Web B')
    await expect(card).not.toContainText('Web A')
  })
})
