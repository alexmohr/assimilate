// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { expect, loginAsAdmin, test } from './fixtures'

test('the System page links the third-party notices this server serves', async ({ page }) => {
  await loginAsAdmin(page)
  await page.goto('/system')

  // The page opens on Version.
  const link = page.getByRole('link', { name: 'Third-party notices' })
  await expect(link).toBeVisible()

  const response = await page.request.get((await link.getAttribute('href')) ?? '')
  expect(response.ok()).toBe(true)
  expect(response.headers()['content-type']).toContain('text/plain')
  const notices = await response.text()
  expect(notices).toContain('Third-party notices: web UI')
  expect(notices).toMatch(/^vue-router [\d.]+$/m)
  expect(notices).toContain('Permission is hereby granted')
})
