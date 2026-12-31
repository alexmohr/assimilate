// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import type { Page } from '@playwright/test'
import { expect, loginAsAdmin, test } from './fixtures'

/** The Location section of the open machine pane. */
function section(page: Page) {
  return page.locator('.edit-block', { hasText: 'Where this machine stands' })
}

/** Chooses a location that exists on the host's own page. */
async function setLocation(page: Page, hostname: string, location: string): Promise<void> {
  await page.goto(`/agents/${hostname}?tab=settings&section=power`)
  await section(page).getByRole('button', { name: 'Edit' }).click()
  await section(page).getByLabel('Location', { exact: true }).selectOption(location)
  await section(page).getByRole('button', { name: 'Save', exact: true }).click()
  await expect(section(page).locator('dd')).toHaveText(location)
}

// The demo's NAS, the machine behind the "localhost" repository host, is in
// Office and web-server-01 is in Frankfurt (seed-demo.sh).
test.describe('Locations', () => {
  test.beforeEach(async ({ page }) => {
    await loginAsAdmin(page)
  })

  test('a host moved to where its copies are has no offsite copy', async ({ page }) => {
    const offsite = page.getByTestId('protection-breakdown').locator('tr[data-rule="offsite_copy"]')
    const sameLocation = 'is in the same location as this host: Office'

    await page.goto('/locations')
    const office = page.locator('tbody tr', { hasText: 'Office' })
    await expect(office).toContainText('localhost')
    await expect(office.getByRole('button', { name: 'Delete' })).toBeDisabled()

    await page.goto('/agents/web-server-01')
    await expect(offsite).toBeVisible()
    await expect(offsite).not.toContainText(sameLocation)

    try {
      await setLocation(page, 'web-server-01', 'Office')
      await page.goto('/agents/web-server-01')
      await expect(offsite).toContainText(sameLocation)
      await expect(offsite).toContainText('0 of 15')
    } finally {
      await setLocation(page, 'web-server-01', 'Frankfurt')
    }
    await page.goto('/agents/web-server-01')
    await expect(offsite).toBeVisible()
    await expect(offsite).not.toContainText(sameLocation)
  })

  test('a location added on a machine joins the list, and goes once unused', async ({ page }) => {
    await page.goto('/agents/unassigned-01?tab=settings&section=power')
    await section(page).getByRole('button', { name: 'Edit' }).click()
    await section(page).getByLabel('Location', { exact: true }).selectOption('Add new location...')
    await section(page).getByLabel('Name of the new location').fill('E2E attic')
    await section(page).getByRole('button', { name: 'Save', exact: true }).click()
    await expect(section(page).locator('dd')).toHaveText('E2E attic')

    await page.goto('/locations')
    const row = page.locator('tbody tr', { hasText: 'E2E attic' })
    await expect(row).toContainText('unassigned-01')
    await row.getByRole('button', { name: 'Rename' }).click()
    await page.locator('#location-name').fill('E2E cellar')
    await page.getByRole('button', { name: 'Save', exact: true }).click()

    await page.goto('/agents/unassigned-01?tab=settings&section=power')
    await expect(section(page).locator('dd')).toHaveText('E2E cellar')
    await setLocation(page, 'unassigned-01', 'Not set')

    await page.goto('/locations')
    const unused = page.locator('tbody tr', { hasText: 'E2E cellar' })
    await unused.getByRole('button', { name: 'Delete' }).click()
    await page.getByRole('dialog').getByRole('button', { name: 'Delete' }).click()
    await expect(unused).toHaveCount(0)
  })
})
