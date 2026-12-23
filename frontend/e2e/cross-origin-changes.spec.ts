// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { createServer } from 'node:http'
import type { AddressInfo } from 'node:net'
import type { Page } from '@playwright/test'
import { expect, loginAsAdmin, test } from './fixtures'

/** Status of `GET /api/auth/me`, asked by the app's own page. */
function sessionStatus(page: Page): Promise<number> {
  return page.evaluate(async () => (await fetch('/api/auth/me')).status)
}

test('a page on another port cannot log the user out, the app itself can', async ({ page }) => {
  await loginAsAdmin(page)
  const server = new URL(page.url())

  // Another port of the same host is the same site, so the browser sends the
  // session cookie along in spite of SameSite=Lax.
  const other = createServer((_, response) => {
    response.setHeader('Content-Type', 'text/html')
    response.end('<h1>Another service</h1>')
  })
  await new Promise<void>((resolve) => other.listen(0, server.hostname, resolve))
  const { port } = other.address() as AddressInfo
  const elsewhere = await page.context().newPage()
  await elsewhere.goto(`${server.protocol}//${server.hostname}:${port}/`)
  const [refused] = await Promise.all([
    elsewhere.waitForResponse((resp) => resp.url().endsWith('/api/auth/logout')),
    elsewhere.evaluate(
      (url) =>
        fetch(url, { method: 'POST', mode: 'no-cors', credentials: 'include' }).then(() => {}),
      `${server.origin}/api/auth/logout`,
    ),
  ])
  expect(refused.status()).toBe(403)
  await elsewhere.close()
  other.closeAllConnections()
  other.close()
  expect(await sessionStatus(page)).toBe(200)

  const own = await page.evaluate(
    async () => (await fetch('/api/auth/logout', { method: 'POST' })).status,
  )
  expect(own).toBe(204)
  expect(await sessionStatus(page)).toBe(401)
})
