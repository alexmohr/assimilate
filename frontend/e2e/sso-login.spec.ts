// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { expect, loginAs, openSettingsSection, test } from './fixtures'
import type { Page } from '@playwright/test'

/**
 * Signing in through a real provider. Both the provider and the server used
 * here come from `.devcontainer/demo/docker-compose.sso.yml`: the demo server
 * may not reach a provider on its own network, and `sso.spec.ts` checks that.
 */

const SERVER = process.env.E2E_SSO_BASE_URL || 'http://localhost:8081'

// As in docker-compose.sso.yml.
const ADMIN_PASSWORD = 'e2e-admin-password'
const ISSUER = 'https://sso-provider:9443'
const CLIENT_ID = 'assimilate-e2e'
const CLIENT_SECRET = 'e2e-+ %:/'
const PROVIDER_GROUP = 'e2e-operators'

test.use({
  baseURL: SERVER,
  // Lets this browser open the provider's page. The server does check the certificate.
  ignoreHTTPSErrors: true,
})

/** Sets the public URL, which the redirect URI at the provider is made from. */
async function setPublicUrl(page: Page): Promise<void> {
  const current = await page.request.get('/api/system/settings')
  const saved = await page.request.put('/api/system/settings', {
    data: { ...(await current.json()), public_url: SERVER },
  })
  expect(saved.status()).toBe(200)
}

/** Turns single sign-on on, with new accounts allowed and the provider's group made operators. */
async function enableSso(page: Page, buttonLabel: string): Promise<void> {
  await page.goto('/system')
  const panel = await openSettingsSection(page, 'Single sign-on')
  await expect(panel.locator('.sso-redirect-uri')).toHaveText(`${SERVER}/api/auth/sso/callback`)

  // A retry finds what the first attempt saved.
  for (const name of ['Enable single sign-on', 'Create accounts automatically']) {
    const toggle = panel.getByRole('switch', { name })
    if ((await toggle.getAttribute('aria-checked')) !== 'true') await toggle.click()
    await expect(toggle).toHaveAttribute('aria-checked', 'true')
  }
  await panel.locator('#sso-issuer').fill(ISSUER)
  await panel.locator('#sso-client-id').fill(CLIENT_ID)
  await panel.locator('#sso-client-secret').fill(CLIENT_SECRET)
  await panel.locator('#sso-button-label').fill(buttonLabel)
  await panel.locator('#sso-groups-claim').fill('groups')
  if ((await panel.getByTestId('sso-mapping').count()) === 0) {
    await panel.getByRole('button', { name: 'Add mapping' }).click()
  }
  await panel.getByLabel('Provider group 1').fill(PROVIDER_GROUP)
  await panel.getByLabel('Role or group 1').selectOption({ label: 'Role: operator' })

  const [response] = await Promise.all([
    page.waitForResponse(
      (resp) => resp.url().endsWith('/api/system/sso') && resp.request().method() === 'PUT',
    ),
    panel.getByRole('button', { name: 'Save', exact: true }).click(),
  ])
  expect(response.status(), await response.text()).toBe(200)
}

/**
 * Deletes the session. Leaves the page first: one that is still loading would be
 * told that it is signed out and go to `/login` by itself, which aborts the
 * navigation that follows here.
 */
async function signOut(page: Page): Promise<void> {
  await page.goto('about:blank')
  await page.context().clearCookies()
}

test('a user signs in through the provider and gets the role of their group there', async ({
  page,
}) => {
  const username = `erin-${Date.now()}`
  const buttonLabel = `Company login ${Date.now()}`

  await loginAs(page, 'admin', ADMIN_PASSWORD)
  await setPublicUrl(page)
  await enableSso(page, buttonLabel)
  await signOut(page)

  await page.goto('/login?next=/repos')
  await page.getByRole('button', { name: buttonLabel }).click()
  await expect(page.getByRole('heading', { name: 'Test provider' })).toBeVisible()
  await page.getByLabel('Username').fill(username)
  await page.getByRole('button', { name: 'Sign in' }).click()

  await expect(page).toHaveURL(`${SERVER}/repos`)
  // Every new account is a viewer; the group adds the other role.
  const me = await page.request.get('/api/auth/me')
  expect(await me.json()).toMatchObject({ username, role: 'operator,viewer' })

  await signOut(page)
  await loginAs(page, 'admin', ADMIN_PASSWORD)
  await page.goto('/audit-log')
  await page.locator('.action-filter').fill('provision_sso_user')
  await page.getByRole('button', { name: 'Apply' }).click()
  const entry = page.getByTestId('audit-entries').locator('.log-row').first()
  await expect(entry).toContainText(username)
})
