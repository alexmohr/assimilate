// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { expect, loginAsAdmin, seededIdByName, test } from './fixtures'

/**
 * Copies to another repository (docs/offsite-copies.md): set up, change and
 * remove one. It is switched off throughout, so nothing is copied.
 */
test('a repository copy is set up, changed and removed', async ({ page }) => {
  await loginAsAdmin(page)
  const repo = await seededIdByName(page, '/api/repos', 'server-daily')
  await page.goto(`/repos/${repo}?tab=settings&section=repository-copy`)
  const pane = page.locator('.settings-pane')

  await pane.getByLabel('Copy to').selectOption({ label: 'vault-offsite' })
  await pane.getByRole('switch', { name: 'Copy by itself' }).click()
  await pane.getByRole('button', { name: 'Save', exact: true }).click()

  await expect(pane.getByRole('button', { name: 'Copy now' })).toBeEnabled()
  await expect(pane).toContainText('Not scheduled')
  await expect(pane.getByRole('link', { name: 'vault-offsite' })).toBeVisible()

  await page.reload()
  await pane.getByLabel('Alert when behind').fill('12')
  await pane.getByRole('button', { name: 'Save', exact: true }).click()
  await expect(pane.getByRole('button', { name: 'Save', exact: true })).toBeDisabled()
  await page.reload()
  await expect(pane.getByLabel('Alert when behind')).toHaveValue('12')

  await pane.getByRole('button', { name: 'Remove' }).click()
  await page.getByRole('dialog').getByRole('button', { name: 'Remove' }).click()
  await expect(pane.getByRole('button', { name: 'Copy now' })).toHaveCount(0)
})
