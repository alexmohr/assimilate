// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { expect, loginAsAdmin, openSettingsSection, test } from './fixtures'
import type { Locator, Page } from '@playwright/test'

/**
 * Single sign-on in the browser. The demo server only talks to a provider
 * at a public address, so no provider can run next to it here: signing in from end
 * to end is covered by the server's own tests (`api/sso/tests.rs`), and these
 * cover the settings and what a user sees on either side of the provider.
 */

async function openSsoPanel(page: Page): Promise<Locator> {
  await loginAsAdmin(page)
  await page.goto('/system')
  const panel = await openSettingsSection(page, 'Single sign-on')
  await expect(panel.locator('#sso-issuer')).toBeVisible({ timeout: 15_000 })
  return panel
}

test('the settings are saved and never show the client secret', async ({ page }) => {
  const panel = await openSsoPanel(page)
  const label = `Company login ${Date.now()}`

  await panel.locator('#sso-issuer').fill('https://id.example.com/application/o/assimilate/')
  await panel.locator('#sso-client-id').fill('assimilate')
  await panel.locator('#sso-client-secret').fill('e2e-client-secret')
  await panel.locator('#sso-button-label').fill(label)
  const [response] = await Promise.all([
    page.waitForResponse(
      (resp) => resp.url().endsWith('/api/system/sso') && resp.request().method() === 'PUT',
    ),
    panel.getByRole('button', { name: 'Save', exact: true }).click(),
  ])
  expect(response.status()).toBe(200)
  expect(await response.text()).not.toContain('e2e-client-secret')

  await page.reload()
  const reloaded = await openSettingsSection(page, 'Single sign-on')
  await expect(reloaded.locator('#sso-button-label')).toHaveValue(label)
  await expect(reloaded.locator('#sso-client-secret')).toHaveValue('')
  await expect(reloaded.locator('#sso-client-secret')).toHaveAttribute('placeholder', /stored/)
})

test('a provider at a private address cannot be turned on', async ({ page }) => {
  const panel = await openSsoPanel(page)

  await panel.getByRole('switch', { name: 'Enable single sign-on' }).click()
  await panel.locator('#sso-issuer').fill('https://127.0.0.1')
  await panel.locator('#sso-client-id').fill('assimilate')
  await panel.locator('#sso-client-secret').fill('e2e-client-secret')
  await panel.getByRole('button', { name: 'Save', exact: true }).click()
  await expect(panel.locator('.form-error')).toBeVisible()

  const options = await page.request.get('/api/auth/sso')
  expect(await options.json()).toEqual({ button_label: null, required: false })
})

test('a refused provider on the own network names the setting that allows it', async ({ page }) => {
  const panel = await openSsoPanel(page)

  await panel.getByRole('switch', { name: 'Enable single sign-on' }).click()
  await panel.locator('#sso-issuer').fill('https://192.168.1.20')
  await panel.locator('#sso-client-id').fill('assimilate')
  await panel.locator('#sso-client-secret').fill('e2e-client-secret')
  await panel.getByRole('button', { name: 'Save', exact: true }).click()
  await expect(panel.locator('.form-error')).toContainText('ASSIMILATE_ALLOW_PRIVATE_ENDPOINTS')
})

test('the login page sends the user to the provider and back to the page they asked for', async ({
  page,
}) => {
  const provider = 'https://id.example.com/authorize?state=e2e'
  await page.route('**/api/auth/sso', (route) =>
    route.fulfill({ json: { button_label: 'Company login', required: true } }),
  )
  await page.route('**/api/auth/sso/login', (route) =>
    route.fulfill({ json: { authorization_url: provider } }),
  )
  await page.route('https://id.example.com/**', (route) =>
    route.fulfill({ contentType: 'text/html', body: '<h1>Provider</h1>' }),
  )

  await page.goto('/login?next=/repos')
  await expect(page.getByText('Only the emergency account can sign in')).toBeVisible()
  const [request] = await Promise.all([
    page.waitForRequest('**/api/auth/sso/login'),
    page.getByRole('button', { name: 'Company login' }).click(),
  ])
  expect(request.postDataJSON()).toEqual({ redirect: '/repos' })
  await expect(page).toHaveURL(provider)
})

test('an answer nobody asked for signs nobody in', async ({ page }) => {
  await page.goto('/api/auth/sso/callback?state=forged&code=forged')

  await expect(page).toHaveURL(/\/login\?sso_error=expired$/)
  await expect(page.getByRole('alert')).toContainText('no longer valid')
  await expect(page.locator('#username')).toBeVisible()
})
