// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { expect, loginAsAdmin, openSettingsSection, test } from './fixtures'
import type { Locator, Page } from '@playwright/test'

// docs/ssh-host-keys.md: the server logs in over SSH only to a host whose key
// an admin pinned. The seed pins the demo container's own sshd as demo,
// localhost and 127.0.0.1; any other loopback address reaches the same sshd
// unpinned. Each test takes an address of its own, so a rerun against the
// same demo meets a host that is still unpinned.
function unpinnedLoopback(): string {
  const octet = (): number => 1 + Math.floor(Math.random() * 250)
  return `127.${octet()}.${octet()}.${octet()}`
}

/**
 * The Power & dependencies section labelled `label` of the seeded agent
 * `hostname`, whose machine shuts down over SSH after a backup.
 */
async function powerSection(page: Page, hostname: string, label: string): Promise<Locator> {
  await page.goto(`/agents/${hostname}?tab=settings&section=power`)
  await page.waitForLoadState('networkidle')
  return page.locator('section.edit-block').filter({ has: page.getByText(label, { exact: true }) })
}

/** Confirms the key `host` presents in the dialog a refused save opened. */
async function pinPresentedKey(page: Page, host: string): Promise<void> {
  const confirm = page.getByRole('dialog', { name: 'Confirm SSH host key' })
  await expect(confirm).toContainText(`${host}:22`)
  await confirm.getByRole('button', { name: 'Pin key' }).click()
  await expect(confirm).toBeHidden()
}

/** Waits for the retried save to show `saved`, and for it to survive a reload. */
async function expectSavedAcrossReload(
  page: Page,
  section: Locator,
  saved: string | RegExp,
): Promise<void> {
  await expect(section).toContainText(saved, { timeout: 30_000 })
  await page.reload()
  await page.waitForLoadState('networkidle')
  await expect(section).toContainText(saved)
}

/**
 * Points `hostname`'s SSH destination at `host` with its machine's shutdown
 * switched off, so that turning it on is what logs in there: a destination
 * nothing logs in to saves unchecked. Returns how to put the seeded
 * destination back once shutdown is on again.
 */
async function shutDownThrough(
  page: Page,
  hostname: string,
  host: string,
): Promise<() => Promise<void>> {
  const agent = await (await page.request.get(`/api/agents/${hostname}`)).json()
  const machine = `/api/machines/${agent.machine_id}/power`
  const power = (await (await page.request.get(`/api/machines/${agent.machine_id}`)).json()).power
  const destination = async (ssh_host: string): Promise<void> => {
    const saved = await page.request.put(`/api/agents/${hostname}/process`, {
      data: {
        start_agent_enabled: agent.power.start_agent_enabled,
        stop_agent_after_backup: agent.power.stop_agent_after_backup,
        ssh_host,
        ssh_port: agent.power.ssh_port,
        agent_service_name: agent.power.agent_service_name,
      },
    })
    expect(saved.ok()).toBe(true)
  }
  expect(
    (await page.request.put(machine, { data: { ...power, shutdown_after_backup: false } })).ok(),
  ).toBe(true)
  await destination(host)
  return () => destination(agent.power.ssh_host)
}

/** The seeded agent whose machine's shutdown the test turns on. */
const AGENT = 'web-server-01'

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
    const section = await powerSection(page, 'media-store-01', 'Agent process')

    const setSshHost = async (value: string): Promise<void> => {
      await section.getByRole('button', { name: 'Edit' }).click()
      await section.locator('#power-ssh-host').fill(value)
      await section.getByRole('button', { name: 'Save' }).click()
    }

    await setSshHost(host)
    await pinPresentedKey(page, host)
    await expectSavedAcrossReload(page, section, `${host}:22`)

    // Back to the seeded destination, which runs no sshd: a host that does
    // not answer is left to the power step itself and saves at once.
    await setSshHost('media-store-01')
    await expect(section).toContainText('media-store-01:22', { timeout: 30_000 })
    await expect(page.getByRole('dialog', { name: 'Confirm SSH host key' })).toBeHidden()
  })

  // web-server-01, not media-store-01, so that the two never edit one agent
  // at once.
  test('turning shutdown on through an unpinned host asks for its key and saves once it is pinned', async ({
    page,
  }) => {
    const host = unpinnedLoopback()
    await loginAsAdmin(page)
    const restore = await shutDownThrough(page, AGENT, host)

    const section = await powerSection(page, AGENT, 'Wake and shut down')
    await section.getByRole('button', { name: 'Edit' }).click()
    await section.getByRole('switch', { name: 'Shut down after backup' }).click()
    await section.getByRole('button', { name: 'Save' }).click()
    await pinPresentedKey(page, host)
    await expectSavedAcrossReload(page, section, /Shut down after backup\s*Enabled/)

    await restore()
  })

  // docs/ssh-tunnels.md: a tunnel keeps a key of its own. This one is pinned to
  // a key the demo's sshd does not present, as after a reinstall.
  test('a tunnel whose host key changed shows an error until the new key is accepted', async ({
    page,
  }) => {
    await loginAsAdmin(page)
    const suffix = Date.now()
    const agent = await page.request.post('/api/agents', {
      data: { hostname: `tunnel-key-${suffix}` },
    })
    expect(agent.ok()).toBe(true)
    const agentId = (await agent.json()).agent.id
    const created = await page.request.post('/api/tunnels', {
      data: {
        agent_id: agentId,
        ssh_host: '127.0.0.1',
        ssh_user: 'borg',
        ssh_port: 22,
        tunnel_port: 20_000 + (suffix % 10_000),
        enabled: true,
      },
    })
    expect(created.ok()).toBe(true)
    const tunnel = `/api/tunnels/${(await created.json()).id}`
    try {
      const stale = await page.request.post(`${tunnel}/ssh-host-key`, {
        data: {
          ssh_host: '127.0.0.1',
          ssh_port: 22,
          host_key:
            'ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAINwxkbeQjd0zydveueMhRPJE+cxoP0DNuUcYAwqmOs6S',
        },
      })
      expect(stale.ok()).toBe(true)

      await page.goto(tunnel.replace('/api', ''))
      await expect(page.getByTestId('tunnel-status')).toHaveText('Error', { timeout: 15_000 })
      await expect(page.getByTestId('tunnel-error')).toContainText(
        'SSH host key of 127.0.0.1:22 changed',
      )

      await page.getByRole('button', { name: 'Scan key' }).click()
      const confirm = page.getByRole('dialog', { name: 'SSH host key changed' })
      await expect(confirm.getByTestId('host-key-fingerprint')).toHaveText(/^SHA256:\S+$/)
      await confirm.getByRole('button', { name: 'Pin key' }).click()
      await expect(confirm).toBeHidden()
      await expect(page.getByTestId('tunnel-status')).toHaveText('Connected', { timeout: 15_000 })
    } finally {
      await page.request.delete(tunnel)
      await page.request.delete(`/api/agents/tunnel-key-${suffix}`)
    }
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
