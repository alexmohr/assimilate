// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { expect, loginAsAdmin, scheduleIdByName, test } from './fixtures'

/**
 * A Run now or Retry for a host that is offline is held until the agent
 * reconnects; a scheduled occurrence the host misses is not, and is settled
 * with its reason instead. The seed leaves one of each behind on
 * offline-due-01, which never connects in the demo (see
 * `.devcontainer/demo/seed-demo.sh`), so the pages that show them can be
 * checked without waiting on a real outage.
 */
test.describe('a run queued for an offline host', () => {
  test('the schedule reads Queued and names the host it waits for', async ({ page }) => {
    await loginAsAdmin(page)
    const id = await scheduleIdByName(page, 'Queued run demo')
    await page.goto(`/schedules/${id}`)
    await page.waitForLoadState('networkidle')

    await expect(page.locator('.badge', { hasText: 'Queued' })).toBeVisible()
    await expect(page.locator('.badge', { hasText: 'Running' })).toHaveCount(0)

    const card = page.locator('.live-log-card')
    await expect(card).toContainText('Backup queued')
    await expect(card).toContainText('is offline. The backup starts as soon as it reconnects.')
    await expect(card).not.toContainText('Waiting for progress')
    // Still called off the same way a running backup is.
    await expect(page.getByRole('button', { name: 'Cancel backup' })).toBeVisible()
  })

  test("the offline agent's overview shows the backup queued, not in progress", async ({
    page,
  }) => {
    await loginAsAdmin(page)
    await page.goto('/agents/offline-due-01')
    await page.waitForLoadState('networkidle')

    const card = page.locator('.live-log-card')
    await expect(card).toContainText('Backup queued')
    await expect(card).not.toContainText('Backup in progress')
  })

  test('a scheduled occurrence the host missed is settled as failed, not queued', async ({
    page,
  }) => {
    await loginAsAdmin(page)
    const id = await scheduleIdByName(page, 'Queued run demo')
    await page.goto(`/schedules/${id}`)
    await page.waitForLoadState('networkidle')

    // Only the miss has an outcome: the queued run is still on its way, so the
    // strip leaves it out.
    const runs = page.locator('.runs-section')
    await expect(runs.locator('.run-pill')).toHaveCount(1)
    const detail = runs.locator('.run-detail')
    await expect(detail.locator('.badge', { hasText: 'Failed' })).toBeVisible()
    await expect(detail).toContainText(
      "not run: agent 'offline-due-01' was not connected when the run was due",
    )
    // The one run held for the reconnect is still the one a person queued.
    await expect(page.locator('.live-log-card')).toContainText('Backup queued')
  })
})
