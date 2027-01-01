// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import type { Page } from '@playwright/test'
import { demoShell, demoSql } from './demoContainer'
import { expect, loginAsAdmin, seededAgentId, seededIdByName, test } from './fixtures'

/** The demo admin's, which `loginAsAdmin` signs in with. */
const ADMIN_PASSWORD = 'admin'

async function archiveNames(page: Page, repoId: number): Promise<string[]> {
  const res = await page.request.get(`/api/repos/${repoId}/archives`)
  const archives = (await res.json()) as { name: string }[]
  return archives.map((archive) => archive.name).sort()
}

async function waitingDeletions(
  page: Page,
  repoId: number,
  state?: 'scheduled' | 'left_waiting',
): Promise<string[]> {
  const res = await page.request.get(`/api/repos/${repoId}/append-only`)
  const status = (await res.json()) as {
    pending_deletions: { archive_name: string; state: string }[]
  }
  return status.pending_deletions
    .filter((pending) => state === undefined || pending.state === state)
    .map((pending) => pending.archive_name)
}

/**
 * Append-only repositories (docs/append-only.md). The demo seeds
 * `vault-offsite` as the only repository of its SSH login (`borg-ao`), turned
 * on through the API the way the settings toggle does it, with four real
 * archives, the deletion of the oldest left waiting, that of the second oldest
 * in its waiting time, and a short maintenance history (`seed-demo.sh`). The
 * tests below use the two up in turn. A second one, `vault-media`, holds real
 * archives, the newest of which was deleted through the agents' key, so it is
 * stopped.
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

    // Maintenance: scheduled, the waiting deletions, and the seeded history.
    await expect(pane.getByRole('heading', { name: 'Pending deletions' })).toBeVisible()
    await expect(pane.getByRole('heading', { name: 'Recent runs' })).toBeVisible()
    await expect(pane).toContainText('Connection closed by remote host')
    await expect(pane).toContainText('Deletion only')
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

  test('waiting deletions are marked, say why and can be called off', async ({ page }) => {
    await loginAsAdmin(page)
    const vault = await seededIdByName(page, '/api/repos', 'vault-offsite')
    await page.goto(`/repos/${vault}?tab=settings&section=append-only`)
    await page.waitForLoadState('networkidle')

    const pending = page.locator('.panel').filter({ hasText: 'Pending deletions' })
    const keep = pending.getByRole('button', { name: /^Keep / })
    await expect(keep).toHaveCount(2)
    await expect(pending.getByText(/^Will be deleted on/)).toBeVisible()

    const [failed] = await waitingDeletions(page, vault, 'left_waiting')
    const [scheduled] = await waitingDeletions(page, vault, 'scheduled')
    await page.goto(`/repos/${vault}?tab=archives&browse=${encodeURIComponent(failed)}`)
    await expect(page.locator('.archive-head-queued')).toHaveText('Removed at next maintenance')
    await expect(page.getByTestId('deletion-waiting-reason')).toContainText(
      'Connection closed by remote host',
    )

    await page.goto(`/repos/${vault}?tab=archives&browse=${encodeURIComponent(scheduled)}`)
    await expect(page.locator('.archive-head-queued')).toContainText('Will be deleted on')
    await page.getByRole('button', { name: 'Archive actions' }).click()
    await page.getByRole('menuitem', { name: 'Keep archive' }).click()
    await expect(page.locator('.archive-head-queued')).toHaveCount(0)
    expect(await waitingDeletions(page, vault)).toEqual([failed])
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
  })

  test('a deleted archive is kept until an admin confirms deleting it now', async ({ page }) => {
    await loginAsAdmin(page)
    const vault = await seededIdByName(page, '/api/repos', 'vault-offsite')
    const [archive] = await archiveNames(page, vault)
    await page.goto(`/repos/${vault}?tab=archives&browse=${encodeURIComponent(archive)}`)

    await page.getByRole('button', { name: 'Archive actions' }).click()
    await page.getByRole('menuitem', { name: 'Delete archive...' }).click()
    await expect(page.locator('.modal-dialog')).toContainText('7 more days')
    await page
      .locator('.modal-footer')
      .getByRole('button', { name: 'Delete archive', exact: true })
      .click()

    await expect(page.locator('.archive-head-queued')).toContainText('Will be deleted on')
    expect(await waitingDeletions(page, vault)).toEqual([archive])
    expect(await archiveNames(page, vault)).toContain(archive)

    // Ending the wait takes the admin's own password.
    await page.getByRole('button', { name: 'Archive actions' }).click()
    await page.getByRole('menuitem', { name: 'Delete now...' }).click()
    const dialog = page.locator('.modal-dialog')
    await dialog.getByLabel('Your password').fill('not-the-password')
    await dialog.getByRole('button', { name: 'Delete now' }).click()
    await expect(dialog).toContainText('incorrect password')
    await dialog.getByLabel('Your password').fill(ADMIN_PASSWORD)
    await dialog.getByRole('button', { name: 'Delete now' }).click()

    // borg really deletes it: it leaves the list without a maintenance run.
    await expect.poll(() => archiveNames(page, vault), { timeout: 60_000 }).not.toContain(archive)
    expect(await waitingDeletions(page, vault)).toEqual([])
    await expect(page.getByTestId('archive-row').filter({ hasText: archive })).toHaveCount(0)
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

  // Stays behind the tests that use the archives of `vault-offsite` up: the
  // accepted archive is kept.
  test('an archive no backup run wrote stops maintenance until it is accepted', async ({
    page,
  }) => {
    test.setTimeout(240_000)
    await loginAsAdmin(page)
    const vault = await seededIdByName(page, '/api/repos', 'vault-offsite')
    const created = await page.request.post('/api/schedules', {
      data: {
        name: `e2e made-up archive ${Date.now()}`,
        agent_ids: [await seededAgentId(page, 'web-server-01')],
        repo_id: vault,
        cron_expression: '0 3 * * *',
        enabled: false,
        files_mode: 'own',
        backup_sources: ['/etc'],
        keep_daily: 7,
      },
    })
    expect(created.ok()).toBe(true)
    const { id } = (await created.json()) as { id: number }
    try {
      // Maintenance has looked at the repository before, and takes what is new
      // since then for what it is: named like the schedule's, but no run's.
      demoSql(
        `UPDATE repo_maintenance SET archives_accepted_at = NOW() - interval '1 day'
         WHERE repo_id = ${vault}`,
      )
      const archive = `web-server-01-s${id}-${new Date().toISOString().slice(0, 19)}`
      demoShell(
        'borg-ao',
        `BORG_PASSPHRASE=demo-passphrase-123 borg create --lock-wait 60 \
           /backup/vault/vault-offsite::${archive} /etc/ssh/ssh_config`,
      )

      await page.goto(`/repos/${vault}?tab=settings&section=append-only`)
      const pane = page.locator('.settings-pane')
      await pane.getByRole('button', { name: 'Run maintenance now' }).click()
      const stopped = pane.getByRole('alert').filter({ hasText: 'Maintenance stopped' })
      await expect(stopped).toContainText('no backup run wrote them', { timeout: 120_000 })
      await expect(stopped).toContainText(archive)
      // Nothing was deleted, so there is nothing to undo.
      await expect(stopped.getByRole('button', { name: 'Undo deletes' })).toHaveCount(0)
      await expect(pane.getByRole('button', { name: 'Run maintenance now' })).toBeDisabled()

      await stopped.getByRole('button', { name: 'Accept and resume' }).click()
      const dialog = page.getByRole('dialog', { name: 'Accept and resume maintenance' })
      await expect(dialog).toContainText('count as backups from now on')
      await dialog.getByRole('button', { name: 'Accept and resume' }).click()

      await expect(page.getByText('Maintenance resumed.')).toBeVisible()
      await expect(stopped).toHaveCount(0)
      await expect(pane.getByRole('button', { name: 'Run maintenance now' })).toBeEnabled()
    } finally {
      await page.request.delete(`/api/schedules/${id}`)
    }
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
