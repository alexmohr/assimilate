// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { expect, loginAsAdmin, seededIdByName, test } from './fixtures'

/**
 * Offsite copies (docs/offsite-copies.md): set up, change and remove one. The
 * endpoint is a public IP address, so saving needs no lookup. No copy is
 * started, so nothing is sent there.
 */
test('an offsite copy is set up, changed and removed', async ({ page }) => {
  await loginAsAdmin(page)
  const repo = await seededIdByName(page, '/api/repos', 'server-daily')
  await page.goto(`/repos/${repo}?tab=settings&section=offsite`)
  const pane = page.locator('.settings-pane')

  await pane.getByLabel('Endpoint').fill('https://9.9.9.9')
  await pane.getByLabel('Bucket', { exact: true }).fill('backups')
  await pane.getByLabel('Access key ID').fill('AKID')
  await pane.getByLabel('Secret access key').fill('not-a-real-secret')
  await pane.getByRole('switch', { name: 'Scheduled copies' }).click()
  await pane.getByRole('button', { name: 'Save', exact: true }).click()

  await expect(pane.getByRole('button', { name: 'Copy now' })).toBeEnabled()
  await expect(pane).toContainText('Not scheduled')
  await expect(pane.getByLabel('Secret access key')).toHaveValue('')

  // The secret is never sent back, and the settings survive a reload.
  const stored = await page.request.get(`/api/repos/${repo}/offsite-copy`)
  expect(await stored.text()).not.toContain('not-a-real-secret')
  await page.reload()
  await expect(pane.getByLabel('Bucket', { exact: true })).toHaveValue('backups')

  await pane.getByLabel('Endpoint').fill('http://192.168.1.10:9000')
  await pane.getByLabel('Secret access key').fill('not-a-real-secret')
  await pane.getByRole('button', { name: 'Save', exact: true }).click()
  await expect(pane.getByRole('alert')).toContainText('private/reserved')
  await pane.getByRole('button', { name: 'Cancel' }).click()

  await pane.getByRole('button', { name: 'Remove' }).click()
  await page.getByRole('dialog').getByRole('button', { name: 'Remove' }).click()
  await expect(pane.getByRole('button', { name: 'Copy now' })).toHaveCount(0)
})
