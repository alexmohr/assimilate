// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import type { Locator, Page } from '@playwright/test'
import { expect, loginAsAdmin, openSettingsSection, seededIdByName, test } from './fixtures'

/**
 * A schedule takes each host's files, sets its own, or reads none (see
 * docs/scheduling.md#sources). Each test makes its own paused schedule on
 * db-server-01, so the seeded ones other specs and the screenshots read are
 * never touched.
 */
async function hostId(page: Page, hostname: string): Promise<number> {
  const agents = (await (await page.request.get('/api/agents')).json()) as {
    id: number
    hostname: string
  }[]
  const agent = agents.find((a) => a.hostname === hostname)
  expect(agent, `seed-demo.sh registers ${hostname}`).toBeDefined()
  return agent!.id
}

async function pausedSchedule(
  page: Page,
  name: string,
  extra: Record<string, unknown> = {},
  hostnames: string[] = ['db-server-01'],
): Promise<number> {
  const agentIds: number[] = []
  for (const hostname of hostnames) agentIds.push(await hostId(page, hostname))
  const created = await page.request.post('/api/schedules', {
    data: {
      name,
      agent_ids: agentIds,
      repo_id: await seededIdByName(page, '/api/repos', 'server-daily'),
      cron_expression: '0 3 * * *',
      enabled: false,
      files_mode: 'host',
      keep_daily: 7,
      ...extra,
    },
  })
  expect(created.ok()).toBe(true)
  return ((await created.json()) as { id: number }).id
}

/** Switches a schedule to files of its own and opens them for editing. */
async function editOwnFiles(sources: Locator): Promise<Locator> {
  await sources
    .getByRole('radiogroup', { name: 'Files' })
    .getByRole('radio', { name: 'Own files' })
    .click()
  const own = sources.locator('.own-files')
  await own.getByRole('button', { name: 'Edit' }).click()
  return own
}

/** Saves the open own files, which saves the schedule, and returns what was sent. */
async function saveOwnFiles(page: Page, own: Locator, id: number): Promise<unknown> {
  const [saved] = await Promise.all([
    page.waitForResponse(
      (resp) => resp.url().endsWith(`/api/schedules/${id}`) && resp.request().method() === 'PUT',
    ),
    own.getByRole('button', { name: 'Save' }).click(),
  ])
  expect(saved.ok()).toBe(true)
  return saved.request().postDataJSON()
}

/** Saves the settings page and returns the schedule as the server stored it. */
async function saveChanges(page: Page, id: number): Promise<unknown> {
  const [saved] = await Promise.all([
    page.waitForResponse(
      (resp) => resp.url().endsWith(`/api/schedules/${id}`) && resp.request().method() === 'PUT',
    ),
    page.getByRole('button', { name: 'Save changes' }).click(),
  ])
  expect(saved.ok()).toBe(true)
  return saved.json()
}

test.describe('Schedule sources', () => {
  test('a schedule takes each host files, then sets only /home of its own', async ({ page }) => {
    await loginAsAdmin(page)
    const name = `e2e own files ${Date.now()}`
    const id = await pausedSchedule(page, name)
    try {
      await page.goto(`/schedules/${id}?tab=settings&section=sources`)
      const sources = await openSettingsSection(page, 'Sources')

      // Each host's files: the table shows db-server-01's own paths.
      const files = sources.getByRole('radiogroup', { name: 'Files' })
      await expect(files.getByRole('radio', { name: "Each host's files" })).toHaveAttribute(
        'aria-checked',
        'true',
      )
      const table = sources.locator('.data-table')
      await expect(table).toContainText('/var/lib/postgresql')

      // Own files: the same form as the host's, saved from the section.
      const own = await editOwnFiles(sources)
      // Without paths the form starts at them; the other parts start folded.
      await own.locator('#file-sources-paths').fill('/home')
      await own.getByRole('button', { name: 'Exclude patterns' }).click()
      await own.locator('#file-sources-excludes').fill('*/.cache')
      expect(await saveOwnFiles(page, own, id)).toMatchObject({
        files_mode: 'own',
        backup_sources: ['/home'],
        exclude_patterns_raw: '*/.cache',
      })
      await expect(own.locator('.path-item').first()).toHaveText('/home')
      await expect(table).toContainText("replaces the host's 2")

      // The host's Used by names the schedule with the paths it took.
      await page.goto('/agents/db-server-01?tab=sources&section=used-by')
      const usedBy = await openSettingsSection(page, 'Used by')
      const row = usedBy.locator('tr', { has: page.getByRole('link', { name }) })
      await expect(row).toContainText('/home')
    } finally {
      expect((await page.request.delete(`/api/schedules/${id}`)).ok()).toBe(true)
    }
  })

  // media-store-01 has commands of its own (seed-demo.sh).
  test("own files can keep running the host's commands", async ({ page }) => {
    await loginAsAdmin(page)
    const id = await pausedSchedule(
      page,
      `e2e own files host commands ${Date.now()}`,
      { files_mode: 'own', backup_sources: ['/srv'] },
      ['media-store-01'],
    )
    try {
      await page.goto(`/schedules/${id}?tab=settings&section=sources`)
      const sources = await openSettingsSection(page, 'Sources')
      const warning = sources.getByTestId('unused-host-commands')
      await expect(warning).toContainText('Backup commands of the host will not run')
      const table = sources.locator('.data-table')
      await expect(table).toContainText('None')

      await sources.getByRole('switch', { name: "Also run each host's backup commands" }).click()
      await expect(warning).toHaveCount(0)
      await expect(table).toContainText('2 pre, 1 post')

      expect(await saveChanges(page, id)).toMatchObject({
        files_mode: 'own',
        run_host_commands_with_own_files: true,
      })
    } finally {
      expect((await page.request.delete(`/api/schedules/${id}`)).ok()).toBe(true)
    }
  })

  // Borg never visits a path outside the backup paths, so an include pattern
  // there keeps nothing until it is a backup path itself.
  test('an include pattern outside every backup path can be made one', async ({ page }) => {
    await loginAsAdmin(page)
    const id = await pausedSchedule(page, `e2e include outside ${Date.now()}`)
    try {
      await page.goto(`/schedules/${id}?tab=settings&section=sources`)
      const sources = await openSettingsSection(page, 'Sources')
      const own = await editOwnFiles(sources)
      await own.locator('#file-sources-paths').fill('/home')
      await own.getByRole('button', { name: 'Include patterns' }).click()
      await own.locator('#file-sources-includes').fill('/home/keep\n/srv/outside')

      const warning = own.getByTestId('include-outside-paths')
      await expect(warning).toContainText('/srv/outside is not inside any backup path')
      await warning.getByRole('button', { name: 'Move to backup paths' }).click()
      await expect(warning).toHaveCount(0)

      expect(await saveOwnFiles(page, own, id)).toMatchObject({
        backup_sources: ['/home', '/srv/outside'],
        include_patterns_raw: '/home/keep',
      })
      await expect(own.locator('.disclosure-preview').first()).toHaveText('/home, /srv/outside')
    } finally {
      expect((await page.request.delete(`/api/schedules/${id}`)).ok()).toBe(true)
    }
  })

  // borg for Windows refuses file:stream, so the schedule is not saved with one.
  test('a path that names an alternate data stream is refused on save', async ({ page }) => {
    await loginAsAdmin(page)
    const id = await pausedSchedule(page, `e2e data stream ${Date.now()}`)
    try {
      await page.goto(`/schedules/${id}?tab=settings&section=sources`)
      const sources = await openSettingsSection(page, 'Sources')
      const own = await editOwnFiles(sources)
      await own.locator('#file-sources-paths').fill('C:\\data\\report.txt:notes')
      await own.getByRole('button', { name: 'Save' }).click()

      await expect(
        page.getByText('backup_sources[0] names an alternate data stream').first(),
      ).toBeVisible()
      // The form stays open with the path to correct.
      await expect(own.locator('#file-sources-paths')).toHaveValue('C:\\data\\report.txt:notes')
    } finally {
      expect((await page.request.delete(`/api/schedules/${id}`)).ok()).toBe(true)
    }
  })

  test('a databases-only schedule reads no files', async ({ page }) => {
    await loginAsAdmin(page)
    const id = await pausedSchedule(page, `e2e files off ${Date.now()}`)
    try {
      await page.goto(`/schedules/${id}?tab=settings&section=sources`)
      const sources = await openSettingsSection(page, 'Sources')

      await sources
        .getByRole('radiogroup', { name: 'Files' })
        .getByRole('radio', { name: 'Off' })
        .click()
      await expect(
        sources.getByRole('switch', { name: "Run each host's backup commands" }),
      ).toHaveCount(0)
      await sources.getByRole('switch', { name: 'Databases' }).click()
      await expect(sources.locator('.data-table')).toContainText('database sources')

      expect(await saveChanges(page, id)).toMatchObject({
        files_mode: 'off',
        database_backup_enabled: true,
      })
    } finally {
      expect((await page.request.delete(`/api/schedules/${id}`)).ok()).toBe(true)
    }
  })

  test('own files can give each host its own paths', async ({ page }) => {
    await loginAsAdmin(page)
    const db = await hostId(page, 'db-server-01')
    const web = await hostId(page, 'web-server-01')
    const id = await pausedSchedule(
      page,
      `e2e per-host files ${Date.now()}`,
      { files_mode: 'own', backup_sources: ['/srv'] },
      ['db-server-01', 'web-server-01'],
    )
    try {
      await page.goto(`/schedules/${id}?tab=settings&section=sources`)
      const sources = await openSettingsSection(page, 'Sources')
      await sources.getByRole('switch', { name: 'Different paths per host' }).click()

      const own = sources.locator('.own-files')
      await own.getByRole('button', { name: 'Edit' }).click()
      const perHost = own.getByPlaceholder('Directories to back up, one per line')
      await expect(perHost).toHaveCount(2)
      await perHost.nth(0).fill('/var/lib/postgresql')
      await perHost.nth(1).fill('/var/www')
      const [saved] = await Promise.all([
        page.waitForResponse(
          (resp) =>
            resp.url().endsWith(`/api/schedules/${id}`) && resp.request().method() === 'PUT',
        ),
        own.getByRole('button', { name: 'Save' }).click(),
      ])
      expect(saved.ok()).toBe(true)
      const body = saved.request().postDataJSON() as {
        backup_sources: string[]
        backup_sources_per_agent: { agent_id: number; paths: string[] }[]
      }
      expect(body.backup_sources).toEqual([])
      expect(
        Object.fromEntries(body.backup_sources_per_agent.map((e) => [e.agent_id, e.paths])),
      ).toEqual({ [db]: ['/var/lib/postgresql'], [web]: ['/var/www'] })

      // Each host's row of the table reads its own paths.
      const table = sources.locator('.data-table')
      await expect(table.locator('tr', { hasText: /db-server-01|Primary Database/ })).toContainText(
        '/var/lib/postgresql',
      )
      await expect(
        table.locator('tr', { hasText: /web-server-01|Production Web Server/ }),
      ).toContainText('/var/www')
    } finally {
      expect((await page.request.delete(`/api/schedules/${id}`)).ok()).toBe(true)
    }
  })

  // db-server-01 has domains set up (seed-demo.sh); web-server-01 has none.
  test("a schedule taking VMs names the host that has none, on the schedule's page", async ({
    page,
  }) => {
    await loginAsAdmin(page)
    const id = await pausedSchedule(
      page,
      `e2e vms missing ${Date.now()}`,
      // No files: web-server-01 lists no paths of its own to take.
      { files_mode: 'off', vm_snapshot_enabled: true },
      ['db-server-01', 'web-server-01'],
    )
    try {
      await page.goto(`/schedules/${id}`)
      const warning = page.getByTestId('source-not-set-up-vms')
      await expect(warning).toBeVisible({ timeout: 15_000 })
      await expect(warning).toContainText('No virtual machines will be backed up on 1 host')
      const hosts = warning.getByRole('link')
      await expect(hosts).toHaveCount(1)
      await expect(hosts).toHaveAttribute(
        'href',
        /^\/agents\/web-server-01\?tab=sources&section=vms/,
      )
      await expect(page.getByTestId('source-not-set-up-databases')).toHaveCount(0)
    } finally {
      expect((await page.request.delete(`/api/schedules/${id}`)).ok()).toBe(true)
    }
  })

  // web-server-01 lists no paths (seed-demo.sh). A schedule taking each
  // host's files cannot be created there, but can be moved there so the
  // host's paths are set up afterwards; until then its page says so.
  test("a schedule taking each host's files names a host with no paths", async ({ page }) => {
    await loginAsAdmin(page)
    const web = await hostId(page, 'web-server-01')
    const db = await hostId(page, 'db-server-01')
    const refused = await page.request.post('/api/schedules', {
      data: {
        name: `e2e host files refused ${Date.now()}`,
        agent_ids: [db, web],
        repo_id: await seededIdByName(page, '/api/repos', 'server-daily'),
        cron_expression: '0 3 * * *',
        enabled: false,
        files_mode: 'host',
      },
    })
    expect(refused.status()).toBe(400)

    const id = await pausedSchedule(page, `e2e host files moved ${Date.now()}`)
    try {
      const moved = await page.request.put(`/api/schedules/${id}`, {
        data: { cron_expression: '0 3 * * *', enabled: false, agent_ids: [db, web] },
      })
      expect(moved.ok()).toBe(true)

      await page.goto(`/schedules/${id}`)
      const warning = page.getByTestId('source-not-set-up-files')
      await expect(warning).toBeVisible({ timeout: 15_000 })
      await expect(warning).toContainText('No files will be backed up on 1 host')
      const hosts = warning.getByRole('link')
      await expect(hosts).toHaveCount(1)
      await expect(hosts).toHaveAttribute(
        'href',
        /^\/agents\/web-server-01\?tab=sources&section=files/,
      )
    } finally {
      expect((await page.request.delete(`/api/schedules/${id}`)).ok()).toBe(true)
    }
  })
})
