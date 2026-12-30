// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { expect, loginAsAdmin, test } from './fixtures'
import type { Locator, Page } from '@playwright/test'

/** Clicks a documentation `?` and checks that the new tab shows its section. */
async function expectOpens(page: Page, link: Locator, url: RegExp, heading: string): Promise<void> {
  const popup = page.waitForEvent('popup')
  await link.click()
  const docs = await popup
  await expect(docs).toHaveURL(url)
  await expect(docs.getByRole('heading', { name: heading }).first()).toBeInViewport()
  await docs.close()
}

test.describe('Documentation links', () => {
  test.beforeEach(async ({ page }) => {
    await loginAsAdmin(page)
  })

  test('the repository dialog opens the guide of the chosen provider', async ({ page }) => {
    await page.goto('/repos')
    await page.locator('.header-actions').getByRole('button', { name: 'New' }).click()
    const dialog = page.getByRole('dialog', { name: 'Create Repository' })
    await dialog.getByPlaceholder('e.g. inhouse-backups').fill('half-filled')
    await dialog.getByLabel('Provider').selectOption({ label: 'BorgBase' })

    await expectOpens(
      page,
      dialog.locator('.field', { hasText: 'Provider' }).locator('.docs-link').first(),
      /\/docs\/provider-guides\/#borgbase$/,
      'BorgBase',
    )

    // The form is still there, with what was typed.
    await expect(dialog.getByPlaceholder('e.g. inhouse-backups')).toHaveValue('half-filled')
  })

  test('a page title and a settings section open their documentation', async ({ page }) => {
    await page.goto('/system')
    await expectOpens(
      page,
      page.locator('.page-header .docs-link'),
      /\/docs\/configuration\/#system-settings$/,
      'System Settings',
    )
    await expectOpens(
      page,
      page.locator('.accordion-bar', { hasText: 'Prometheus metrics' }).locator('.docs-link'),
      /\/docs\/metrics\/$/,
      'Prometheus Metrics',
    )
  })
})
