// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { readFile } from 'node:fs/promises'
import { expect, loginAsAdmin, seededIdByName, test } from './fixtures'

/**
 * The server's backup of itself (docs/server-backup.md). The demo seeds the
 * repository `server-self-backup` for it, one finished run and an exported
 * recovery kit (`seed-demo.sh`). The repository has a storage quota it is far
 * from reaching.
 */
const SEEDED_QUOTA = {
  warn_bytes: 8_589_934_592,
  critical_bytes: 10_737_418_240,
  warn_action: 'notify_only',
  critical_action: 'block_backups',
  enabled: true,
}

test.describe('Server backup', () => {
  // In order, because only one server backup runs at a time.
  test.describe.configure({ mode: 'default' })

  test('an admin backs the server up and takes a recovery kit away', async ({ page }) => {
    await loginAsAdmin(page)
    await page.goto('/server-backup')
    await expect(page.getByRole('checkbox', { name: 'server-self-backup' })).toBeChecked()
    await expect(page.getByText('Every chosen repository holds a recent backup')).toBeVisible()

    const runs = page.locator('.panel').filter({ hasText: 'Recent runs' }).locator('tbody tr')
    const before = await runs.count()
    await page.getByRole('button', { name: 'Back up now' }).click()
    await expect(runs).toHaveCount(before + 1)
    await expect(runs.first()).toContainText('OK', { timeout: 60_000 })
    await expect(runs.first()).toContainText('assimilate-server:')

    await page.getByRole('button', { name: 'Export recovery kit' }).click()
    const dialog = page.getByRole('dialog')
    await dialog.getByLabel('Recovery passphrase').fill('correct horse battery')
    await dialog.getByLabel('Repeat passphrase').fill('correct horse battery')
    const downloading = page.waitForEvent('download')
    await dialog.getByRole('button', { name: 'Export kit' }).click()
    const download = await downloading
    expect(download.suggestedFilename()).toMatch(/^assimilate-recovery-kit-.*\.json$/)
    const kit = await readFile(await download.path(), 'utf8')
    expect(JSON.parse(kit)).toMatchObject({ format: 1 })
    expect(kit).not.toContain('demo-passphrase-123')
    await expect(page.getByText('Up to date, exported')).toBeVisible()
  })

  test('a repository over its storage quota is skipped, and the page says why', async ({
    page,
  }) => {
    await loginAsAdmin(page)
    const repo = await seededIdByName(page, '/api/repos', 'server-self-backup')
    const setQuota = async (quota: object): Promise<void> => {
      const saved = await page.request.put(`/api/repos/${repo}/quota`, { data: quota })
      expect(saved.status()).toBe(200)
    }
    const note = page.getByText('Over its storage quota: server backups skip it')
    await setQuota({ ...SEEDED_QUOTA, warn_bytes: null, critical_bytes: 1 })
    try {
      await page.goto('/server-backup')
      await expect(note).toBeVisible()

      const runs = page.locator('.panel').filter({ hasText: 'Recent runs' }).locator('tbody tr')
      const before = await runs.count()
      await page.getByRole('button', { name: 'Back up now' }).click()
      await expect(runs).toHaveCount(before + 1)
      await expect(runs.first()).toContainText('Failed', { timeout: 60_000 })
      await expect(runs.first()).toContainText('skipped: the repository is over its storage quota')
    } finally {
      await setQuota(SEEDED_QUOTA)
    }
    await page.reload()
    await expect(page.getByRole('checkbox', { name: 'server-self-backup' })).toBeChecked()
    await expect(note).toBeHidden()
  })

  test('its archives are not offered for browsing', async ({ page }) => {
    await loginAsAdmin(page)
    const repo = await seededIdByName(page, '/api/repos', 'server-self-backup')
    const status = (await (await page.request.get('/api/server-backup')).json()) as {
      runs: { archive_name: string | null }[]
    }
    const archive = status.runs.find((run) => run.archive_name !== null)?.archive_name
    expect(archive).toBeTruthy()

    const listed = await (await page.request.get(`/api/repos/${repo}/archives`)).text()
    expect(listed).not.toContain('assimilate-server:')
    const files = await page.request.get(
      `/api/repos/${repo}/archives/${encodeURIComponent(archive ?? '')}/contents`,
    )
    expect(files.status()).toBe(403)
  })
})
