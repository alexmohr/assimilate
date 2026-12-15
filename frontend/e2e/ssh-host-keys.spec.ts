// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { expect, loginAsAdmin, openSettingsSection, test } from './fixtures'

// docs/ssh-host-keys.md: the server logs in over SSH only to a host whose key
// an admin pinned. The seed pins the demo container's own sshd as demo,
// localhost and 127.0.0.1; any other loopback address reaches the same sshd
// unpinned. Each test takes an address of its own, so a rerun against the
// same demo meets a host that is still unpinned.
function unpinnedLoopback(): string {
  const octet = (): number => 1 + Math.floor(Math.random() * 250)
  return `127.${octet()}.${octet()}.${octet()}`
}

test.describe('SSH host keys', () => {
  test('a request to an unpinned host asks for its key and goes through once it is pinned', async ({
    page,
  }) => {
    const host = unpinnedLoopback()
    await loginAsAdmin(page)
    await page.goto('/repos')
    await page.waitForLoadState('networkidle')
    await page.getByRole('button', { name: 'Import' }).click()

    const repoDialog = page.getByRole('dialog', { name: 'Import Repository' })
    await repoDialog.getByPlaceholder('backup.example.com').fill(host)
    await repoDialog.getByRole('button', { name: 'Test Connection' }).click()

    const confirm = page.getByRole('dialog', { name: 'Confirm SSH host key' })
    await expect(confirm).toContainText(`${host}:22`)
    await expect(confirm.getByTestId('host-key-fingerprint')).toHaveText(/^SHA256:\S+$/)
    const pinned = page.waitForRequest(
      (request) =>
        request.method() === 'POST' && new URL(request.url()).pathname === '/api/ssh/host-keys',
    )
    await confirm.getByRole('button', { name: 'Pin key' }).click()
    expect((await pinned).postDataJSON()).toMatchObject({ ssh_host: host, ssh_port: 22 })

    await expect(confirm).toBeHidden()
    await expect(repoDialog.locator('.deploy-result')).toContainText('SSH OK', {
      timeout: 30_000,
    })
  })

  // Power steps log in over SSH in the background, where nobody can confirm a
  // key, so saving them asks for it. media-store-01's machine is seeded to
  // shut down after a backup, over its agent's SSH destination.
  test('saving power settings for an unpinned host asks for its key and saves once it is pinned', async ({
    page,
  }) => {
    const host = unpinnedLoopback()
    await loginAsAdmin(page)
    await page.goto('/agents/media-store-01?tab=settings&section=power')
    await page.waitForLoadState('networkidle')
    const section = page
      .locator('section.edit-block')
      .filter({ has: page.getByText('Agent process', { exact: true }) })

    const setSshHost = async (value: string): Promise<void> => {
      await section.getByRole('button', { name: 'Edit' }).click()
      await section.locator('#power-ssh-host').fill(value)
      await section.getByRole('button', { name: 'Save' }).click()
    }

    await setSshHost(host)
    const confirm = page.getByRole('dialog', { name: 'Confirm SSH host key' })
    await expect(confirm).toContainText(`${host}:22`)
    await confirm.getByRole('button', { name: 'Pin key' }).click()

    await expect(confirm).toBeHidden()
    await expect(section).toContainText(`${host}:22`, { timeout: 30_000 })
    await page.reload()
    await page.waitForLoadState('networkidle')
    await expect(section).toContainText(`${host}:22`)

    // Back to the seeded destination, which runs no sshd: a host that does
    // not answer is left to the power step itself and saves at once.
    await setSshHost('media-store-01')
    await expect(section).toContainText('media-store-01:22', { timeout: 30_000 })
    await expect(confirm).toBeHidden()
  })

  test('cancelling the confirmation keeps the host unpinned', async ({ page }) => {
    const host = unpinnedLoopback()
    await loginAsAdmin(page)
    await page.goto('/system')
    const pane = await openSettingsSection(page, 'SSH public key')
    const scan = pane.getByTestId('ssh-host-key-scan')
    await scan.locator('#host-key-host').fill(host)
    await scan.getByRole('button', { name: 'Scan key' }).click()

    const confirm = page.getByRole('dialog', { name: 'Confirm SSH host key' })
    await expect(confirm.getByTestId('host-key-fingerprint')).toHaveText(/^SHA256:/)
    await confirm.getByRole('button', { name: 'Cancel' }).click()
    await expect(confirm).toBeHidden()

    // Scanning again still finds nothing pinned for it.
    await scan.getByRole('button', { name: 'Scan key' }).click()
    await expect(confirm).toContainText('has no pinned SSH host key')
    await confirm.getByRole('button', { name: 'Pin key' }).click()
    await expect(confirm).toBeHidden()
    await expect(page.locator('.toast').last()).toContainText(`SSH host key of ${host}:22 pinned`)
  })
})
