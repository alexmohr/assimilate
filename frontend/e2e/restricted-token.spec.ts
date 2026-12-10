// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { expect, loginAsAdmin, test } from './fixtures'

test('admin creates a token restricted to one repository and it reaches nothing else', async ({
  page,
  request,
}) => {
  await loginAsAdmin(page)

  await page.goto('/tokens')
  await page.getByRole('button', { name: 'New' }).first().click()
  const name = `e2e-restricted-${Date.now()}`
  await page.locator('#token-name').fill(name)
  await page.locator('#token-scope').selectOption('restricted')

  const repoPermissions = page.getByTestId('admin-token-repo-permissions')
  await expect(repoPermissions).toBeVisible({ timeout: 10_000 })
  await repoPermissions.getByLabel('View').check()
  await repoPermissions.getByLabel('Backup').check()
  await page.locator('#admin-token-limit-repos').check()
  await page.getByTestId('admin-token-repos').getByLabel('server-daily').check()
  await page.locator('#admin-token-expiry').selectOption('30d')

  const [created] = await Promise.all([
    page.waitForResponse(
      (resp) =>
        resp.url().endsWith('/api/tokens') &&
        resp.request().method() === 'POST' &&
        resp.status() === 200,
    ),
    page.getByRole('button', { name: 'Create', exact: true }).click(),
  ])
  const { token: createdToken } = (await created.json()) as {
    token: { id: number; expires_at: string | null; permissions: { repo_ids: number[] } }
  }
  expect(createdToken.expires_at).not.toBeNull()
  expect(createdToken.permissions.repo_ids).toHaveLength(1)
  const token = (await page.locator('.token-text').textContent())?.trim() ?? ''
  expect(token).toMatch(/^[0-9a-f]{64}$/)
  await page.getByRole('button', { name: 'Done' }).click()

  // The list marks it and says what it holds.
  const row = page.locator('tbody tr', { hasText: name })
  await expect(row.locator('.badge')).toHaveText('Restricted')
  await expect(row).toContainText('View, Backup on 1 repository')

  // `request` carries no session cookie: only the token authenticates it.
  const auth = { headers: { Authorization: `Bearer ${token}` } }
  const repos = await request.get('/api/repos', auth)
  expect(repos.status()).toBe(200)
  const names = ((await repos.json()) as { name: string }[]).map((repo) => repo.name)
  expect(names).toEqual(['server-daily'])

  // Its owner is an admin; the token is not, and cannot mint itself another.
  expect((await request.get('/api/users', auth)).status()).toBe(403)
  expect(
    (await request.post('/api/tokens', { ...auth, data: { name: 'escalate' } })).status(),
  ).toBe(403)

  // Leave the demo's token list as the seed made it.
  const removed = await page.request.delete(`/api/tokens/${createdToken.id}`)
  expect(removed.status()).toBe(200)
})
