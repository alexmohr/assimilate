// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { expect, loginAsAdmin, test } from './fixtures'

declare global {
  interface Window {
    cspViolations?: string[]
  }
}

test('the API reference renders from this origin alone, under the strict CSP', async ({ page }) => {
  await loginAsAdmin(page)
  const origin = new URL(page.url()).origin

  // A page of its own, listened to on its own: the dashboard tab keeps
  // polling in the same context, and its requests must not count here.
  const docs = await page.context().newPage()
  const requests: string[] = []
  const errors: string[] = []
  docs.on('request', (request) => requests.push(request.url()))
  docs.on('console', (message) => {
    if (message.type() === 'error') errors.push(message.text())
  })
  docs.on('pageerror', (error) => errors.push(error.message))
  await docs.addInitScript(() => {
    window.cspViolations = []
    document.addEventListener('securitypolicyviolation', (event) => {
      window.cspViolations?.push(`${event.violatedDirective} ${event.blockedURI}`)
    })
  })

  const response = await docs.goto('/api/docs')
  const csp = response?.headers()['content-security-policy'] ?? ''
  expect(csp).toContain("script-src 'self';")
  expect(csp).not.toMatch(/https?:/)

  await expect(docs.getByText('List all agents.').first()).toBeVisible()
  // "Try" sends requests to this server and no other.
  await expect(docs.getByText(origin, { exact: true }).first()).toBeAttached()
  await docs.waitForLoadState('networkidle')

  const foreign = requests.filter((url) => new URL(url).origin !== origin)
  expect(foreign).toEqual([])
  expect(requests).toContain(`${origin}/api/openapi.json`)
  expect(await docs.evaluate(() => window.cspViolations)).toEqual([])
  expect(errors).toEqual([])
  await docs.close()
})
