// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { expect, loginAsAdmin, test } from './fixtures'

/*
 * A `days` window or `limit` outside its range is refused with a 400 that
 * names the range, instead of becoming a huge query or a database error,
 * while the values the UI sends keep working.
 */
test('out-of-range days and limits are refused, in-range ones served', async ({ page }) => {
  await loginAsAdmin(page)

  for (const path of [
    '/api/stats/trends?days=999999999',
    '/api/stats/storage-trends/by-repo?days=0',
    '/api/stats/activity?days=-7',
    '/api/stats/activity?limit=1001',
    '/api/stats/system-events?limit=-1',
    '/api/notifications/deliveries?limit=100000',
  ]) {
    const response = await page.request.get(path)
    expect(response.status(), path).toBe(400)
    expect(await response.text(), path).toContain('must be between 1 and')
  }

  for (const path of [
    '/api/stats/trends?days=90',
    '/api/stats/storage-trends/by-repo?days=3650',
    '/api/stats/activity?limit=1000',
    '/api/notifications/deliveries?limit=200',
  ]) {
    const response = await page.request.get(path)
    expect(response.status(), path).toBe(200)
  }
})
