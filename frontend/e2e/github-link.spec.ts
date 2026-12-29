// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { expect, loginAsAdmin, test } from './fixtures'

const REPOSITORY_URL = 'https://github.com/alexmohr/assimilate'

test('the sidebar GitHub button opens the project page in a new tab', async ({ page }) => {
  // Answered here, so the test does not depend on reaching github.com.
  await page
    .context()
    .route(REPOSITORY_URL, (route) =>
      route.fulfill({ contentType: 'text/html', body: '<h1>Project page</h1>' }),
    )
  await loginAsAdmin(page)

  const opened = page.waitForEvent('popup')
  await page.getByRole('link', { name: 'GitHub', exact: true }).click()
  const project = await opened

  await expect(project.getByRole('heading', { name: 'Project page' })).toBeVisible()
  expect(project.url()).toBe(REPOSITORY_URL)
})
