// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import type { Page, Response } from '@playwright/test'
import { expect, loginAsAdmin, test } from './fixtures'

declare global {
  interface Window {
    blockedByCsp?: string[]
  }
}

/** What one page asked for and complained about while it was open. */
interface PageRecord {
  requests: string[]
  errors: string[]
}

/**
 * Records every request, console error and uncaught error of `page`, and
 * collects the page's CSP violations into `window.blockedByCsp`. Listens on
 * the page rather than the context, so another tab's polling never counts.
 */
async function record(page: Page): Promise<PageRecord> {
  const seen: PageRecord = { requests: [], errors: [] }
  page.on('request', (request) => seen.requests.push(request.url()))
  page.on('pageerror', (error) => seen.errors.push(error.message))
  page.on('console', (message) => {
    if (message.type() === 'error') seen.errors.push(message.text())
  })
  await page.addInitScript(() => {
    window.blockedByCsp = []
    document.addEventListener('securitypolicyviolation', (event) => {
      window.blockedByCsp?.push(`${event.violatedDirective} ${event.blockedURI}`)
    })
  })
  return seen
}

/** The page's response carries the strict policy and the other hardening headers. */
function expectHardened(response: Response | null): void {
  const headers = response?.headers() ?? {}
  const csp = headers['content-security-policy'] ?? ''
  expect(csp).toContain("script-src 'self';")
  expect(csp).not.toContain("'unsafe-eval'")
  expect(csp).not.toMatch(/https?:/)
  expect(headers['x-content-type-options']).toBe('nosniff')
  expect(headers['referrer-policy']).toBe('no-referrer')
  expect(headers['permissions-policy']).toBeDefined()
}

/** Nothing left the origin, nothing was blocked and nothing failed. */
async function expectCleanLoad(page: Page, seen: PageRecord, origin: string): Promise<void> {
  expect(seen.requests.filter((url) => new URL(url).origin !== origin)).toEqual([])
  expect(await page.evaluate(() => window.blockedByCsp)).toEqual([])
  expect(seen.errors).toEqual([])
}

test('the dashboard loads from this origin alone, under the strict CSP', async ({ page }) => {
  await loginAsAdmin(page)
  const origin = new URL(page.url()).origin

  const app = await page.context().newPage()
  const seen = await record(app)
  const response = await app.goto('/')
  expectHardened(response)

  await expect(app.locator('#app nav.nav')).toBeVisible()
  await app.waitForLoadState('networkidle')
  // The app's own bundle and the theme script came from this origin.
  expect(seen.requests).toContain(`${origin}/theme-init.js`)
  expect(seen.requests.some((url) => url.startsWith(`${origin}/assets/`))).toBe(true)

  await expectCleanLoad(app, seen, origin)
  await app.close()
})

test('a SPA deep link answers with the app under the strict CSP', async ({ page }) => {
  const response = await page.goto('/repos/1')
  expectHardened(response)
  expect(response?.headers()['content-type']).toContain('text/html')
})

test('the docs, with a diagram, load from this origin alone, under the strict CSP', async ({
  page,
}) => {
  const seen = await record(page)

  const response = await page.goto('/docs/architecture/')
  const origin = new URL(page.url()).origin
  expectHardened(response)
  await expect(page.getByRole('heading', { level: 1 })).toBeVisible()
  await page.waitForLoadState('networkidle')

  // The diagram renderer and the theme's scripts are served by the docs
  // site itself; the theme uses system fonts, so no font host is asked.
  expect(seen.requests).toContain(
    `${origin}/docs/assets/external/unpkg.com/mermaid@11/dist/mermaid.min.js`,
  )
  expect(seen.requests).toContain(`${origin}/docs/assets/javascripts/csp/base.js`)
  await expectCleanLoad(page, seen, origin)
})
