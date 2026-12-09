// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { expect, loginAsAdmin, loginAsOperator, seededIdByName, test } from './fixtures'

/**
 * A repository's storage quota can stop its backups, so only an admin sets
 * it and each change is audited. The demo gives "database-hourly" a quota
 * whose critical action disables the schedule - see
 * `.devcontainer/demo/seed-demo.sh`.
 */
const SEEDED_HOURLY_QUOTA = {
  warn_bytes: 5_368_709_120,
  critical_bytes: 8_589_934_592,
  warn_action: 'notify_only',
  critical_action: 'disable_schedule',
  enabled: true,
}

test.describe('Repository storage quota', () => {
  test('an admin change is recorded in the audit log', async ({ page }) => {
    await loginAsAdmin(page)
    const repoId = await seededIdByName(page, '/api/repos', 'database-hourly')

    // Saved with the seeded values, so other tests still see the demo's quota.
    const saved = await page.request.put(`/api/repos/${repoId}/quota`, {
      data: SEEDED_HOURLY_QUOTA,
    })
    expect(saved.status()).toBe(200)

    await page.goto('/audit-log')
    await page.waitForLoadState('networkidle')
    await page.locator('.action-filter').fill('set_repo_quota')
    await page.getByRole('button', { name: 'Apply' }).click()
    const firstRow = page.getByTestId('audit-entries').locator('.log-row').first()
    await expect(firstRow.locator('.log-row-subtitle')).toHaveText('Set repo quota')
    await expect(firstRow.locator('.log-row-title')).toHaveText('admin')
    await expect(firstRow.locator('.log-row-facts')).toContainText(`repo #${repoId}`)
    await firstRow.locator('.log-row-summary').click()
    await expect(firstRow.locator('.detail-pre').first()).toContainText('disable_schedule')
  })

  test('View All Repos reads a quota but may not change it', async ({ page }) => {
    await loginAsOperator(page)
    const repoId = await seededIdByName(page, '/api/repos', 'database-hourly')

    const read = await page.request.get(`/api/repos/${repoId}/quota`)
    expect(read.status()).toBe(200)

    const changed = await page.request.put(`/api/repos/${repoId}/quota`, {
      data: { ...SEEDED_HOURLY_QUOTA, critical_bytes: 1, critical_action: 'block_backups' },
    })
    expect(changed.status()).toBe(403)

    const after = (await (await page.request.get(`/api/repos/${repoId}/quota`)).json()) as {
      critical_action: string
    }
    expect(after.critical_action).toBe('disable_schedule')
  })

  test('an admin cannot save a warning above the critical threshold', async ({ page }) => {
    await loginAsAdmin(page)
    const repoId = await seededIdByName(page, '/api/repos', 'database-hourly')

    const refused = await page.request.put(`/api/repos/${repoId}/quota`, {
      data: { ...SEEDED_HOURLY_QUOTA, warn_bytes: SEEDED_HOURLY_QUOTA.critical_bytes + 1 },
    })
    expect(refused.status()).toBe(400)
    expect(await refused.text()).toContain('must not exceed critical_bytes')

    const after = (await (await page.request.get(`/api/repos/${repoId}/quota`)).json()) as {
      warn_bytes: number
    }
    expect(after.warn_bytes).toBe(SEEDED_HOURLY_QUOTA.warn_bytes)
  })
})
