// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { expect, loginAsAdmin, seededIdByName, test } from './fixtures'

/**
 * Showing a repository's passphrase is audited on the repository, from the
 * address the request came from, and the entry never holds the passphrase.
 * The demo's repositories all use `demo-passphrase-123` - see
 * `.devcontainer/demo/seed-demo.sh`.
 */
test.describe('Audit log', () => {
  test('records a revealed passphrase without the passphrase', async ({ page }) => {
    await loginAsAdmin(page)
    const repoId = await seededIdByName(page, '/api/repos', 'server-daily')

    const revealed = await page.request.get(`/api/repos/${repoId}/passphrase`)
    expect(revealed.status()).toBe(200)

    await page.goto('/audit-log')
    await page.waitForLoadState('networkidle')
    await page.locator('.action-filter').fill('reveal_repo_passphrase')
    await page.getByRole('button', { name: 'Apply' }).click()
    const entry = page.getByTestId('audit-entries').locator('.log-row').first()
    await expect(entry.locator('.log-row-subtitle')).toHaveText('Reveal repo passphrase')
    await expect(entry.locator('.log-row-facts')).toContainText(`repo #${repoId}`)

    await entry.locator('.log-row-summary').click()
    await expect(entry.locator('.audit-ip')).toHaveText(/^[0-9a-f.:]+$/)
    await expect(entry).not.toContainText('demo-passphrase-123')
  })
})
