// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

// Captures every screenshot under docs/assets/screenshots from the seeded demo
// environment, so they can be refreshed in one run instead of by hand:
//
//   .devcontainer/start.sh --demo            # in one terminal
//   cd frontend && npm run screenshots       # once the seed has finished
//
// Every shot uses the same 1280x800 viewport at 2x density in the light
// theme (see playwright.screenshots.config.ts). Pages and tabs are reached
// through their URLs; ids are looked up by name through the API so the
// script does not depend on the order the seed creates things in.

import { writeFile } from 'node:fs/promises'
import { fileURLToPath, pathToFileURL } from 'node:url'
import { dirname, join } from 'node:path'
import { expect, test, type Locator, type Page } from '@playwright/test'
import {
  expandAllArchiveGroups,
  loginAsAdmin,
  seededAgentId,
  seededGrowthArchive,
  seededIdByName,
  seededNginxComparison,
} from './fixtures'
import { makeJobQueue, makeQueuedJob } from '../src/test-utils/jobQueue'
import type { SystemModeResponse } from '../src/types/generated/SystemModeResponse'

const HERE = dirname(fileURLToPath(import.meta.url))
/**
 * Where a run leaves every image, under its repository path, beside the test
 * and URL it was taken at. `scripts/screenshot_fingerprint.py --update` (run
 * by `npm run screenshots`) copies only the images whose inputs changed into
 * the repository. Playwright empties test-results/ at the start of each run.
 */
const CAPTURE_DIR = join(HERE, '../test-results/screenshots')
/** Images used by the documentation (docs/). */
const DOCS_DIR = 'docs/assets/screenshots'
/** The desktop app's bundled startup page, shown until its server is up. */
const DESKTOP_SPLASH = join(HERE, '../../desktop/splash/index.html')
/** Images used only by the project website (website/), not by the docs. */
const WEBSITE_DIR = 'website/assets/shots'

interface Named {
  id: number
  name?: string | null
}

interface SettleOptions {
  /**
   * False while a sandboxed frame is open, during which Chromium never reports
   * the network as idle. Wait for the frame's content instead.
   */
  networkIdle?: boolean
}

/** Waits for loading indicators to clear and late layout to settle. */
async function settle(page: Page, opts: SettleOptions = {}): Promise<void> {
  if (opts.networkIdle ?? true) await page.waitForLoadState('networkidle')
  await expect(page.locator('.spinner-wrapper[role="status"]')).toHaveCount(0, {
    timeout: 15_000,
  })
  // Charts animate in and fonts swap late; give both a moment.
  await page.waitForTimeout(800)
}

/**
 * Saves one image as `<dir>/<name>.png`, and records which test took it on
 * which page, so its fingerprint covers that page's sources and that test.
 */
async function save(
  page: Page,
  dir: string,
  name: string,
  take: (path: string) => Promise<unknown>,
): Promise<void> {
  const path = join(CAPTURE_DIR, dir, `${name}.png`)
  await take(path)
  const capture = { test: test.info().title, url: page.url() }
  await writeFile(`${path}.json`, `${JSON.stringify(capture)}\n`)
}

async function shot(page: Page, name: string, opts: { fullPage?: boolean } = {}): Promise<void> {
  await shotTo(page, DOCS_DIR, name, opts)
}

async function shotTo(
  page: Page,
  dir: string,
  name: string,
  opts: { fullPage?: boolean } = {},
): Promise<void> {
  await settle(page)
  await save(page, dir, name, (path) =>
    page.screenshot({
      path,
      fullPage: opts.fullPage ?? false,
      animations: 'disabled',
      caret: 'hide',
    }),
  )
}

async function shotOf(locator: Locator, name: string, opts: SettleOptions = {}): Promise<void> {
  await shotOfTo(locator, DOCS_DIR, name, opts)
}

async function shotOfTo(
  locator: Locator,
  dir: string,
  name: string,
  opts: SettleOptions = {},
): Promise<void> {
  await settle(locator.page(), opts)
  await locator.scrollIntoViewIfNeeded()
  await save(locator.page(), dir, name, (path) =>
    locator.screenshot({ path, animations: 'disabled' }),
  )
}

/** Waits until an opened archive's file tree has been indexed and listed. */
async function waitForIndex(page: Page): Promise<void> {
  // Wait for the browser's finished state (its file rows, or an empty
  // folder) rather than for the indexing note to go away: the note only
  // appears a moment after the archive opens, so its absence proves nothing.
  // An indexing error never reaches either state and fails the wait.
  const listed = page.getByTestId('browser-entry').or(page.getByText('This folder is empty.'))
  await expect(listed.first()).toBeVisible({ timeout: 120_000 })
  await settle(page)
}

/** The archive list's rows that are on screen. */
function archiveRows(page: Page): Locator {
  return page.locator('[data-testid="archive-row"]:visible')
}

/** Shows the archive list ungrouped, from the list card's menu. */
async function flatArchiveList(page: Page): Promise<void> {
  await page.getByRole('button', { name: 'List options' }).click()
  await page.getByRole('menuitemradio', { name: 'Flat list' }).click()
}

/** Narrows the archive list to archives whose name matches `query`. */
async function searchArchives(page: Page, query: string): Promise<void> {
  await page.getByLabel('Search archives').fill(query)
  await settle(page)
}

/** Opens a folder of the open archive by its name, and waits until the path shows it. */
async function openFolder(panel: Locator, name: string): Promise<void> {
  await panel.locator('.browser-open').getByText(name, { exact: true }).click()
  await expect(panel.locator('.path-crumbs')).toContainText(name)
}

/**
 * Opens a run whose detail shows `text`: on each schedule's Overview, every
 * run in its Recent runs strip whose label matches `pill`, from the newest,
 * with every host row of it opened. Returns whether one was found.
 */
async function openScheduleRunShowing(
  page: Page,
  scheduleIds: readonly number[],
  text: string | RegExp,
  pill: RegExp = /./,
): Promise<boolean> {
  const wanted = page.locator('.runs-detail').getByText(text).first()
  for (const id of scheduleIds) {
    await visit(page, `/schedules/${id}`)
    const pills = page.locator('.run-pill')
    const labels = await pills.evaluateAll((els) =>
      els.map((el) => el.getAttribute('aria-label') ?? ''),
    )
    for (let i = labels.length - 1; i >= 0; i--) {
      if (!pill.test(labels[i] ?? '')) continue
      await pills.nth(i).click()
      await settle(page)
      const rows = page.locator('.runs-detail .log-row-summary--button')
      const count = await rows.count()
      for (let r = 0; r < count; r++) {
        if ((await rows.nth(r).getAttribute('aria-expanded')) !== 'true') {
          await rows.nth(r).click()
          await settle(page)
        }
      }
      if (await wanted.isVisible()) return true
    }
  }
  return false
}

interface AgentStatus {
  hostname: string
  is_connected: boolean
}

/** The demo agents that run as real containers; the rest are offline by design. */
const LIVE_AGENTS = ['web-server-01', 'db-server-01', 'media-store-01', 'build-runner-01']

/**
 * The seed restarts the server once, and agents wait a minute before they
 * reconnect - screenshots taken in that gap show every host offline.
 */
async function waitForLiveAgents(page: Page): Promise<void> {
  await expect
    .poll(
      async () => {
        const res = await page.request.get('/api/agents')
        const agents = (await res.json()) as AgentStatus[]
        return LIVE_AGENTS.every((name) =>
          agents.some((agent) => agent.hostname === name && agent.is_connected),
        )
      },
      { timeout: 120_000, intervals: [2_000] },
    )
    .toBe(true)
}

async function visit(page: Page, path: string): Promise<void> {
  await page.goto(path)
  await settle(page)
}

/**
 * Opens a seeded dependency's Used by section and waits for its rows. files-01
 * is needed by media-store-01's backup defaults, by every backup into the
 * "localhost" repository host, and so by schedules on more than one agent.
 */
async function visitDependencyUsedBy(page: Page, name: string): Promise<void> {
  const id = await seededIdByName(page, '/api/dependency-hosts', name)
  await visit(page, `/dependency-hosts/${id}?section=used-by`)
  await expect(page.locator('a.agent-row').first()).toBeVisible()
  await settle(page)
}

test.describe.configure({ mode: 'serial' })

test('login', async ({ page }) => {
  await visit(page, '/login')
  await shot(page, 'login')
})

// The demo has no provider to sign in through, so only what the login page is
// told about it is filled in.
test('login with single sign-on', async ({ page }) => {
  await page.route('**/api/auth/sso', (route) =>
    route.fulfill({ json: { button_label: 'Sign in with Example ID', required: false } }),
  )
  await visit(page, '/login')
  await expect(page.getByTestId('sso-login')).toBeVisible()
  await shot(page, 'login-sso')
})

// The desktop app's startup page is a static file bundled into the app, so it
// is opened straight from desktop/splash rather than through the demo. It
// carries no Content Security Policy of its own (the app applies one), so its
// inline script runs from a file URL too.
test('desktop startup page', async ({ page }) => {
  await page.goto(pathToFileURL(DESKTOP_SPLASH).href)
  await expect(page.getByText('Starting the backup service on this computer')).toBeVisible()
  await shot(page, 'desktop-startup')

  // The same hook the app calls when startup fails (report_startup_error in
  // desktop/src/app.rs), with one of its real messages and the Linux logs folder.
  await page.evaluate(() => {
    const hooks = window as unknown as {
      showStartupError: (message: string, logDir: string) => void
    }
    hooks.showStartupError(
      'the local server did not become healthy within 120s',
      '/home/user/.local/share/assimilate/logs',
    )
  })
  await expect(page.getByText('Assimilate could not start.')).toBeVisible()
  await shot(page, 'desktop-startup-error')
})

test.describe('signed in', () => {
  test.beforeEach(async ({ page }) => {
    await loginAsAdmin(page)
    await waitForLiveAgents(page)
  })

  test('dashboard', async ({ page }) => {
    await visit(page, '/')
    await shot(page, 'dashboard-hero')
    await shot(page, 'dashboard-full', { fullPage: true })
    await shotOf(
      page
        .locator('section, .panel, .card')
        .filter({ has: page.getByText('Backup stats', { exact: true }) })
        .last(),
      'dashboard-backup-stats',
    )
  })

  // The demo server runs in server mode; the desktop app's answer is faked so
  // the sidebar shows what the desktop window leaves out (see
  // e2e/system-mode.spec.ts), with the Settings group open.
  test('desktop mode', async ({ page }) => {
    const desktop: SystemModeResponse = { mode: 'desktop' }
    await page.route('**/api/system/mode', (route) => route.fulfill({ json: desktop }))
    await visit(page, '/')
    const nav = page.locator('.nav')
    await nav.getByRole('button', { name: 'Settings' }).click()
    await expect(nav.getByRole('link', { name: 'System' })).toBeVisible()
    await expect(nav.getByRole('link', { name: 'Users' })).toHaveCount(0)
    await expect(nav.getByRole('link', { name: 'Tunnels' })).toHaveCount(0)
    await expect(nav.getByRole('link', { name: 'Groups' })).toHaveCount(0)
    await expect(nav.getByRole('link', { name: 'Roles' })).toHaveCount(0)
    await shot(page, 'desktop-mode')
  })

  // build-runner-01's container has no borg (BORG_BINARY names a path that does
  // not exist), so its agent reports a missing borg when it connects.
  test('agent without borg', async ({ page }) => {
    await visit(page, '/agents/build-runner-01')
    await expect(page.getByTestId('borg-notice')).toBeVisible({ timeout: 60_000 })
    await shot(page, 'agent-borg-missing')
  })

  test('agents', async ({ page }) => {
    await visit(page, '/agents')
    await shot(page, 'hosts')

    // The Add agent dialog's Install command tab, with a token just created.
    await page.getByRole('button', { name: 'New', exact: true }).click()
    await page.getByRole('tab', { name: 'Install command' }).click()
    await page.getByLabel('Restrict to hostname').fill('build-agent-07')
    await page.getByRole('button', { name: 'Generate command' }).click()
    await expect(page.getByTestId('install-command')).toBeVisible()
    await shot(page, 'agent-install-command')
    await page.keyboard.press('Escape')

    // Upgrade all's review: the hosts seed-demo.sh backdated to an older
    // agent version, each with how it would be upgraded.
    await page.getByRole('button', { name: /^Upgrade all ·/ }).click()
    const upgradeDialog = page.getByRole('dialog')
    await expect(upgradeDialog.getByRole('heading', { name: 'Upgrade agents' })).toBeVisible()
    await shotOf(upgradeDialog, 'upgrade-agents')
    await page.keyboard.press('Escape')

    await visit(page, '/agents/web-server-01')
    await shot(page, 'host-detail')

    // build-runner-01's locked-down policy (see start-agent.sh), as its
    // agent reported it.
    await visit(page, '/agents/build-runner-01?tab=settings&section=policy')
    const hostPolicy = page.getByTestId('host-policy')
    await expect(hostPolicy).toContainText('Deleting archives')
    await shotOf(hostPolicy, 'host-policy')

    await visit(page, '/dependencies')
    await shot(page, 'dependency-hosts')

    // New opens the dependency wizard on a page of its own, which replaced
    // the New dependency dialog.
    await visit(page, '/dependencies/new')
    await expect(page.getByRole('navigation', { name: 'Dependency steps' })).toBeVisible()
    await shot(page, 'dependency-wizard')

    await visitDependencyUsedBy(page, 'files-01')
    await shot(page, 'dependency-used-by')

    await visit(page, '/agents/edge-proxy')
    await shot(page, 'host-domain-picker')

    // A host that misses most of what its protection score asks for (seed-demo.sh).
    await visit(page, '/agents/stale-report-01')
    const protection = page.getByTestId('protection-breakdown')
    await expect(protection, 'the seeded protection score').toContainText('is overdue')
    await shotOf(protection, 'protection-score')

    // db-server-01 carries the seeded file set, file change patterns included.
    await visit(page, '/agents/db-server-01?tab=sources&section=files')
    await page.getByRole('button', { name: 'File change patterns' }).click()
    await shot(page, 'host-file-change-patterns')

    await visit(page, '/agents/db-server-01?tab=sources&section=used-by')
    await expect(page.getByRole('link', { name: 'Everything on db-server-01' })).toBeVisible()
    await shot(page, 'agent-sources-used-by')

    await visit(page, '/agents/media-store-01?tab=settings&section=power')
    await shot(page, 'agent-power')

    // The seeded power-managed run (see seed-demo.sh), in its schedule's
    // Recent runs: open each run of media-store-01's schedules until one
    // shows the wake packet sent to media-store-01.
    const mediaReports = (await (
      await page.request.get('/api/agents/media-store-01/reports', { params: { limit: 200 } })
    ).json()) as { reports: { schedule_id: number | null; run_id: string | null }[] }
    const mediaSchedules = [
      ...new Set(
        mediaReports.reports
          .filter((report) => report.run_id !== null)
          .map((report) => report.schedule_id)
          .filter((id): id is number => id !== null),
      ),
    ]
    const wake = 'Sent Wake-on-LAN packet to 3C:97:0E:2B:9A:44'
    await openScheduleRunShowing(page, mediaSchedules, wake)
    // Fail rather than capture a page with no run expanded.
    await expect(
      page.getByText(wake).first(),
      "the seeded power-managed run is in its schedule's Recent runs",
    ).toBeVisible()
    await page.getByText('Power management', { exact: true }).first().scrollIntoViewIfNeeded()
    await shot(page, 'run-timeline')

    await visit(page, '/agents/db-server-01?tab=sources&section=vms')
    await shot(page, 'agent-vms')

    await page
      .getByRole('button', { name: /^restore$/i })
      .first()
      .click()
    await shot(page, 'vm-restore')

    await visit(page, '/agents/db-server-01?tab=sources&section=databases')
    await expect(page.getByText('shop/orders-db'), 'the seeded database sources').toBeVisible()
    await shot(page, 'agent-databases')

    // db-server-01 backs up into two repositories (see seed-demo.sh), so its
    // Backups tab is one list across both, with the newest archive open.
    await visit(page, '/agents/db-server-01?tab=backups')
    await expect(page.getByRole('group', { name: 'Repository' }), 'two repositories').toBeVisible({
      timeout: 30_000,
    })
    await archiveRows(page).first().click()
    await waitForIndex(page)
    await shot(page, 'agent-backups')

    // Picking files and restoring them: one file ticked, the dialog asking
    // where to, into a folder.
    await visit(page, '/agents/web-server-01?tab=backups')
    await searchArchives(page, 'web-server-01-backup')
    await archiveRows(page).first().click()
    await waitForIndex(page)
    const browserPanel = page.locator('.browser-panel')
    for (const dir of ['tmp', 'tmp.web-server-01']) await openFolder(browserPanel, dir)
    await page.getByRole('checkbox', { name: 'Select restore-example.txt' }).check()
    await page.getByRole('checkbox', { name: 'Select etc' }).check()
    await shot(page, 'archive-selection')
    await page.getByTestId('restore-picked').click()
    const restoreDialog = page.getByRole('dialog', { name: 'Where to restore' })
    await restoreDialog.getByRole('radio', { name: /Into a folder/ }).check()
    await restoreDialog.getByLabel('Folder', { exact: true }).fill('/srv/restore')
    await shot(page, 'restore-dialog')
    await page.keyboard.press('Escape')

    // The whole archive onto another machine, at the original paths
    // (docs/restore-new-machine.md).
    await page.getByRole('button', { name: 'Archive actions' }).click()
    await page.getByRole('menuitem', { name: 'Restore whole archive...' }).click()
    const mediaStore = await seededAgentId(page, 'media-store-01')
    await restoreDialog.locator(`input[name="restore-agent"][value="${mediaStore}"]`).check()
    await expect(restoreDialog.getByRole('radio', { name: /Original paths/ })).toBeChecked()
    await shot(page, 'restore-new-machine')
    await page.keyboard.press('Escape')
  })

  test('mounting an archive', async ({ page }) => {
    await visit(page, '/agents/web-server-01?tab=backups')
    await searchArchives(page, 'web-server-01-backup')
    await archiveRows(page).first().click()
    await waitForIndex(page)
    await page.getByTestId('archive-mount').click()
    const dialog = page.getByRole('dialog', { name: 'Mount archive' })
    await expect(dialog.getByRole('button', { name: 'Mount' })).toBeEnabled()
    await shot(page, 'mount-dialog')
  })

  test('repositories', async ({ page }) => {
    await visit(page, '/repos')
    await shot(page, 'repositories')
    // The repositories are grouped by host by default; this one is just the
    // first host with a server quota, so its storage pool bar is the focus.
    const pool = page.locator('.list-group').filter({ has: page.locator('.pool-track') })
    await shotOf(pool.first(), 'repositories-host-quota')

    // Creating a borg 2 repository; the dialog is never submitted.
    await page.getByRole('button', { name: 'New', exact: true }).click()
    const newRepository = page.getByRole('dialog', { name: 'Create Repository' })
    await newRepository.getByLabel('Borg version').selectOption('2')
    await newRepository.getByText('Compression', { exact: true }).scrollIntoViewIfNeeded()
    await shot(page, 'repo-create-borg2')
    await page.keyboard.press('Escape')

    const hourly = await seededIdByName(page, '/api/repos', 'database-hourly')
    await visit(page, `/repos/${hourly}`)
    await shot(page, 'repo-detail')

    await visit(page, `/repos/${hourly}?tab=archives`)
    await shot(page, 'archives')

    await archiveRows(page).first().click()
    await waitForIndex(page)
    await shot(page, 'archive-browse')

    // The newest db-server-01 archive also holds database dumps.
    const archives = (await (await page.request.get(`/api/repos/${hourly}/archives`)).json()) as {
      name: string
      start: string
    }[]
    const [withDumps] = archives
      .filter((archive) => archive.name.startsWith('db-server-01-backup-'))
      .sort((a, b) => b.start.localeCompare(a.start))
    await visit(page, `/repos/${hourly}?tab=archives`)
    await expandAllArchiveGroups(page)
    await page.getByRole('button', { name: `Open archive ${withDumps!.name}`, exact: true }).click()
    await page.locator('.browser-panel').getByRole('tab', { name: 'Databases' }).click()
    await expect(page.getByText('shop/orders-db').first(), 'the seeded dumps').toBeVisible({
      timeout: 30_000,
    })
    await shot(page, 'archive-databases')

    // media-store-01's media folder holds three symbolic links (see
    // start-agent.sh): to a folder, to a file, and to a path not backed up.
    // media-weekly also holds web-server-01's dual-target copies, so the
    // archive is picked by name.
    const media = await seededIdByName(page, '/api/repos', 'media-weekly')
    await visit(page, `/repos/${media}?tab=archives`)
    await expandAllArchiveGroups(page)
    await archiveRows(page)
      .filter({ hasText: /media-store-01-backup-/ })
      .first()
      .click()
    await waitForIndex(page)
    const browser = page.locator('.browser-panel').last()
    for (const name of [/^tmp$/, /^tmp\./, /^mnt$/, /^media$/]) {
      await browser.locator('.browser-open').filter({ hasText: name }).click()
      await waitForIndex(page)
    }
    await expect(browser.getByTestId('entry-link').first()).toBeVisible()
    await shotOf(browser, 'archive-symlinks')

    // Two seeded web-server-01 archives whose nginx.conf differs (see
    // start-agent.sh), so the comparison has lines to show.
    const daily = await seededIdByName(page, '/api/repos', 'server-daily')
    const nginx = await seededNginxComparison(page, daily)
    await visit(page, `/repos/${daily}?tab=archives`)
    await flatArchiveList(page)
    await searchArchives(page, nginx.target)
    await page.getByRole('button', { name: `Open archive ${nginx.target}`, exact: true }).click()
    await waitForIndex(page)
    const browserPanel = page.locator('.browser-panel').last()
    for (const dir of ['tmp', 'tmp.web-server-01', 'etc', 'nginx'])
      await openFolder(browserPanel, dir)
    // A file's comparison and history act on it once it is the one ticked.
    await browserPanel.getByRole('checkbox', { name: 'Select nginx.conf' }).check()
    await page.getByTestId('compare-file').click()
    await page.getByTestId('file-diff-against').selectOption(nginx.base)
    await expect(page.getByTestId('file-diff-body'), 'the nginx.conf comparison').toBeVisible({
      timeout: 60_000,
    })
    await shot(page, 'file-diff')
    await page.keyboard.press('Escape')

    // The same file's history, opened on the newest seeded archive against
    // the edited copy start-agent.sh leaves on web-server-01.
    await page.getByTestId('file-history').click()
    const history = page.getByRole('dialog', { name: 'History of nginx.conf' })
    await history
      .locator(`[data-archives~="${nginx.target}"]`)
      .getByRole('button', { name: 'From' })
      .click()
    await history.getByTestId('file-history-to-live').click()
    await expect(history.getByTestId('file-diff-body'), 'the live comparison').toBeVisible({
      timeout: 60_000,
    })
    await shot(page, 'file-history')
    await page.keyboard.press('Escape')

    // offsite-imported arrives from a config import without its passphrase;
    // the dialog is captured with one typed in, never submitted.
    // vault-offsite is the demo's append-only repository: its settings section
    // shows the keys, the connection check and the maintenance state.
    const vault = await seededIdByName(page, '/api/repos', 'vault-offsite')
    await visit(page, `/repos/${vault}?tab=settings&section=append-only`)
    await shot(page, 'repo-append-only', { fullPage: true })
    await visit(page, `/repos/${vault}?tab=settings&section=offsite`)
    await expect(page.getByText('Size in the bucket')).toBeVisible()
    await shot(page, 'repo-offsite', { fullPage: true })
    await visit(page, `/repos/${hourly}?tab=settings&section=repository-copy`)
    await expect(page.getByText('24 archives to')).toBeVisible()
    await shot(page, 'repo-copy', { fullPage: true })

    // An archive of vault-media was deleted through the agents' key; the
    // dialog only looks at the repository, and is never confirmed.
    const vaultMedia = await seededIdByName(page, '/api/repos', 'vault-media')
    await visit(page, `/repos/${vaultMedia}?tab=settings&section=append-only`)
    await page.getByRole('button', { name: 'Undo deletes' }).click()
    await expect(
      page.getByRole('dialog', { name: 'Undo deletes' }),
      'the plan of the undo',
    ).toContainText('Archives that come back', { timeout: 60_000 })
    await shot(page, 'repo-undo-deletes')
    await page.keyboard.press('Escape')

    const imported = await seededIdByName(page, '/api/repos', 'offsite-imported')
    await visit(page, `/repos/${imported}`)
    await page.getByRole('button', { name: 'More repository actions' }).click()
    await page.getByRole('menuitem', { name: 'Set passphrase' }).click()
    const dialog = page.locator('.modal-dialog')
    await dialog.getByLabel('Passphrase').fill('demo-passphrase-123')
    await shot(page, 'repo-set-passphrase')
    await page.keyboard.press('Escape')

    const hostsRes = await page.request.get('/api/repo-hosts')
    const hosts = (await hostsRes.json()) as (Named & { ssh_host: string })[]
    await visit(page, `/repo-hosts/${hosts[0]?.id ?? 1}`)
    await shot(page, 'repo-host-detail')

    // The NAS behind "localhost": one machine for the repository host and the
    // nas-media dependency, waking before a backup, not always online, with
    // the dual-target schedule that waits for it instead listed as an
    // exception (see seed-demo.sh).
    const nas = hosts.find((h) => h.ssh_host === 'localhost')
    await visit(page, `/repo-hosts/${nas?.id ?? 1}?section=power`)
    await shot(page, 'repo-host-power', { fullPage: true })

    // The quota every repository on it shares, as the seed sets it.
    await visit(page, `/repo-hosts/${nas?.id ?? 1}?section=quota`)
    await shot(page, 'repo-host-quota')
  })

  test('archive growth', async ({ page }) => {
    const { repoId, name } = await seededGrowthArchive(page)
    await visit(page, `/repos/${repoId}?tab=archives`)
    await flatArchiveList(page)
    await searchArchives(page, name)
    await page.getByRole('button', { name: `Open archive ${name}`, exact: true }).click()
    await page.locator('.browser-panel').getByRole('tab', { name: 'Growth' }).click()
    await expect(page.getByTestId('archive-growth-total'), 'the seeded breakdown').toBeVisible({
      timeout: 60_000,
    })
    await shot(page, 'archive-growth', { fullPage: true })
  })

  test('schedules', async ({ page }) => {
    await visit(page, '/schedules')
    await shot(page, 'schedules')

    await visit(page, '/schedules/new')
    await shot(page, 'schedule-wizard')
    await page.locator('#schedule-template').selectOption({ label: 'Web server' })
    await shot(page, 'schedule-template')

    const dual = await seededIdByName(page, '/api/schedules', 'Web server dual-target')
    await visit(page, `/schedules/${dual}`)
    await shot(page, 'schedule-detail')

    // The dual-target schedule's restore tests passed (seed-demo.sh).
    const restoreTests = page.getByTestId('restore-tests')
    await expect(restoreTests.locator('tbody tr'), 'the seeded restore tests').toHaveCount(2)
    await shotOf(restoreTests, 'restore-tests')

    // The dual-target schedule snapshots its sources if possible (seed-demo.sh),
    // so its Advanced tab shows the mode and the LVM snapshot size below it.
    await visit(page, `/schedules/${dual}?tab=settings&section=advanced`)
    await page.locator('.pane-row', { hasText: 'LVM snapshot size (%)' }).scrollIntoViewIfNeeded()
    await shot(page, 'schedule-fs-snapshots')

    await visit(page, `/schedules/${dual}?tab=backups`)
    await archiveRows(page).first().click()
    await waitForIndex(page)
    await shot(page, 'schedule-backups')

    await visit(page, `/schedules/${dual}?tab=settings&section=power`)
    await shot(page, 'schedule-power')

    // The databases-only schedule warns that web-server-01 has none set up
    // (seed-demo.sh), next to the table of what each host backs up.
    const dumps = await seededIdByName(page, '/api/schedules', 'Database dumps')
    await visit(page, `/schedules/${dumps}?tab=sources&section=databases`)
    await page.getByRole('button', { name: 'What each host will back up' }).click()
    await expect(page.getByTestId('source-not-set-up-databases').first()).toBeVisible()
    await shot(page, 'schedule-sources')

    const share = await seededIdByName(page, '/api/schedules', 'Media share nightly')
    await visit(page, `/schedules/${share}?tab=settings&section=power`)
    await page.getByText('Required dependencies', { exact: true }).scrollIntoViewIfNeeded()
    await shot(page, 'schedule-dependencies')
  })

  test('job queue', async ({ page }) => {
    // The demo's own jobs are over within seconds, so the queue shown is made
    // up, on the demo's agents and repositories.
    const ago = (secs: number): string => new Date(Date.now() - secs * 1000).toISOString()
    const daily = { repo_id: 1, repo_name: 'server-daily', repo_host: 'localhost' }
    const media = { repo_id: 2, repo_name: 'media-weekly', repo_host: 'localhost' }
    const queue = makeJobQueue(
      [
        makeQueuedJob({
          ...daily,
          id: 'web',
          hostname: 'web-server-01',
          schedule_name: 'Web server daily',
          state: 'running',
          waiting_for: [],
          due_at: ago(760),
          queued_at: ago(760),
          started_at: ago(752),
        }),
        makeQueuedJob({
          ...media,
          id: 'media',
          hostname: 'media-store-01',
          schedule_name: 'Media weekly',
          due_at: ago(460),
          queued_at: ago(460),
        }),
        makeQueuedJob({
          ...daily,
          id: 'db',
          hostname: 'db-server-01',
          schedule_id: null,
          schedule_name: null,
          origin: 'manual',
          waiting_for: ['overall_limit', 'repository'],
          due_at: ago(95),
          queued_at: ago(95),
        }),
      ],
      { overall: 1 },
    )
    await page.route('**/api/jobs', (route) => route.fulfill({ json: queue }))
    await visit(page, '/queue')
    await expect(page.getByRole('region', { name: 'Waiting' })).toContainText('media-store-01')
    await shot(page, 'job-queue')
  })

  test('notifications', async ({ page }) => {
    await visit(page, '/notifications')
    await shot(page, 'notifications')

    // A channel's own page, which replaced the edit dialog and the row's
    // overflow menu: delivery, events, scope, content and its history, each a
    // section opened from `?section=`. Seeded channels: Ops Webhook, Admin
    // Email and Phone Alerts, looked up by name.
    const channelsApi = '/api/notifications/channels'
    const email = await seededIdByName(page, channelsApi, 'Admin Email')
    const webhook = await seededIdByName(page, channelsApi, 'Ops Webhook')
    const ntfy = await seededIdByName(page, channelsApi, 'Phone Alerts')
    await visit(page, `/notifications/channels/${webhook}`)
    await expect(page.locator('.detail-name')).toBeVisible()
    await shot(page, 'notification-channel-detail')

    // Delivery settings, opened for editing.
    for (const [id, name] of [
      [email, 'notification-edit-email'],
      [webhook, 'notification-edit-webhook'],
    ] as const) {
      await visit(page, `/notifications/channels/${id}?section=settings`)
      await page.locator('#acc-body-settings').getByRole('button', { name: 'Edit' }).click()
      await shot(page, name)
    }
    await visit(page, `/notifications/channels/${ntfy}?section=settings`)
    await page.locator('#acc-body-settings').getByRole('button', { name: 'Edit' }).click()
    await shot(page, 'notification-edit-ntfy')

    for (const [section, name] of [
      ['events', 'notifications-events-modal'],
      ['scope', 'notifications-scope-modal'],
    ] as const) {
      await visit(page, `/notifications/channels/${webhook}?section=${section}`)
      await shotOf(
        page
          .locator('.accordion-list > section')
          .filter({ has: page.locator(`#acc-body-${section}`) }),
        name,
      )
    }

    // The email channel's weekly report: when it is sent, and what it says.
    await visit(page, `/notifications/channels/${email}?section=report`)
    const report = page
      .locator('.accordion-list > section')
      .filter({ has: page.locator('#acc-body-report') })
    await shotOf(report, 'notification-summary-report')
    await report.getByRole('button', { name: 'Preview' }).click()
    const mail = page.locator('iframe[title="Email preview"]')
    await expect(mail.contentFrame().getByRole('heading', { name: 'Backups' })).toBeVisible()
    await shotOf(mail, 'summary-report-email', { networkIdle: false })

    // New opens the channel wizard on a page of its own, not a dialog.
    await visit(page, '/notifications/new')
    await expect(page.getByRole('navigation', { name: 'Channel steps' })).toBeVisible()
    await shot(page, 'notifications-wizard-step1')

    await visit(page, '/notifications')
    await page.getByRole('tab', { name: 'History' }).click()
    await settle(page)
    await page.getByText('Backup Failed').first().click()
    await shot(page, 'notifications-history-expanded')
  })

  test('settings pages', async ({ page }) => {
    for (const [path, name] of [
      ['/activity', 'activity'],
      ['/audit-log', 'audit-log'],
      ['/excludes', 'excludes'],
      ['/locations', 'locations'],
      ['/tunnels', 'tunnels'],
      ['/users', 'users'],
      ['/admin/groups', 'groups'],
      ['/admin/roles', 'roles'],
      ['/tokens', 'tokens'],
      ['/profile', 'profile'],
      ['/database-storage', 'database-storage'],
      ['/server-backup', 'server-backup'],
      ['/archives', 'archives-overview'],
      ['/change-password', 'change-password'],
      ['/error?code=500', 'error'],
      ['/no-such-page', 'not-found'],
    ] as const) {
      await visit(page, path)
      await shot(page, name)
    }

    // A seeded user's own page, which replaced the edit dialog: role,
    // groups, repository permissions and password as collapsible sections.
    const usersRes = await page.request.get('/api/users')
    const users = (await usersRes.json()) as Array<{ id: number }>
    await visit(page, `/users/${users[users.length - 1]?.id ?? 1}`)
    await expect(page.locator('.detail-name')).toBeVisible()
    await shot(page, 'user-detail')

    // A restricted API token being created: the permissions it is given, and
    // the one repository it is limited to. Cancelled, so nothing is created.
    await visit(page, '/tokens')
    await page.getByRole('button', { name: 'New' }).first().click()
    await page.locator('#token-name').fill('ci-web')
    await page.locator('#token-scope').selectOption('restricted')
    const repoPermissions = page.getByTestId('admin-token-repo-permissions')
    await expect(repoPermissions).toBeVisible()
    await repoPermissions.getByLabel('View').check()
    await repoPermissions.getByLabel('Backup').check()
    await page.locator('#admin-token-limit-repos').check()
    await page.getByTestId('admin-token-repos').getByLabel('server-daily').check()
    await shotOf(page.locator('.modal-dialog'), 'token-restricted')
    await page.getByRole('button', { name: 'Cancel' }).click()

    // The seeded loopback tunnel's own page: its status, route, settings and
    // Delete, which the tunnels list's rows used to keep in a menu.
    const tunnelsRes = await page.request.get('/api/tunnels')
    const tunnels = (await tunnelsRes.json()) as Array<{ id: number }>
    await visit(page, `/tunnels/${tunnels[0]?.id ?? 1}`)
    await expect(page.locator('.detail-name')).toBeVisible()
    await shot(page, 'tunnel-detail')

    // The seeded restores: one of each outcome, and one waiting for its agent.
    await visit(page, '/activity?category=restores')
    await expect(page.getByTestId('restore-runs')).toBeVisible()
    await shot(page, 'activity-restores')

    // The settings run well past one screen; the docs show all of them open.
    await visit(page, '/system')
    await page.getByRole('button', { name: 'Expand all' }).click()
    await page.getByRole('button', { name: 'Keep history for' }).click()
    await shot(page, 'system', { fullPage: true })

    // The Prometheus section the seed enabled, with its example network.
    const metricsPanel = page
      .locator('.accordion-list > section')
      .filter({ has: page.locator('#acc-body-metrics') })
    await expect(metricsPanel.getByRole('switch', { name: 'Serve /metrics' })).toHaveAttribute(
      'aria-checked',
      'true',
    )
    await expect(page.locator('#metrics-networks')).toHaveValue(/192\.0\.2\.0\/24/)
    await shotOf(metricsPanel, 'system-metrics')

    const ssoPanel = page
      .locator('.accordion-list > section')
      .filter({ has: page.locator('#acc-body-sso') })
    await expect(ssoPanel.getByTestId('sso-mapping').first()).toBeVisible()
    await shotOf(ssoPanel, 'system-sso')

    // The BorgBase section, with the demo stand-in's repositories listed.
    const borgbasePanel = page
      .locator('.accordion-list > section')
      .filter({ has: page.locator('#acc-body-borgbase') })
    await expect(borgbasePanel.getByTestId('borgbase-repo').first()).toBeVisible()
    await shotOf(borgbasePanel, 'system-borgbase')

    // The confirmation a host with no pinned SSH key asks for: the demo
    // container's own sshd at a loopback address the seed did not pin.
    const hostKeyScan = page.getByTestId('ssh-host-key-scan')
    await hostKeyScan.locator('#host-key-host').fill('127.0.0.2')
    await hostKeyScan.getByRole('button', { name: 'Scan key' }).click()
    const hostKeyDialog = page.getByRole('dialog', { name: 'Confirm SSH host key' })
    await expect(hostKeyDialog.getByTestId('host-key-fingerprint')).toHaveText(/^SHA256:/)
    await shotOf(hostKeyDialog, 'ssh-host-key-confirm')
    await hostKeyDialog.getByRole('button', { name: 'Cancel' }).click()
  })

  // The Browser logs tab with what this tab logged: the Server Logs tab's
  // fetch, failed on purpose, and an uncaught error. Both stay inside one
  // page load, which is the log buffer's lifetime.
  test('browser logs', async ({ page }) => {
    await page.route(
      (url) => url.pathname === '/api/logs',
      (route) => route.fulfill({ status: 500, body: 'Internal Server Error' }),
    )
    await visit(page, '/activity')
    const tab = (label: string): Locator =>
      page.getByRole('group', { name: 'Activity type' }).getByRole('button', { name: label })
    await tab('Server Logs').click()
    await expect(page.locator('.empty-state, .error-banner').first()).toBeVisible()
    await page.evaluate(() => {
      setTimeout(() => {
        throw new TypeError("Cannot read properties of undefined (reading 'hostname')")
      }, 0)
    })
    await tab('Browser logs').click()
    const table = page.getByTestId('log-entries')
    await expect(table.getByText('fetchLogs failed')).toBeVisible()
    await expect(table.locator('.log-row-title').getByText(/reading 'hostname'/)).toBeVisible()
    await shot(page, 'activity-browser-logs')
  })
})

test.describe('website', () => {
  // The archive browser in the dark theme, cropped to the two panes, for the
  // website's restore section: a search in the archive list, and a
  // web-server-01 archive opened at the level that holds its etc/ and var/.
  test('restore crop', async ({ browser }) => {
    const context = await browser.newContext({
      viewport: { width: 1280, height: 900 },
      deviceScaleFactor: 2,
      colorScheme: 'dark',
    })
    const page = await context.newPage()
    await loginAsAdmin(page)
    await waitForLiveAgents(page)
    const daily = await seededIdByName(page, '/api/repos', 'server-daily')
    await visit(page, `/repos/${daily}?tab=archives`)
    await flatArchiveList(page)
    await searchArchives(page, 'web-server-01-backup')
    await archiveRows(page).first().click()
    await waitForIndex(page)

    // The demo agent archives a temporary directory, so the interesting
    // folders sit a couple of levels down: open single folders until a level
    // lists more than one entry.
    const rows = page.locator('.archive-browser-layout').getByTestId('browser-entry')
    for (let depth = 0; depth < 5; depth++) {
      // The name has its own element: the row also holds a checkbox and facts.
      const names = (await rows.locator('.browser-row-title').allInnerTexts())
        .map((name) => name.trim())
        .filter((name) => name.length > 0 && name !== '.' && name !== '..')
      if (names.length !== 1) break
      const only = names[0] as string
      await rows.locator('.browser-open').getByText(only, { exact: true }).click()
      await settle(page)
    }
    await shotOfTo(page.locator('.archive-browser-layout').first(), WEBSITE_DIR, 'restore-dark')
    await context.close()
  })

  // The seeded run that was skipped because the nas-media dependency did not
  // answer, with its timeline open, for the website's dependency-hosts section.
  test('dependency skip', async ({ page }) => {
    await loginAsAdmin(page)
    await waitForLiveAgents(page)
    // The skipped run of the schedule that needs nas-media, opened in that
    // schedule's Recent runs.
    const share = await seededIdByName(page, '/api/schedules', 'Media share nightly')
    await openScheduleRunShowing(page, [share], /nas-media/, /Skipped$/)
    const reason = page.locator('.runs-detail').getByText(/nas-media/)
    await expect(reason.first(), 'the seeded skipped run').toBeVisible()
    await reason.first().scrollIntoViewIfNeeded()
    await shotTo(page, WEBSITE_DIR, 'dependency-skip')
  })

  // Every schedule and agent that needs files-01, and where each need comes
  // from, for the website's dependency-hosts section.
  test('dependency used by', async ({ page }) => {
    await loginAsAdmin(page)
    await waitForLiveAgents(page)
    await visitDependencyUsedBy(page, 'files-01')
    await shotTo(page, WEBSITE_DIR, 'dependency-used-by')
  })

  // The responsive UI on a phone and a tablet, for the website's mobile section.
  for (const device of [
    {
      name: 'phone',
      viewport: { width: 390, height: 844 },
      scale: 3,
      path: '/',
      view: 'dashboard',
    },
    {
      name: 'tablet',
      viewport: { width: 820, height: 1180 },
      scale: 2,
      path: '/schedules',
      view: 'schedules',
    },
  ]) {
    test(`${device.name} views`, async ({ browser }) => {
      const context = await browser.newContext({
        viewport: device.viewport,
        deviceScaleFactor: device.scale,
        colorScheme: 'light',
        isMobile: true,
        hasTouch: true,
      })
      const page = await context.newPage()
      await loginAsAdmin(page)
      await waitForLiveAgents(page)
      await visit(page, device.path)
      await shotTo(page, WEBSITE_DIR, `${device.name}-${device.view}`)
      await context.close()
    })
  }
})
