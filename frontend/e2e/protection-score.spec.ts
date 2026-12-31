// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import type { Locator, Page } from '@playwright/test'
import { expect, loginAsAdmin, test } from './fixtures'

/** The breakdown line of one rule on the open host page. */
function rule(page: Page, name: string): Locator {
  return page.getByTestId('protection-breakdown').locator(`tr[data-rule="${name}"]`)
}

// The demo seeds the scores (seed-demo.sh): edge-proxy in dc1 misses nothing,
// stale-report-01 is overdue with a single copy, unassigned-01 has no schedule.
test.describe('Protection score', () => {
  test.beforeEach(async ({ page }) => {
    await loginAsAdmin(page)
  })

  test('the breakdown of a well protected host misses nothing', async ({ page }) => {
    await page.goto('/agents/edge-proxy?domain=dc1.example.com')
    await expect(page.getByTestId('protection-badge')).toHaveText('Protection 100%')
    for (const name of ['recent_backup', 'second_copy', 'offsite_copy', 'append_only_copy']) {
      await expect(rule(page, name)).toContainText('OK')
    }
    await expect(rule(page, 'repository_check')).toContainText('10 of 10')
    await expect(rule(page, 'restore_test')).toContainText('10 of 10')
    await expect(rule(page, 'key_escrow')).toContainText('10 of 10')
    // It has no database, so the rule is not shown at all.
    await expect(rule(page, 'databases')).toHaveCount(0)
    await expect(page.getByRole('link', { name: /^Fix: / })).toHaveCount(0)
  })

  test('each missing point says why and links to the page that fixes it', async ({ page }) => {
    await page.goto('/agents/stale-report-01')
    await expect(rule(page, 'recent_backup')).toContainText('Stale nightly report is overdue')
    await expect(rule(page, 'repository_check')).toContainText('OK')
    await expect(rule(page, 'second_copy')).toContainText('0 of 15')
    await expect(rule(page, 'offsite_copy')).toContainText('S3 storage keeps a copy')
    await page.getByRole('link', { name: 'Fix: Second copy' }).click()
    await expect(page).toHaveURL(/\/schedules\/\d+\?tab=settings&section=targets$/)
    await page.goBack()
    await page.getByRole('link', { name: 'Fix: Append-only copy' }).click()
    await expect(page).toHaveURL(/\/repos\/\d+\?tab=settings&section=append-only$/)
  })

  test('a host without a schedule is sent to make one', async ({ page }) => {
    await page.goto('/agents/unassigned-01')
    await expect(page.getByTestId('protection-badge')).toHaveText('Protection 0%')
    await page.getByRole('link', { name: 'Fix: Recent backup' }).click()
    await expect(page).toHaveURL(/\/schedules\/new\?agent_id=\d+$/)
  })

  test('the host list shows the score and sorts by it', async ({ page }) => {
    await page.goto('/agents')
    const row = page.locator('.list-row[data-hostname="unassigned-01"]')
    await expect(row.getByTestId('protection-badge')).toHaveText('0%')
    await page.getByRole('button', { name: /^Filters/ }).click()
    await page.locator('.sort-controls').getByRole('button', { name: 'Protection' }).click()
    // Rows are sorted within their group. Under "Needs attention" failing hosts
    // come first whatever the sort, so the check reads the offline group.
    const scores = await page
      .locator('.list-group')
      .filter({ has: page.getByRole('heading', { name: 'Offline', exact: true }) })
      .getByTestId('protection-badge')
      .allTextContents()
    const known = scores.map((text) => parseInt(text, 10))
    expect(known.length).toBeGreaterThan(1)
    expect(known).toEqual([...known].sort((a, b) => a - b))
  })

  test('the dashboard lists the lowest scores and reports a low one', async ({ page }) => {
    await page.goto('/')
    const scores = page.locator('#protection-scores')
    await expect(scores.locator('tbody tr').first()).toContainText('0%')
    await scores.getByRole('button', { name: 'Score' }).click()
    await expect(scores.locator('tbody tr').first()).toContainText('100%')
    const finding = page
      .locator('#needs-attention .finding-row')
      .filter({ hasText: 'stale-report-01' })
      .filter({ hasText: 'Protection score' })
    await finding.getByRole('link', { name: 'Open' }).click()
    await expect(page.getByTestId('protection-breakdown')).toBeVisible()
  })
})
