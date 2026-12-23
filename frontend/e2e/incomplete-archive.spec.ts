// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import {
  expandAllArchiveGroups,
  expect,
  loginAsAdmin,
  mockNotificationsApi,
  openSettingsSection,
  opsWebhookWithRules,
  seededIdByName,
  test,
} from './fixtures'

/**
 * A backup whose source went away while borg was reading it
 * (docs/scheduling.md). The demo seeds one such archive beside a complete one
 * in `stale-report-repo`.
 */
test.describe('Incomplete backups', () => {
  test('the archive list marks the incomplete archive only', async ({ page }) => {
    await loginAsAdmin(page)
    const repo = await seededIdByName(page, '/api/repos', 'stale-report-repo')
    await page.goto(`/repos/${repo}?tab=archives`)
    await expandAllArchiveGroups(page)

    const rows = page.getByTestId('archive-row')
    const incomplete = rows.filter({ hasText: 'incomplete:stale-report-01-backup' })
    await expect(incomplete.locator('.archive-row-incomplete')).toHaveText('Incomplete')

    const complete = rows.filter({ hasText: 'stale-report-01-backup-old' })
    await expect(complete).toBeVisible()
    await expect(complete.locator('.archive-row-incomplete')).toHaveCount(0)
  })

  test('a channel can follow incomplete backups apart from other warnings', async ({ page }) => {
    await loginAsAdmin(page)
    await mockNotificationsApi(page, {
      ...opsWebhookWithRules(['backup_warning']),
      deliveries: [],
    })

    await page.goto('/notifications')
    await page.locator('.list-row[data-channel]').first().click()
    const events = await openSettingsSection(page, 'Events')
    const toggle = (event: string) =>
      events
        .locator('.event-item')
        .filter({ has: page.getByText(event, { exact: true }) })
        .getByRole('switch')
    await expect(toggle('Backup warning')).toBeChecked()
    await expect(toggle('Backup incomplete')).not.toBeChecked()
  })
})
