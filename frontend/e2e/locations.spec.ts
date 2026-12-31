// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import type { Page } from '@playwright/test'
import { expect, loginAsAdmin, test } from './fixtures'

/** The Location section of the open machine pane. */
function section(page: Page) {
  return page.locator('.edit-block', { hasText: 'Where this machine stands' })
}

// The demo's NAS, the machine behind the "localhost" repository host, is in
// Office and web-server-01 is in Frankfurt (seed-demo.sh).
test.describe('Locations', () => {
  test.beforeEach(async ({ page }) => {
    await loginAsAdmin(page)
  })

  test('a copy in another location makes the host offsite', async ({ page }) => {
    await page.goto('/agents/web-server-01')
    const rule = page.getByTestId('protection-breakdown').locator('tr[data-rule="offsite_copy"]')
    await expect(rule).toContainText('is in Office, this host is in Frankfurt')
    await expect(rule).toContainText('15 of 15')

    await page.goto('/locations')
    const office = page.locator('tbody tr', { hasText: 'Office' })
    await expect(office).toContainText('localhost')
    await expect(office.getByRole('button', { name: 'Delete' })).toBeDisabled()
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
    await section(page).getByRole('button', { name: 'Edit' }).click()
    await section(page).getByLabel('Location', { exact: true }).selectOption('Not set')
    await section(page).getByRole('button', { name: 'Save', exact: true }).click()
    await expect(section(page).locator('dd')).toHaveText('Not set')

    await page.goto('/locations')
    const unused = page.locator('tbody tr', { hasText: 'E2E cellar' })
    await unused.getByRole('button', { name: 'Delete' }).click()
    await page.getByRole('dialog').getByRole('button', { name: 'Delete' }).click()
    await expect(unused).toHaveCount(0)
  })
})
