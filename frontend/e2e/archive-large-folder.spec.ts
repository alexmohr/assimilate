// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { expandAllArchiveGroups, expect, loginAsAdmin, test } from './fixtures'

// The oldest of media-store-01's media-weekly archives holds a folder with
// 1200 files, mnt/media/videos/frames (see start-agent.sh): more than the
// browser lists at once.
test.describe('A folder with more entries than the browser lists at once', () => {
  test('selecting everything takes the whole folder, and Show more lists the rest', async ({
    page,
  }) => {
    await loginAsAdmin(page)
    await page.goto('/repos')
    await page.getByText('media-weekly', { exact: true }).click()
    await page.waitForURL(/\/repos\/\d+/, { waitUntil: 'commit' })
    await page.getByRole('tab', { name: 'Archives', exact: true }).click()
    await expandAllArchiveGroups(page)
    await page
      .locator('.archives-panel')
      .getByTestId('archive-row')
      .filter({ hasText: /media-store-01-backup-/ })
      .last()
      .click()

    const browserPanel = page.locator('.browser-panel').last()
    const rows = browserPanel.getByTestId('browser-entry')
    // The demo backs up a mktemp -d directory under tmp.
    for (const name of ['tmp', /^tmp\./, 'mnt', 'media', 'videos', 'frames']) {
      const folder = rows.getByRole('button', { name, exact: typeof name === 'string' })
      await expect(folder).toBeVisible({ timeout: 120_000 })
      await folder.click()
    }

    await expect(rows).toHaveCount(1000)
    await expect(browserPanel.getByTestId('listing-cut')).toContainText('this folder holds more')

    await browserPanel.getByTestId('pick-all').check()
    const selection = browserPanel.getByTestId('browser-selection')
    await expect(selection).toContainText('1 selected')
    await expect(selection).toContainText(/1.?200 files/)

    await browserPanel.getByTestId('show-more').click()
    await expect(rows).toHaveCount(1200)
    await expect(browserPanel.getByTestId('listing-cut')).toHaveCount(0)
    await expect(browserPanel.getByLabel('Select frame_1200.jpg')).toBeChecked()

    // Everything but one: the entries that were not listed at first stay in.
    await browserPanel.getByLabel('Select frame_0001.jpg').uncheck()
    await expect(selection).toContainText('1199 selected')
  })
})
