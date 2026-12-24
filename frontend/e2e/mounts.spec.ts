// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import type { Locator, Page } from '@playwright/test'
import { expect, loginAsAdmin, openSeededWebArchive, seededIdByName, test } from './fixtures'
import type { ArchiveMount } from '../src/types/generated'

function mountsPanel(page: Page): Locator {
  return page.getByTestId('mounts-panel')
}

async function openMountDialog(page: Page): Promise<Locator> {
  await openSeededWebArchive(page)
  await page.getByTestId('archive-mount').click()
  const dialog = page.getByRole('dialog', { name: 'Mount archive' })
  await expect(dialog).toBeVisible()
  return dialog
}

test.describe('Mounting archives', () => {
  // The demo's agents run in containers without /dev/fuse, so the request
  // makes the whole trip to the agent and comes back with its reason.
  test('an agent without FUSE says so, and the repository stays free', async ({ page }) => {
    const dialog = await openMountDialog(page)
    // It opens on the machine the archive came from.
    await expect(dialog.getByLabel('Agent').locator('option:checked')).toContainText(
      'Production Web Server',
    )
    // Refused while something else uses the repository, so asked until it is free.
    await expect(async () => {
      if (await dialog.isVisible()) await dialog.getByRole('button', { name: 'Mount' }).click()
      await expect(dialog).not.toBeVisible({ timeout: 3_000 })
    }).toPass({ timeout: 60_000 })

    const failed = mountsPanel(page).locator('.mount-row').filter({ hasText: 'no FUSE' }).first()
    await expect(failed).toContainText('Failed')
    await expect(failed).toContainText('modprobe fuse')
    await expect(mountsPanel(page)).not.toContainText('Backups and maintenance')

    const id = await failed.getAttribute('data-mount-id')
    await failed.getByRole('button', { name: 'Dismiss' }).click()
    await expect(page.locator(`[data-mount-id="${id}"]`)).toHaveCount(0)
  })

  test('a mount point that is not absolute is refused in the dialog', async ({ page }) => {
    const dialog = await openMountDialog(page)
    await dialog.getByLabel('Mount point').fill('srv/mnt')
    await expect(dialog).toContainText('Use an absolute path')
    await expect(dialog.getByRole('button', { name: 'Mount' })).toBeDisabled()
  })

  test('a mounted archive shows on the repository and is unmounted there', async ({ page }) => {
    await loginAsAdmin(page)
    const repoId = await seededIdByName(page, '/api/repos', 'server-daily')
    const mount: ArchiveMount = {
      id: 'e2e-mount',
      repo_id: repoId,
      repo_name: 'server-daily',
      agent_id: 1,
      hostname: 'web-server-01',
      archive_name: 'monday',
      mount_point: `/run/assimilate/mounts/${repoId}/monday`,
      status: 'mounted',
      error_message: null,
      idle_timeout_minutes: 30,
      requested_by: 'admin',
      requested_at: new Date().toISOString(),
    }
    let mounts = [mount]
    await page.route('**/api/mounts', (route) => route.fulfill({ json: mounts }))
    await page.route('**/api/mounts/e2e-mount', (route) => {
      mounts = []
      return route.fulfill({ status: 202 })
    })

    await page.goto(`/repos/${repoId}`)
    await expect(mountsPanel(page)).toContainText(mount.mount_point!)
    await expect(mountsPanel(page)).toContainText('on web-server-01')
    await expect(mountsPanel(page)).toContainText('Backups and maintenance of the repository wait')
    await mountsPanel(page).getByRole('button', { name: 'Unmount' }).click()
    await expect(mountsPanel(page)).toHaveCount(0)
  })
})
