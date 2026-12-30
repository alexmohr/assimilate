// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { expect, loginAsAdmin, test } from './fixtures'

/** Borg 2 repositories (docs/borg-2.md), with the borg 2 of the demo image. */
test.describe('Borg 2 repositories', () => {
  test('a repository created for borg 2 says so and offers only what works with it', async ({
    page,
  }) => {
    const name = `trial-borg2-e2e-${Date.now()}`
    await loginAsAdmin(page)
    await page.goto('/repos')
    await page.getByRole('button', { name: 'New', exact: true }).click()
    const dialog = page.getByRole('dialog')
    await dialog.getByPlaceholder('e.g. inhouse-backups').fill(name)
    await dialog.getByPlaceholder('backup.example.com').fill('demo')
    await dialog.getByPlaceholder('/backup/repos/myhost').fill(`/backup/repos/${name}`)
    await dialog.getByPlaceholder('Repository encryption passphrase').fill('demo-passphrase-123')

    await dialog.getByLabel('Borg version').selectOption('2')
    await expect(dialog).toContainText('Borg 2 is a beta')
    const created = page.waitForResponse(
      (response) =>
        response.url().endsWith('/api/repos/init') && response.request().method() === 'POST',
    )
    await dialog.getByRole('button', { name: 'Create Repo' }).click()
    expect((await created).ok()).toBe(true)

    const row = page.locator('a.list-row').filter({ hasText: name })
    await expect(row).toContainText('borg 2')
    await row.click()
    await expect(page.locator('.detail-header')).toContainText('Borg 2 (experimental)')

    const id = Number(new URL(page.url()).pathname.split('/').pop())
    await page.goto(`/repos/${id}?tab=settings&section=repository`)
    await expect(page.getByRole('region', { name: 'Repository', exact: true })).toContainText(
      'aes256-ocb',
    )
    await expect(page.getByRole('button', { name: 'Tags', exact: true })).toBeVisible()
    await expect(page.getByRole('button', { name: 'Borg console', exact: true })).toHaveCount(0)

    // The server refuses what the page does not offer.
    const refused = await page.request.post(`/api/repos/${id}/exec`, { data: { args: ['list'] } })
    expect(refused.status()).toBe(409)
    expect(await refused.text()).toContain('is not available for borg 2 repositories')

    expect((await page.request.post(`/api/repos/${id}/destroy`)).ok()).toBe(true)
  })
})
