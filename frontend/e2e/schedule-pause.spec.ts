// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { expect, test } from '@playwright/test'
import { loginAsAdmin, scheduleIdByName } from './fixtures'

// The desktop app's tray pauses schedules through this API; the web UI shows
// the pause and ends it.
test.describe('Schedule pause', () => {
  // No other test may find the schedules paused.
  test.afterEach(async ({ page }) => {
    const resumed = await page.request.delete('/api/schedules/pause')
    expect(resumed.ok()).toBe(true)
  })

  test('is shown wherever schedules are, and ends on Resume', async ({ page }) => {
    await loginAsAdmin(page)
    const id = await scheduleIdByName(page, 'Database dumps')
    const banner = page.getByTestId('schedule-pause')
    await page.goto('/schedules')
    await page.waitForLoadState('networkidle')
    await expect(banner).toHaveCount(0)

    const paused = await page.request.put('/api/schedules/pause', {
      data: { until: new Date(Date.now() + 4 * 3_600_000).toISOString() },
    })
    expect(paused.ok()).toBe(true)

    // Without a reload: the server tells open pages.
    await expect(banner).toContainText('All schedules are paused until')
    for (const path of [`/schedules/${id}`, '/', '/schedules']) {
      await page.goto(path)
      await expect(banner).toBeVisible()
    }

    await banner.getByRole('button', { name: 'Resume' }).click()
    await expect(banner).toHaveCount(0)
    await page.reload()
    await page.waitForLoadState('networkidle')
    await expect(banner).toHaveCount(0)
  })

  test('that is already over is refused', async ({ page }) => {
    await loginAsAdmin(page)
    const refused = await page.request.put('/api/schedules/pause', {
      data: { until: new Date(Date.now() - 60_000).toISOString() },
    })
    expect(refused.status()).toBe(400)
  })
})
