// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { expect, loginAsAdmin, test } from './fixtures'
import type { Page } from '@playwright/test'

/**
 * The seed restarts the server, and the demo agents wait up to a minute before
 * they reconnect, so an agent may not have reported its borg yet when a
 * spec starts. Waits for the report instead of for a page that may have loaded
 * before it.
 */
async function waitForBorgReport(page: Page, hostname: string, state = 'missing'): Promise<void> {
  await expect
    .poll(
      async () => {
        const response = await page.request.get('/api/agents')
        const agents = (await response.json()) as Array<{
          hostname: string
          borg: { state: string } | null
        }>
        return agents.find((agent) => agent.hostname === hostname)?.borg?.state
      },
      { timeout: 120_000, intervals: [2_000] },
    )
    .toBe(state)
}

/**
 * A host whose agent cannot find borg (docs/agents.md#borg-not-installed).
 * The demo's build-runner-01 container sets BORG_BINARY to a path that does
 * not exist, so its agent reports a missing borg when it connects; the other
 * demo agents have borg.
 */
test.describe('Agent without borg', () => {
  test('the hosts list flags the host and its page explains the fix', async ({ page }) => {
    await loginAsAdmin(page)
    await waitForBorgReport(page, 'build-runner-01')

    await page.goto('/agents')
    const row = page.locator('.list-row').filter({ hasText: 'build-runner-01' }).first()
    await expect(row.locator('.entity-issue-chip')).toHaveText('Borg not installed')

    await row.locator('.entity-issue-chip').click()
    const notice = page.getByTestId('borg-notice')
    await expect(notice).toContainText('Borg is not installed on this host')
    await expect(notice).toContainText('BORG_BINARY')
  })

  test('Check again asks the agent to look for borg again', async ({ page }) => {
    await loginAsAdmin(page)
    await waitForBorgReport(page, 'build-runner-01')
    await page.goto('/agents/build-runner-01')

    const request = page.waitForResponse(
      (response) =>
        response.url().endsWith('/api/agents/build-runner-01/check-borg') &&
        response.request().method() === 'POST',
    )
    await page.getByTestId('borg-notice').getByRole('button', { name: 'Check again' }).click()

    expect((await request).status()).toBe(202)
    // The agent answers the same: still missing.
    await expect(page.getByTestId('borg-notice')).toBeVisible()
  })

  test('a borg of an untested version is noted on the page, not in the list', async ({ page }) => {
    await loginAsAdmin(page)
    await waitForBorgReport(page, 'media-store-01', 'available')
    await page.goto('/agents/media-store-01')
    await expect(page.getByTestId('borg-untested')).toContainText('This host has borg 1.2.8.')
    await expect(page.getByTestId('borg-notice')).toHaveCount(0)
  })

  test('a host whose agent has borg shows no warning', async ({ page }) => {
    await loginAsAdmin(page)
    await page.goto('/agents/web-server-01')
    await page.waitForLoadState('networkidle')
    await expect(page.getByText('web-server-01').first()).toBeVisible()
    await expect(page.getByTestId('borg-notice')).toHaveCount(0)
    await expect(page.getByTestId('borg-untested')).toHaveCount(0)
  })
})

/**
 * A repository host whose borg is version 2, which the server's Test
 * Connection reports as unusable. No demo host has a borg 2, so the answer is
 * the one the server gives for it.
 */
test('Test Connection warns about a repository host with borg 2', async ({ page }) => {
  await page.route('**/api/ssh/test-connection', (route) =>
    route.fulfill({
      json: {
        ssh_ok: true,
        borg_installed: true,
        borg_version: 'borg 2.0.0b25',
        error:
          'borg 2.0.0b25 on this host cannot serve repositories to borg 1.x, which Assimilate needs: install borg 1.4 there',
      },
    }),
  )
  await loginAsAdmin(page)
  await page.goto('/repos')
  await page.waitForLoadState('networkidle')
  await page.getByRole('button', { name: 'Import' }).click()

  const dialog = page.getByRole('dialog', { name: 'Import Repository' })
  await dialog.getByPlaceholder('backup.example.com').fill('storage.example.com')
  await dialog.getByRole('button', { name: 'Test Connection' }).click()
  await expect(dialog.getByText('SSH OK, but borg 2.0.0b25 on this host')).toBeVisible()
})
