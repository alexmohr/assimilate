// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { expect, loginAsAdmin, openSettingsSection, test } from './fixtures'

// The server keeps the key the agents borrow through SSH agent forwarding apart
// from the admin key it logs in to agent hosts with. Both are on the System
// page, and an agent's Deploy SSH key installs the admin one.

test('the System page shows the repository key and the admin key apart', async ({ page }) => {
  await loginAsAdmin(page)
  await page.goto('/system')
  const pane = await openSettingsSection(page, 'SSH public key')

  const repository = pane.getByTestId('ssh-key-repository')
  const admin = pane.getByTestId('ssh-key-admin')
  await expect(repository.getByRole('heading', { name: 'Repository key' })).toBeVisible({
    timeout: 10_000,
  })
  await expect(admin.getByRole('heading', { name: 'Admin key' })).toBeVisible()
  await expect(repository.locator('pre')).toContainText('ssh-ed25519 ')
  await expect(admin.locator('pre')).toContainText(/^ssh-ed25519 \S+ assimilate-admin$/)

  const repositoryKey = await repository.locator('pre').innerText()
  const adminKey = await admin.locator('pre').innerText()
  expect(adminKey.split(' ')[1]).not.toEqual(repositoryKey.split(' ')[1])
  await expect(admin.getByRole('button', { name: 'Copy' })).toBeVisible()
  await expect(admin.getByRole('button', { name: 'Regenerate' })).toBeVisible()
})

test("an agent's Deploy SSH key deploys the admin key", async ({ page }) => {
  let deployed: { path: string; body: unknown } | null = null
  await page.route(
    (url) => url.pathname.startsWith('/api/ssh/deploy-'),
    async (route) => {
      deployed = {
        path: new URL(route.request().url()).pathname,
        body: route.request().postDataJSON(),
      }
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({ success: true, already_deployed: false }),
      })
    },
  )
  await loginAsAdmin(page)

  await page.goto('/agents/web-server-01')
  await page.getByRole('button', { name: 'More agent actions' }).click()
  await page.locator('.overflow-menu-item').filter({ hasText: 'Deploy SSH key' }).click()

  const dialog = page.getByRole('dialog', { name: 'Deploy SSH key' })
  await expect(dialog).toContainText('admin SSH key')
  await dialog.locator('input[type="password"]').fill('secret')
  await dialog.getByRole('button', { name: 'Deploy Key' }).click()

  await expect(dialog).toContainText('Key deployed successfully')
  expect(deployed).toMatchObject({
    path: '/api/ssh/deploy-admin-key',
    body: { ssh_host: 'web-server-01', password: 'secret' },
  })
})
