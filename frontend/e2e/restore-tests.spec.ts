// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import type { Page } from '@playwright/test'
import { expect, loginAsAdmin, seededIdByName, test } from './fixtures'

const DUAL_TARGET = 'Web server dual-target'

async function openSchedule(page: Page, query = ''): Promise<void> {
  const id = await seededIdByName(page, '/api/schedules', DUAL_TARGET)
  await page.goto(`/schedules/${id}${query}`)
}

// The demo seeds the results (seed-demo.sh): the dual-target schedule passed
// in both of its repositories, and the media store's latest test failed.
test.describe('Restore tests', () => {
  test.beforeEach(async ({ page }) => {
    await loginAsAdmin(page)
  })

  test('a schedule whose tests passed is verified restorable, with the date', async ({ page }) => {
    await openSchedule(page)
    await expect(page.getByTestId('restore-test-badge')).toHaveText(/Verified restorable · .*\d/)
    const rows = page.getByTestId('restore-tests').locator('tbody tr')
    await expect(rows).toHaveCount(2)
    await expect(rows.first()).toContainText('web-server-01')
    await expect(rows.first()).toContainText('50 files verified')
  })

  test('the repository and the host carry the badge too', async ({ page }) => {
    const repoId = await seededIdByName(page, '/api/repos', 'server-daily')
    await page.goto(`/repos/${repoId}`)
    await expect(page.getByTestId('restore-test-badge')).toContainText('Verified restorable')
    await page.goto('/agents/web-server-01')
    await expect(page.getByTestId('restore-test-badge')).toContainText('Verified restorable')
  })

  test('a failed test is red on its host and needs attention', async ({ page }) => {
    await page.goto('/agents/media-store-01')
    await expect(page.getByTestId('restore-test-badge')).toHaveText('Restore test failed')
    await page.goto('/')
    const finding = page
      .locator('#needs-attention .finding-row')
      .filter({ hasText: 'could not extract' })
    await expect(finding).toContainText('media-store-01')
    await finding.getByRole('link', { name: 'Open' }).click()
    await expect(page.getByTestId('restore-tests')).toContainText('Data integrity error')
  })

  test('a test starts on request', async ({ page }) => {
    await page.route('**/api/schedules/*/restore-test', (route) => route.fulfill({ status: 202 }))
    await openSchedule(page)
    await page.getByTestId('restore-tests').getByRole('button', { name: 'Test now' }).click()
    await expect(page.getByText('Restore test started.')).toBeVisible()
  })

  test('the interval is set on the Advanced section', async ({ page }) => {
    await openSchedule(page, '?tab=settings&section=advanced')
    const interval = page.getByLabel('Restore test interval', { exact: true })
    await expect(interval).toHaveValue('30')
    const saved = page.waitForRequest(
      (request) => request.method() === 'PUT' && /\/api\/schedules\/\d+$/.test(request.url()),
    )
    await page.route(/\/api\/schedules\/\d+$/, (route) =>
      route.request().method() === 'PUT' ? route.abort() : route.fallback(),
    )
    await interval.fill('14')
    await page.getByRole('button', { name: 'Save changes' }).click()
    expect((await saved).postDataJSON()).toMatchObject({ restore_test_interval_days: 14 })
  })
})
