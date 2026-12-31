// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { mkdir, writeFile } from 'node:fs/promises'
import { join } from 'node:path'
import { test as base, expect, type Locator, type Page, type Response } from '@playwright/test'

/**
 * Minimal failed backup report satisfying the agent/schedule reports
 * endpoints' shared shape, for guaranteeing a "clean up failed backups" menu
 * item's visibility independent of whatever the demo seed's own failure
 * window currently contains. `scheduleId` is null for an agent-only test,
 * or a schedule's id when the report needs to belong to one.
 */
export function makeFailedReport(id: number, scheduleId: number | null = null): object {
  return {
    id,
    agent_id: 1,
    repo_id: 1,
    schedule_id: scheduleId,
    status: 'failed',
    started_at: new Date(Date.now() - 3600_000).toISOString(),
    finished_at: new Date().toISOString(),
    original_size: 0,
    compressed_size: 0,
    deduplicated_size: 0,
    files_processed: 0,
    duration_secs: 5,
    error_message: 'connection refused',
    warnings: [],
    borg_version: null,
    archive_name: null,
    borg_command: null,
    hostname: 'web-server-01',
    repo_name: 'server-daily',
    schedule_name: null,
  }
}

export const adminRoutes = [
  '/system',
  '/admin/roles',
  '/admin/groups',
  '/audit-log',
  '/notifications',
] as const

export async function verifyRedirectFromAdminRoutes(
  page: Page,
  routes: readonly string[],
  timeout = 10_000,
): Promise<void> {
  for (const route of routes) {
    await page.goto(route, { waitUntil: 'commit' })
    await page.waitForURL((url) => !url.pathname.startsWith(route), { timeout })
    await expect(page).not.toHaveURL(/\/error/)
    await expect(page).toHaveURL(/\/$/)
  }
}

/** How long to back off after the server's per-IP login limiter answers 429. */
const LOGIN_RATE_LIMIT_BACKOFF_MS = 5_000
/** Upper bound on time spent waiting out the login limiter (its window is one minute). */
const LOGIN_RATE_LIMIT_DEADLINE_MS = 90_000

/**
 * Submits the login form once and waits for the API's answer. The server
 * caps logins per IP per minute, and the whole suite logs in from one IP,
 * so a burst of short tests can trip it. A 429 is waited out here instead
 * of being mistaken for a slow server.
 */
export async function submitLogin(
  page: Page,
  username: string,
  password: string,
  rememberMe = false,
): Promise<void> {
  const deadline = Date.now() + LOGIN_RATE_LIMIT_DEADLINE_MS
  for (;;) {
    await page.goto('/login')
    await page.locator('input[type="text"], input[name="username"]').fill(username)
    await page.locator('input[type="password"]').fill(password)
    await page.locator('#remember-me').setChecked(rememberMe)
    const [response] = await Promise.all([
      page.waitForResponse((resp) => resp.url().includes('/api/auth/login'), {
        timeout: 60_000,
      }),
      page.locator('button[type="submit"]').click(),
    ])
    if (response.status() !== 429) {
      expect(response.status()).toBe(200)
      return
    }
    if (Date.now() + LOGIN_RATE_LIMIT_BACKOFF_MS > deadline) {
      throw new Error(`login for ${username} still rate limited after waiting`)
    }
    await page.waitForTimeout(LOGIN_RATE_LIMIT_BACKOFF_MS)
  }
}

/** Logs in through the UI and waits until the app has left the login page. */
export async function loginAs(
  page: Page,
  username: string,
  password: string,
  rememberMe = false,
): Promise<void> {
  await submitLogin(page, username, password, rememberMe)
  // 'commit' resolves as soon as the response headers arrive, without
  // waiting for the full dashboard to load. This avoids a race where a
  // slow CI runner can't load all dashboard API responses within the
  // navigation timeout, even though the URL has already changed.
  await page.waitForURL((url) => !new URL(url).pathname.startsWith('/login'), {
    timeout: 60_000,
    waitUntil: 'commit',
  })
}

async function login(page: Page, username: string, password: string): Promise<void> {
  // Retry the full login flow up to 3 times to handle transient CI slowness.
  let lastErr: unknown
  for (let attempt = 1; attempt <= 3; attempt++) {
    try {
      await loginAs(page, username, password)
      return
    } catch (err) {
      lastErr = err
      if (attempt < 3) {
        await page.waitForTimeout(2_000)
      }
    }
  }
  throw lastErr
}

export async function loginAsAdmin(page: Page): Promise<void> {
  await login(page, 'admin', 'admin')
}

export async function loginAsOperator(page: Page): Promise<void> {
  await login(page, 'operator1', 'operator1')
}

export async function loginAsViewer(page: Page): Promise<void> {
  await login(page, 'viewer1', 'viewer1')
}

// Overrides the web-server-01 / server-daily health entry (schedule 1, seeded
// by the demo) for /api/stats/health so tests can force a specific chip
// (Overdue/Failed) to render without relying on the demo's seeded health
// state. Used by both the schedules list and the agent-detail schedules tab,
// which read the same schedule via the same endpoint.
export async function mockScheduleOneHealth(
  page: Page,
  overrides: Record<string, unknown>,
): Promise<void> {
  await page.route(
    (url) => url.pathname === '/api/stats/health',
    async (route) => {
      const response = await route.fetch()
      const entries = (await response.json()) as Array<Record<string, unknown>>
      const withoutTarget = entries.filter(
        (e) => !(e.schedule_id === 1 && e.hostname === 'web-server-01'),
      )
      withoutTarget.push({
        schedule_id: 1,
        hostname: 'web-server-01',
        target_name: 'server-daily',
        last_status: 'success',
        last_backup_at: '2020-01-01T02:00:00Z',
        is_overdue: false,
        last_error_message: null,
        cron_expression: '0 2 * * *',
        schedule_enabled: true,
        consecutive_missed_backups: 0,
        missed_backup_threshold: 3,
        ...overrides,
      })
      return route.fulfill({
        status: response.status(),
        contentType: 'application/json',
        body: JSON.stringify(withoutTarget),
      })
    },
  )
}

// Patches schedule 1 ("server-daily", targeting web-server-01) in both
// /api/schedules and /api/schedules/:id responses, so tests can force
// scheduler-driven fields (e.g. the auto-disable bookkeeping) without waiting
// out real backoff ticks. Used by every surface that reads schedule 1 through
// these endpoints: the schedules list, its detail page, and the agent-detail
// schedules tab.
export async function mockScheduleOnePatch(
  page: Page,
  overrides: Record<string, unknown>,
): Promise<void> {
  await page.route(
    (url) => url.pathname === '/api/schedules' || /^\/api\/schedules\/\d+$/.test(url.pathname),
    async (route) => {
      const response = await route.fetch()
      const body = (await response.json()) as
        Array<Record<string, unknown>> | Record<string, unknown>
      const patched = Array.isArray(body)
        ? body.map((s) => (s.id === 1 ? { ...s, ...overrides } : s))
        : body.id === 1
          ? { ...body, ...overrides }
          : body
      return route.fulfill({
        status: response.status(),
        contentType: 'application/json',
        body: JSON.stringify(patched),
      })
    },
  )
}

// Injects a running backup operation for web-server-01 / server-daily (schedule 1,
// seeded by the demo) into /api/stats/dashboard-overview's running_operations, so
// tests can force the agent list's "Running" pill to render without waiting for a
// real backup to start.
//
// The demo also seeds its own never-resolving `started` backup report for
// web-server-01 / server-daily, attributed to the "Colliding daily window"
// schedule rather than schedule 1 (see seed-demo.sh) - so the real API
// response this mock builds on can already contain an entry for the same
// agent/repo pair, just under a different `schedule_id`. Both
// DashboardView's `mergeActiveBackups` (keyed by `agent_id::repo_name`) and
// HostsView's active-backup map (keyed by agent id, then `repo_name`) treat two
// entries for that pair as two separate active backups, so filtering on
// `schedule_id !== 1` alone would miss the real entry and leave both it and
// this synthetic one in the response. Filter by agent/repo instead, so
// only one entry for this pair ever survives, regardless of which schedule
// the real seed data currently attributes it to.
export async function mockRunningBackupOperation(page: Page): Promise<void> {
  await page.route(
    (url) => url.pathname === '/api/stats/dashboard-overview',
    async (route) => {
      const response = await route.fetch()
      const overview = (await response.json()) as {
        running_operations: Array<{ agent_id: unknown; repo_id: unknown }>
      }
      const agentId = await seededAgentId(page, 'web-server-01')
      overview.running_operations = [
        ...overview.running_operations.filter(
          (op) => !(op.agent_id === agentId && op.repo_id === 1),
        ),
        {
          report_id: 999_999,
          status: 'started',
          hostname: 'web-server-01',
          agent_id: agentId,
          schedule_id: 1,
          schedule_name: 'server-daily',
          repo_id: 1,
          repo_name: 'server-daily',
          started_at: new Date().toISOString(),
          destination: { kind: 'schedule', schedule_id: 1 },
        },
      ]
      return route.fulfill({
        status: response.status(),
        contentType: 'application/json',
        body: JSON.stringify(overview),
      })
    },
  )
}

// Wraps the built-in `page` fixture to collect Istanbul coverage after each
// test when VITE_COVERAGE=true. The browser accumulates `window.__coverage__`
// throughout the test; we read it out just before Playwright closes the page
// and write a JSON file to `.nyc_output/` for later `nyc report` processing.
async function captureCoverage(page: Page): Promise<void> {
  if (process.env.VITE_COVERAGE !== 'true') return
  const coverage = await page
    .evaluate(() => (window as Window & { __coverage__?: object }).__coverage__ ?? null)
    .catch(() => null)
  if (!coverage) return
  const dir = join(process.cwd(), '.nyc_output')
  await mkdir(dir, { recursive: true })
  const id = `${Date.now()}-${Math.random().toString(36).slice(2)}`
  await writeFile(join(dir, `e2e-${id}.json`), JSON.stringify(coverage))
}

export const test = base.extend<{ page: Page }>({
  page: async ({ page }, use) => {
    await use(page)
    await captureCoverage(page)
  },
})

export { expect }

/**
 * Stubs the scope-option lookups the Notifications page fires on load (repos, agents,
 * schedules) as empty, for specs that only care about channels/history/content and don't
 * want those lists populated. Shared so notification-history.spec.ts and
 * notification-content.spec.ts don't each keep their own copy.
 */
export async function mockEmptyScopeOptionRoutes(page: Page): Promise<void> {
  await page.route('**/api/repos', (route) =>
    route.fulfill({ status: 200, contentType: 'application/json', body: '[]' }),
  )
  await page.route('**/api/agents', (route) =>
    route.fulfill({ status: 200, contentType: 'application/json', body: '[]' }),
  )
  await page.route('**/api/schedules', (route) =>
    route.fulfill({ status: 200, contentType: 'application/json', body: '[]' }),
  )
}

/**
 * Stubs `/api/system/version` with a fixed development build, so a spec does
 * not depend on the version the demo server happens to report.
 */
export async function mockSystemVersion(page: Page): Promise<void> {
  await page.route(
    (url) => url.pathname === '/api/system/version',
    async (route) =>
      route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({
          server_version: '0.1.0',
          server_git_sha: '',
          build_timestamp: 'unknown',
          server_commit_count: null,
          agent_version: null,
        }),
      }),
  )
}

// Archive host groups start collapsed once a repository spans more hosts than
// the grouping threshold, so .archive-row elements are hidden until their
// group is expanded. Wait for the list to settle into some terminal state
// first, since callers vary in how much they've already waited for the
// archives fetch to resolve.
export async function expandAllArchiveGroups(page: Page): Promise<void> {
  // The list renders skeleton rows while it loads, so waiting for "any of
  // archive row / host group / empty state" can resolve on a
  // transient placeholder and leave the groups collapsed for the rest of the
  // test. Wait the placeholders out explicitly first.
  await page
    .locator('.archive-loading')
    .waitFor({ state: 'hidden', timeout: 20_000 })
    .catch(() => {})

  await page
    .locator(
      [
        '.archives-panel [data-testid="archive-row"]',
        '.archives-panel .group-header',
        '.archives-panel .empty-state',
        '.archives-panel .error-banner',
      ].join(', '),
    )
    .first()
    .waitFor({ state: 'visible', timeout: 20_000 })
    .catch(() => {})
  // A repository with more hosts than the grouping threshold starts collapsed;
  // click the toggles of the ones that are. The toggle is a control of its own
  // beside the host link, and its hit area covers the whole header.
  const collapsedToggles = page.locator('.group-header.collapsed .group-toggle')
  while ((await collapsedToggles.count()) > 0) {
    await collapsedToggles.first().click()
  }
}

/**
 * The Agents list folds its Offline group after five rows. Opens it, so a
 * test looking for a particular offline host finds it wherever the demo's
 * data puts it.
 *
 * The "Show N more" button exists only while more than five hosts are offline,
 * and agents connect and drop while the list is open, so the button can be
 * removed between finding it and clicking it. A plain click then waits for a
 * button that never comes back until the whole test times out. Each attempt
 * therefore gives the click a few seconds and looks again: once the button is
 * gone there is nothing left to open.
 */
export async function showEveryAgent(page: Page): Promise<void> {
  const more = page.locator('.list-more', { hasText: /^Show \d+ more/ })
  await expect(async () => {
    if ((await more.count()) > 0) await more.first().click({ timeout: 3_000 })
  }).toPass({ timeout: 30_000 })
}

/** What a spec built on [`mockNotificationsApi`] actually cares about. */
export interface NotificationApiMocks {
  channels: object[]
  deliveries: object[]
  rules?: object[]
}

// The one webhook channel a notifications spec usually needs, and a rule on it
// for each of `eventTypes` - unscoped and enabled, ids counting up from 1.
export function opsWebhookWithRules(eventTypes: string[]): { channels: object[]; rules: object[] } {
  return {
    channels: [
      {
        id: 1,
        name: 'Ops Webhook',
        channel_type: 'webhook',
        config: { url: 'https://hooks.example.com/assimilate' },
        enabled: true,
        scope: {},
        link: { target: 'automatic', url: null },
        has_password: false,
        webhook_headers: [],
        created_at: '2026-01-01T00:00:00Z',
        updated_at: '2026-01-01T00:00:00Z',
      },
    ],
    rules: eventTypes.map((event_type, index) => ({
      id: index + 1,
      channel_id: 1,
      event_type,
      enabled: true,
      repo_id: null,
      agent_id: null,
      schedule_id: null,
    })),
  }
}

// Routes every endpoint the Notifications view loads on open, so a spec only
// has to describe the channel and delivery it is actually about. Wraps
// [`mockEmptyScopeOptionRoutes`] rather than repeating it: every spec that
// mocks the notifications API wants those empty too.
export async function mockNotificationsApi(page: Page, mocks: NotificationApiMocks): Promise<void> {
  const json = (body: unknown): { status: number; contentType: string; body: string } => ({
    status: 200,
    contentType: 'application/json',
    body: JSON.stringify(body),
  })
  await page.route('**/api/notifications/channels', (route) => route.fulfill(json(mocks.channels)))
  await page.route('**/api/notifications/rules', (route) => route.fulfill(json(mocks.rules ?? [])))
  await page.route('**/api/notifications/deliveries*', (route) =>
    route.fulfill(json(mocks.deliveries)),
  )
  await page.route('**/api/notifications/push/vapid-key', (route) =>
    route.fulfill(json({ public_key: '', configured: false })),
  )
  await mockEmptyScopeOptionRoutes(page)
}

/**
 * Opens the Notifications view's History tab and returns its delivery rows,
 * already waited on so a caller can assert against the first one directly.
 */
export async function openNotificationHistory(page: Page): Promise<Locator> {
  await page.goto('/notifications')
  await page.waitForLoadState('networkidle')
  await page.getByRole('tab', { name: 'History' }).click()
  const rows = page.getByTestId('delivery-history').locator('.log-row')
  await expect(rows.first()).toBeVisible({ timeout: 10_000 })
  return rows
}

// Intercepts a PUT to /api/schedules/:id, capturing the request body and
// handing both it and the real response body to `buildResponseBody` to shape
// what's echoed back - a real save round-trips through the schedule's other
// fields untouched, so a caller that only cares about one field merges its
// write into the original response rather than replacing it outright.
//
// Returns a function that resolves to the request body only once the route
// handler has actually called `route.fulfill()` - not just once the request
// body has been captured. Resolving early (while `route.fetch()` is still
// forwarding to the real backend) let the test finish and its page get torn
// down while that fetch was still in flight, which Playwright then aborts
// with "Target page, context or browser has been closed" from inside the
// route callback.
export async function interceptScheduleSave(
  page: Page,
  scheduleId: number,
  buildResponseBody: (
    requestBody: Record<string, unknown>,
    originalResponseBody: Record<string, unknown>,
  ) => Record<string, unknown>,
): Promise<() => Promise<Record<string, unknown>>> {
  let resolveSaved: (body: Record<string, unknown>) => void
  const saved = new Promise<Record<string, unknown>>((resolve) => {
    resolveSaved = resolve
  })
  await page.route(
    (url) => url.pathname === `/api/schedules/${scheduleId}`,
    async (route) => {
      if (route.request().method() === 'PUT') {
        const requestBody = (await route.request().postDataJSON()) as Record<string, unknown>
        const response = await route.fetch()
        const body = (await response.json()) as Record<string, unknown>
        await route.fulfill({
          status: response.status(),
          contentType: 'application/json',
          body: JSON.stringify(buildResponseBody(requestBody, body)),
        })
        resolveSaved(requestBody)
        return
      }
      return route.continue()
    },
  )
  return () => saved
}

/**
 * The id of a seeded schedule, looked up by name. The seed creates schedules in
 * an order other specs depend on, so a spec that needs one of the later ones
 * asks for it rather than assuming an id.
 */
/**
 * The id of the seeded agent reporting `hostname`. Live events and running
 * operations name an agent by id, since a hostname is unique only per domain;
 * the demo has a single agent for each hostname this is asked about.
 */
export async function seededAgentId(page: Page, hostname: string): Promise<number> {
  const response = await page.request.get('/api/agents')
  const agents = (await response.json()) as { id: number; hostname: string }[]
  const matches = agents.filter((agent) => agent.hostname === hostname)
  expect(matches, `exactly one seeded agent reports "${hostname}"`).toHaveLength(1)
  return matches[0].id
}

/**
 * Looks up the id of a seeded entry by name from a list endpoint such as
 * `/api/repos` or `/api/schedules`, failing the test if no entry has that name.
 */
export async function seededIdByName(page: Page, endpoint: string, name: string): Promise<number> {
  const id = await page.evaluate(
    async ([url, wanted]) => {
      const response = await fetch(url, { credentials: 'include' })
      const rows = (await response.json()) as { id: number; name?: string | null }[]
      return rows.find((r) => r.name === wanted)?.id ?? 0
    },
    [endpoint, name] as const,
  )
  expect(id, `seeded entry "${name}" in ${endpoint} must exist`).toBeGreaterThan(0)
  return id
}

export async function scheduleIdByName(page: Page, name: string): Promise<number> {
  return seededIdByName(page, '/api/schedules', name)
}

/** What start-agent.sh names server-daily's seeded web-server-01 archives by. */
const SEEDED_WEB01_PREFIX = 'web-server-01-backup-'

/**
 * Two seeded web-server-01 archives in server-daily whose nginx.conf differs
 * (see start-agent.sh): the newest of them, and the newest that is at least
 * two days older. The two newest carry the changed nginx.conf, so that pair
 * always has lines to compare however much a real backup's prune left.
 *
 * Picked by name rather than left to the dialog's default: the archive just
 * before the newest is the dual-target schedule's copy, which never held
 * nginx.conf, and the prune a real Run now triggers keeps that copy over the
 * seeded archive of the same day.
 */
export async function seededNginxComparison(
  page: Page,
  repoId: number,
): Promise<{ target: string; base: string }> {
  const names = await page.evaluate(async (url) => {
    const response = await fetch(url, { credentials: 'include' })
    return ((await response.json()) as { name: string }[]).map((archive) => archive.name)
  }, `/api/repos/${repoId}/archives`)
  const day = (name: string): number => Date.parse(`${name.slice(SEEDED_WEB01_PREFIX.length)}Z`)
  const seeded = names
    .filter((name) => name.startsWith(SEEDED_WEB01_PREFIX))
    .sort((a, b) => day(b) - day(a))
  const target = seeded[0]
  expect(target, 'a seeded web-server-01 archive in server-daily').toBeDefined()
  const base = seeded.find((name) => day(target ?? '') - day(name) >= 2 * 86_400_000)
  expect(base, 'a seeded web-server-01 archive two days older than the newest').toBeDefined()
  return { target: target ?? '', base: base ?? '' }
}

/**
 * Signs in and opens the newest seeded web-server-01 archive in server-daily
 * (flat list, found by name), waiting for its contents to be indexed, and
 * returns it with the older archive `seededNginxComparison` pairs it with:
 * start-agent.sh changes nginx.conf and logo.png between the two.
 */
export async function openSeededComparisonArchive(
  page: Page,
): Promise<{ target: string; base: string }> {
  await loginAsAdmin(page)
  const repoId = await seededIdByName(page, '/api/repos', 'server-daily')

  await page.goto(`/repos/${repoId}?tab=archives`)
  await page.waitForLoadState('networkidle')
  await page.getByRole('button', { name: 'List options' }).click()
  await page.getByRole('menuitemradio', { name: 'Flat list' }).click()
  const { target, base } = await seededNginxComparison(page, repoId)
  await page.getByLabel('Search archives').fill(target)
  await page.getByRole('button', { name: `Open archive ${target}`, exact: true }).click()

  // Indexing an archive's contents on first access can take a while.
  await expect(
    page.locator('.browser-panel').last().getByTestId('browser-entry').first(),
  ).toBeVisible({ timeout: 120_000 })
  return { target, base }
}

/**
 * The seeded web-server-01 archive in server-daily that grew: start-agent.sh
 * gives it a release tarball and a debug log no other archive has, so it
 * added the most of all of them, and seed-demo.sh works out its breakdown.
 */
export async function seededGrowthArchive(page: Page): Promise<{ repoId: number; name: string }> {
  const repoId = await seededIdByName(page, '/api/repos', 'server-daily')
  const archives = await page.evaluate(async (url) => {
    const response = await fetch(url, { credentials: 'include' })
    return (await response.json()) as { name: string; deduplicated_size: number }[]
  }, `/api/repos/${repoId}/archives`)
  const [grown] = archives
    .filter((archive) => archive.name.startsWith(SEEDED_WEB01_PREFIX))
    .sort((a, b) => b.deduplicated_size - a.deduplicated_size)
  expect(grown, 'a seeded web-server-01 archive in server-daily').toBeDefined()
  return { repoId, name: grown?.name ?? '' }
}

/**
 * Opens web-server-01's newest seeded archive on its Backups tab and waits
 * for the archive browser to list it, at the archive's root.
 */
export async function openSeededWebArchive(page: Page): Promise<void> {
  await loginAsAdmin(page)
  await page.goto('/agents/web-server-01?tab=backups')
  await page.waitForLoadState('networkidle')
  await page.getByLabel('Search archives').fill('web-server-01-backup')
  await page.locator('[data-testid="archive-row"]:visible').first().click()
  // Indexing an archive's contents on first access can take a while.
  await expect(page.locator('.browser-panel').getByTestId('browser-entry').first()).toBeVisible({
    timeout: 120_000,
  })
}

/**
 * Opens one of a settings page's collapsible section cards (SettingsRail) by
 * its heading, unless it is open already, and returns its body. The cards
 * replaced the settings tabs and side navigation; any number can be open at
 * once, and the last one opened is in the URL's `?section=`.
 */
export async function openSettingsSection(page: Page, label: string): Promise<Locator> {
  const head = page.locator('.accordion-head').filter({ hasText: label }).first()
  await expect(head).toBeVisible({ timeout: 15_000 })
  if ((await head.getAttribute('aria-expanded')) !== 'true') await head.click()
  await expect(head).toHaveAttribute('aria-expanded', 'true')
  return page.getByRole('region', { name: label, exact: true })
}

/**
 * Sends a changing request that must succeed. The server lets each user send
 * 60 of them a minute and answers 429 past that, which a test that sends one
 * per finding can reach. That is waited out here: a cleanup the server turned
 * away would leave the demo changed for every test after it.
 */
export async function mutate(page: Page, method: 'POST' | 'DELETE', url: string): Promise<void> {
  await expect(async () => {
    const response = await page.request.fetch(url, { method })
    expect(response.ok(), `${method} ${url} answered ${response.status()}`).toBe(true)
  }).toPass({ intervals: [1_000, 5_000], timeout: 90_000 })
}

/** Opens a schedule's Sources tab with every section unfolded, and returns them all. */
export async function openScheduleSources(page: Page, scheduleId: number): Promise<Locator> {
  await page.goto(`/schedules/${scheduleId}?tab=sources`)
  const sources = page.getByRole('group', { name: 'Schedule backup sources' })
  await sources.getByRole('button', { name: 'Expand all' }).click()
  return sources
}

/** Saves the new notification channel on the wizard's review step and returns the server's answer. */
export async function submitNewChannel(page: Page): Promise<Response> {
  const [created] = await Promise.all([
    page.waitForResponse(
      (resp) =>
        resp.url().endsWith('/api/notifications/channels') && resp.request().method() === 'POST',
    ),
    page
      .locator('.wizard-foot')
      .getByRole('button', { name: 'Create channel', exact: true })
      .click(),
  ])
  return created
}
