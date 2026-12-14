// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { expect, loginAsAdmin, test } from './fixtures'

/**
 * The server refuses an SSH user, host or repository path that could change
 * how borg runs `ssh` (docs/repositories.md), and the repository dialog shows
 * why. The request is refused before any connection is made, so it runs
 * against the real demo server.
 */

interface InjectedCase {
  field: string
  sshUser: string
  sshHost: string
  error: string
}

const CASES: InjectedCase[] = [
  {
    field: 'SSH user',
    sshUser: '-oProxyCommand=touch /tmp/pwned',
    sshHost: 'nas.example.org',
    error: "ssh_user may only contain letters, digits, '.', '_' and '-'",
  },
  {
    field: 'SSH host',
    sshUser: 'borg',
    sshHost: '-oProxyCommand=touch',
    error: 'ssh_host must be a host name or an IP address',
  },
]

test.describe('Repository address validation', () => {
  for (const injected of CASES) {
    test(`importing a repository refuses an injected ${injected.field}`, async ({ page }) => {
      await loginAsAdmin(page)
      await page.goto('/repos')
      await page.waitForLoadState('networkidle')
      await page.getByRole('button', { name: 'Import' }).click()
      const dialog = page.locator('.modal-dialog')

      await dialog.getByPlaceholder('e.g. inhouse-backups').fill('injected-address')
      await dialog.getByPlaceholder('borg', { exact: true }).fill(injected.sshUser)
      await dialog.getByPlaceholder('backup.example.com').fill(injected.sshHost)
      await dialog.getByPlaceholder('/backup/repos/myhost').fill('/backup/repos/injected')
      await dialog.getByPlaceholder('Repository encryption passphrase').fill('secret')

      const response = page.waitForResponse(
        (r) => r.url().endsWith('/api/repos') && r.request().method() === 'POST',
      )
      await dialog.getByRole('button', { name: 'Import Repo' }).click()

      expect((await response).status()).toBe(400)
      await expect(dialog.locator('.form-error')).toContainText(injected.error)
      await expect(dialog).toBeVisible()
    })
  }
})
