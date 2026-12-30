// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import type { Page } from '@playwright/test'
import { expect, loginAsAdmin, seededIdByName, test } from './fixtures'

/** Queues the deletion of the repository's oldest archive, as the seed does. */
async function queueOldestDeletion(page: Page, vault: number): Promise<void> {
  const archives = (await (await page.request.get(`/api/repos/${vault}/archives`)).json()) as {
    name: string
  }[]
  expect(archives.length).toBeGreaterThan(0)
  const oldest = archives.map((a) => a.name).sort()[0]
  const res = await page.request.delete(
    `/api/repos/${vault}/archives/${encodeURIComponent(oldest)}`,
  )
  expect(res.status()).toBe(202)
}

/**
 * Append-only repositories (docs/append-only.md). The demo seeds
 * `vault-offsite` as the only repository of its SSH login (`borg-ao`), turned
 * on through the API the way the settings toggle does it, with one archive
 * deletion queued and a short maintenance history (`seed-demo.sh`). A second
 * one, `vault-media`, holds real archives, the newest of which was deleted
 * through the agents' key, so it is stopped.
 */
test.describe('Append-only repositories', () => {
  test('the settings section shows the keys, the check and the maintenance state', async ({
    page,
  }) => {
    await loginAsAdmin(page)
    const vault = await seededIdByName(page, '/api/repos', 'vault-offsite')
    await page.goto(`/repos/${vault}?tab=settings&section=append-only`)
    await page.waitForLoadState('networkidle')

    const pane = page.locator('.settings-pane')
    // The section the link names is the one open, among the collapsible ones.
    await expect(page.locator('#acc-head-append-only')).toHaveAttribute('aria-expanded', 'true')
    await expect(pane.getByRole('switch', { name: 'Append-only' })).toBeChecked()
    await expect(pane).toContainText('borg-ao@127.0.0.1')

    // The server set both keys up on the host when the seed turned it on.
    await expect(pane.getByRole('heading', { name: 'Set up by Assimilate' })).toBeVisible()
    await expect(pane.getByRole('heading', { name: 'Connection check' })).toBeVisible()

    // Maintenance: scheduled, one queued deletion, and the seeded history.
    await expect(pane.getByRole('heading', { name: 'Pending deletions' })).toBeVisible()
    await expect(pane.getByRole('heading', { name: 'Recent runs' })).toBeVisible()
    await expect(pane).toContainText('Check failed')
    await expect(pane.getByRole('button', { name: 'Run maintenance now' })).toBeEnabled()
  })

  test('the repository is marked as append-only in the list and its header', async ({ page }) => {
    await loginAsAdmin(page)
    await page.goto('/repos')
    await page.waitForLoadState('networkidle')

    const row = page.locator('.repo-row').filter({ hasText: 'vault-offsite' })
    // Named among the facts under the repository's name, not as a badge.
    await expect(row).toContainText('append-only')

    // A repository on a login that is not append-only does not say so.
    const plain = page.locator('.repo-row').filter({ hasText: 'server-daily' })
    await expect(plain).not.toContainText('append-only')
  })

  test('a queued deletion stays in the archive list until maintenance and can be kept', async ({
    page,
  }) => {
    await loginAsAdmin(page)
    const vault = await seededIdByName(page, '/api/repos', 'vault-offsite')
    await page.goto(`/repos/${vault}?tab=settings&section=append-only`)
    await page.waitForLoadState('networkidle')

    const pending = page.locator('.panel').filter({ hasText: 'Pending deletions' })
    await expect(pending.getByRole('button', { name: /^Keep / })).toHaveCount(1)
    await pending.getByRole('button', { name: /^Keep / }).click()
    await expect(pending.getByRole('button', { name: /^Keep / })).toHaveCount(0)

    // Queue it again from the API, as the delete button does, so the seed's
    // state is back for the other tests.
    await queueOldestDeletion(page, vault)
    await page.reload()
    await expect(
      page
        .locator('.panel')
        .filter({ hasText: 'Pending deletions' })
        .getByRole('button', { name: /^Keep / }),
    ).toHaveCount(1)
  })

  test("the line for a Storage Box runs the provider's borg and keeps the relative path", async ({
    page,
  }) => {
    await loginAsAdmin(page)
    const box = await seededIdByName(page, '/api/repos', 'offsite-hetzner')
    const res = await page.request.get(`/api/repos/${box}/append-only`)
    expect(res.status()).toBe(200)
    const body = (await res.json()) as { backup_key: { authorized_keys_line: string } }
    expect(body.backup_key.authorized_keys_line).toContain(
      `command="borg-1.4 serve --append-only --restrict-to-repository './backups/offsite-hetzner'",restrict `,
    )
  })

  test('the switch turns append-only off and on again on the real login', async ({ page }) => {
    await loginAsAdmin(page)
    const vault = await seededIdByName(page, '/api/repos', 'vault-offsite')
    await page.goto(`/repos/${vault}?tab=settings&section=append-only`)
    await page.waitForLoadState('networkidle')

    const pane = page.locator('.settings-pane')
    const toggle = pane.getByRole('switch', { name: 'Append-only' })
    const pending = page.locator('.panel').filter({ hasText: 'Pending deletions' })
    await expect(toggle).toBeChecked()

    // Off is refused while a deletion is queued: nothing would carry it out.
    await toggle.click()
    await expect(pane.getByRole('alert')).toContainText('queued')
    await expect(toggle).toBeChecked()

    // With the queue empty it goes off: the server edits the host's
    // authorized_keys and the maintenance section goes with it.
    await pending.getByRole('button', { name: /^Keep / }).click()
    await expect(pending.getByRole('button', { name: /^Keep / })).toHaveCount(0)
    await toggle.click()
    await expect(toggle).not.toBeChecked()
    await expect(pane.getByRole('heading', { name: 'Recent runs' })).toHaveCount(0)

    // And on again, through the same switch.
    await toggle.click()
    await expect(toggle).toBeChecked()
    await expect(pane.getByRole('heading', { name: 'Recent runs' })).toBeVisible()

    // Queue the deletion again, as the delete button does, so the seed's state
    // is back for the other tests.
    await queueOldestDeletion(page, vault)
  })

  test('maintenance is set to take a storage snapshot, which can be tried', async ({ page }) => {
    await loginAsAdmin(page)
    const vault = await seededIdByName(page, '/api/repos', 'vault-offsite')
    // As the seed does: turning append-only off, as another test does, forgets it.
    const saved = await page.request.put(`/api/repos/${vault}/append-only/maintenance/snapshot`, {
      data: { login: { ssh_host: '127.0.0.1', ssh_port: 22, ssh_user: 'vault-snapshot' } },
    })
    expect(saved.status()).toBe(200)
    await page.goto(`/repos/${vault}?tab=settings&section=append-only`)
    await page.waitForLoadState('networkidle')

    const panel = page.locator('.panel').filter({ hasText: 'Storage snapshot' })
    await expect(panel.getByRole('switch', { name: 'Take a snapshot first' })).toBeChecked()
    await expect(panel.getByLabel('SSH user')).toHaveValue('vault-snapshot')
    await panel.getByRole('button', { name: 'Take a snapshot now' }).click()
    await expect(page.getByText(/Snapshot taken: tank\/vault@assimilate-/)).toBeVisible()

    // The repository's own login would run anything, so it is refused.
    await panel.getByLabel('SSH user').fill('borg-ao')
    await panel.getByRole('button', { name: 'Take a snapshot now' }).click()
    await expect(panel.getByRole('alert')).toContainText('login of its own')
  })

  test('agents can get a certificate for each job in place of the restricted key', async ({
    page,
  }) => {
    await loginAsAdmin(page)
    const vault = await seededIdByName(page, '/api/repos', 'vault-offsite')
    // Another test turns append-only off and on, which goes back to the key.
    const reset = await page.request.put(`/api/repos/${vault}/append-only/certificates`, {
      data: { enabled: false },
    })
    expect(reset.status()).toBe(200)
    await page.goto(`/repos/${vault}?tab=settings&section=append-only`)
    await page.waitForLoadState('networkidle')

    const pane = page.locator('.settings-pane')
    const toggle = pane.getByRole('switch', { name: 'Certificate for each job' })
    await expect(toggle).not.toBeChecked()
    await toggle.click()

    // The host accepted a certificate and then refused the key without one.
    await expect(toggle).toBeChecked()
    await expect(pane.locator('.check-ok')).toHaveCount(3)
    await expect(pane).toContainText('Host refuses the backup key without a certificate')
    await pane.getByRole('button', { name: 'Show the lines' }).click()
    const line = pane.locator('.detail-pre').first()
    await expect(line).toContainText('cert-authority,restrict ssh-ed25519 ')

    // The System page shows the same line.
    const trusted = (await line.textContent())?.trim() ?? ''
    const authority = await page.request.get('/api/system/ssh-certificate-authority')
    expect(await authority.json()).toEqual({ authorized_keys_line: trusted, failed_repos: [] })
  })

  test('the maintenance schedule is validated and saved', async ({ page }) => {
    await loginAsAdmin(page)
    const vault = await seededIdByName(page, '/api/repos', 'vault-offsite')

    const bad = await page.request.put(`/api/repos/${vault}/append-only/maintenance`, {
      data: { cron_expression: 'not a cron', check_before_prune: true },
    })
    expect(bad.status()).toBe(400)

    const before = (await (await page.request.get(`/api/repos/${vault}/append-only`)).json()) as {
      maintenance: { cron_expression: string; check_before_prune: boolean }
    }
    const saved = await page.request.put(`/api/repos/${vault}/append-only/maintenance`, {
      data: { cron_expression: '15 3 * * 1', check_before_prune: false },
    })
    expect(saved.status()).toBe(200)
    const body = (await saved.json()) as {
      enabled: boolean
      maintenance: { cron_expression: string; check_before_prune: boolean }
    }
    expect(body.enabled).toBe(true)
    expect(body.maintenance.cron_expression).toBe('15 3 * * 1')
    expect(body.maintenance.check_before_prune).toBe(false)

    // Put the seeded schedule back for the other tests.
    const restored = await page.request.put(`/api/repos/${vault}/append-only/maintenance`, {
      data: {
        cron_expression: before.maintenance.cron_expression,
        check_before_prune: before.maintenance.check_before_prune,
      },
    })
    expect(restored.status()).toBe(200)
  })

  test('deletes nobody asked for can be undone, and the undo put back', async ({ page }) => {
    // Both run borg on the host, twice each.
    test.setTimeout(240_000)
    await loginAsAdmin(page)
    const vault = await seededIdByName(page, '/api/repos', 'vault-media')
    await page.goto(`/repos/${vault}?tab=settings&section=append-only`)
    const pane = page.locator('.settings-pane')
    const stopped = pane.getByRole('alert').filter({ hasText: 'Maintenance stopped' })
    await expect(stopped).toContainText('media-store-01-masters-')

    // The dialog says what happens before anything does.
    await stopped.getByRole('button', { name: 'Undo deletes' }).click()
    const dialog = page.getByRole('dialog', { name: 'Undo deletes' })
    await expect(dialog).toContainText('goes back to transaction', { timeout: 60_000 })
    await expect(dialog).toContainText('Archives that come back')
    await expect(dialog).toContainText('media-store-01-masters-')
    await expect(dialog).toContainText('No later backup is lost.')
    await dialog.getByRole('button', { name: 'Undo deletes' }).click()

    const undone = pane.locator('.panel').filter({ hasText: 'Undone deletes' })
    await expect(undone.getByRole('button', { name: 'Put back' })).toBeVisible({ timeout: 120_000 })
    await expect(stopped).toHaveCount(0)

    // And put back, which leaves the seed's state for the other tests.
    await undone.getByRole('button', { name: 'Put back' }).click()
    await page
      .getByRole('dialog', { name: 'Put the repository back' })
      .getByRole('button', { name: 'Put back' })
      .click()
    await expect(stopped).toContainText('media-store-01-masters-', { timeout: 120_000 })
    await expect(undone.getByRole('button', { name: 'Put back' })).toHaveCount(0)
  })

  test('a repository that is not append-only offers to turn it on', async ({ page }) => {
    await loginAsAdmin(page)
    const daily = await seededIdByName(page, '/api/repos', 'server-daily')
    await page.goto(`/repos/${daily}?tab=settings&section=append-only`)
    await page.waitForLoadState('networkidle')

    const pane = page.locator('.settings-pane')
    await expect(pane.getByRole('switch', { name: 'Append-only' })).not.toBeChecked()
    // Nothing of the maintenance section exists until it is on.
    await expect(pane.getByRole('heading', { name: 'Recent runs' })).toHaveCount(0)
  })
})
