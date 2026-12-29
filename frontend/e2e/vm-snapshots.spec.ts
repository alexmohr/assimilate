// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { expect, loginAsAdmin, test } from './fixtures'

/**
 * Staging a host's libvirt domains before a backup. db-server-01 is the
 * demo's virtualization host: staging is on, the domains a scan reported are
 * seeded, and its hourly schedule opts in.
 */
test.describe('Virtual machine staging', () => {
  test('the host settings and its domains are listed', async ({ page }) => {
    await loginAsAdmin(page)
    await page.goto('/agents/db-server-01?tab=sources&section=vms')
    await page.waitForLoadState('networkidle')

    const pane = page.locator('.settings-pane')
    await expect(pane).toContainText('/srv/vm-staging')
    await expect(pane).toContainText('7 increments')

    // One row per domain, with the mode the agent decided and what it staged.
    await expect(pane.locator('tbody tr')).toHaveCount(5)
    await expect(pane).toContainText('web01')
    await expect(pane).toContainText('Incremental')
    await expect(pane).toContainText('full + 4 increments')
    await expect(pane).toContainText('Excluded')
  })

  test('the host settings can be edited', async ({ page }) => {
    await loginAsAdmin(page)
    await page.goto('/agents/db-server-01?tab=sources&section=vms')
    await page.waitForLoadState('networkidle')

    const pane = page.locator('.settings-pane')
    await pane.getByRole('button', { name: 'Edit' }).click()
    await expect(page.locator('#vm-staging-dir')).toHaveValue('/srv/vm-staging')

    await page.locator('#vm-full-interval').fill('14')
    await pane.getByRole('button', { name: 'Save' }).click()

    await expect(pane.getByRole('button', { name: 'Edit' })).toBeVisible()
    await expect(pane).toContainText('14 increments')

    await page.reload()
    await page.waitForLoadState('networkidle')
    await expect(page.locator('.settings-pane')).toContainText('14 increments')
  })

  test('a per-domain limit is saved on its own', async ({ page }) => {
    await loginAsAdmin(page)
    await page.goto('/agents/db-server-01?tab=sources&section=vms')
    await page.waitForLoadState('networkidle')

    // An empty limit says, as its placeholder, that it is the host's default.
    const limit = page.getByRole('spinbutton', { name: 'Limit for web01 in GiB' })
    await expect(limit).toHaveValue('')
    await expect(limit).toHaveAttribute('placeholder', 'Host default')

    await limit.fill('300')
    await Promise.all([
      page.waitForResponse(
        (resp) =>
          resp.url().endsWith('/api/agents/db-server-01/vms/web01') &&
          resp.request().method() === 'PUT' &&
          resp.ok(),
      ),
      limit.blur(),
    ])

    await page.reload()
    await page.waitForLoadState('networkidle')
    await expect(page.getByRole('spinbutton', { name: 'Limit for web01 in GiB' })).toHaveValue(
      '300',
    )
  })

  /**
   * The host is shared demo state, so the mode is put back through the API
   * rather than the UI: a failed assertion skips the rest of the test body,
   * and a half-switched host would then break every spec that follows.
   */
  test.describe('selection mode', () => {
    test.afterEach(async ({ page }) => {
      await page.request.put('/api/agents/db-server-01/vm-snapshot', {
        data: {
          selection: 'all',
          staging_dir: '/srv/vm-staging',
          full_interval: 7,
          timeout_seconds: 1800,
          default_limit_bytes: 214748364800,
        },
      })
      // The limit this test sets is demo state too, so it goes back with the
      // mode. Sending no `included` is the behaviour under test: it must
      // leave mail01 undecided rather than deciding for it.
      await page.request.put('/api/agents/db-server-01/vms/mail01', {
        data: { limit_bytes: null },
      })
    })

    test('only-selected drops the domains nobody picked', async ({ page }) => {
      await loginAsAdmin(page)
      await page.goto('/agents/db-server-01?tab=sources&section=vms')
      await page.waitForLoadState('networkidle')

      const pane = page.locator('.settings-pane')
      await expect(pane).toContainText('Every domain except the ones excluded below')

      // mail01 carries no decision either way. Giving it a limit first is the
      // regression this pins: a budget is a cap, not consent, so it must not
      // survive the switch as an opt-in.
      const undecided = page.locator('tbody tr', { hasText: 'mail01' })
      await undecided.locator('input.vm-limit').fill('64')
      await Promise.all([
        page.waitForResponse(
          (resp) =>
            resp.url().endsWith('/api/agents/db-server-01/vms/mail01') &&
            resp.request().method() === 'PUT' &&
            resp.ok(),
        ),
        undecided.locator('input.vm-limit').blur(),
      ])
      await expect(undecided.locator('input.vm-limit')).toHaveValue('64')
      await expect(undecided).toContainText('Offline copy')

      await pane.getByRole('button', { name: 'Edit' }).click()
      await pane.getByRole('radio', { name: 'Only selected' }).click()
      await pane.getByRole('button', { name: 'Save' }).click()
      await expect(pane.getByRole('button', { name: 'Edit' })).toBeVisible()

      await expect(pane).toContainText('Only the domains selected below')
      await expect(undecided, 'setting a limit must not opt an undecided domain in').toContainText(
        'Excluded',
      )
      await expect(
        page.locator('tbody tr', { hasText: 'db01' }),
        'a domain the operator selected is unaffected by the mode',
      ).toContainText('Incremental')

      await page.reload()
      await page.waitForLoadState('networkidle')
      await expect(page.locator('tbody tr', { hasText: 'mail01' })).toContainText('Excluded')
    })
  })

  test('a domain can be snapshotted on demand', async ({ page }) => {
    await loginAsAdmin(page)
    await page.goto('/agents/db-server-01?tab=sources&section=vms')
    await page.waitForLoadState('networkidle')

    // win-ci is excluded from staging, so there is nothing to snapshot.
    const excludedRow = page.locator('tbody tr', { hasText: 'win-ci' })
    await expect(excludedRow.getByRole('button', { name: 'Snapshot' })).toBeDisabled()

    const row = page.locator('tbody tr', { hasText: 'web01' })
    const snapshotButton = row.getByRole('button', { name: 'Snapshot' })
    await expect(snapshotButton).toBeEnabled()

    // The demo agent has no libvirt host behind it, so the round trip is
    // mocked here rather than staging a real domain - the same reason the
    // seed script writes the domain rows directly instead of scanning.
    let requested = false
    await page.route('**/api/agents/db-server-01/vms/web01/snapshot', async (route) => {
      requested = true
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({
          settings: {
            staging_dir: '/srv/vm-staging',
            full_interval: 7,
            timeout_seconds: 1800,
            default_limit_bytes: 214748364800,
            selection: 'all',
          },
          vms: [
            {
              name: 'web01',
              included: true,
              limit_bytes: null,
              effective_limit_bytes: 214748364800,
              state: 'running',
              mode: 'incremental',
              disk_count: 1,
              disk_bytes: 45097156608,
              staged_bytes: 46000000000,
              chain_length: 5,
              last_error: null,
              last_scanned_at: new Date().toISOString(),
              last_staged_at: new Date().toISOString(),
            },
          ],
        }),
      })
    })

    await snapshotButton.click()
    await expect(row).toContainText('full + 5 increments')
    expect(requested).toBe(true)
  })

  test('the restore wizard walks both stages', async ({ page }) => {
    await loginAsAdmin(page)
    await page.goto('/agents/db-server-01?tab=sources&section=vms')
    await page.waitForLoadState('networkidle')

    await page
      .locator('tbody tr', { hasText: 'web01' })
      .getByRole('button', { name: 'Restore' })
      .click()

    const dialog = page.getByRole('dialog')
    await expect(dialog).toContainText('Restore virtual machine')
    // Stage one is borg: the archives this host produced are the points in time.
    await expect(dialog.locator('input[name="vm-restore-archive"]').first()).toBeVisible()
    await dialog.locator('input[name="vm-restore-archive"]').first().check()

    await dialog.getByRole('button', { name: 'Next' }).click()
    // The wizard says exactly where the files land, so stage two is not a guess.
    await expect(dialog).toContainText('/srv/vm-staging/web01')

    await dialog.getByRole('button', { name: 'Next' }).click()
    await expect(page.locator('#vm-restore-name')).toHaveValue('web01-restored')
    await expect(dialog).toContainText('Define the domain, leave it shut off')
  })

  /**
   * db-server-01's policy file names its staging folder and domains; see
   * start-agent.sh. Its agent reports them when it connects.
   */
  test('the host policy says which domains may be staged, and where', async ({ page }) => {
    await loginAsAdmin(page)
    await page.goto('/agents/db-server-01?tab=settings&section=policy')

    const policy = page.getByTestId('host-policy')
    await expect(policy).toContainText('web01, db01, build01, mail01')
    await expect(policy).toContainText('/srv/vm-staging')
    await expect(policy).toContainText('By the agent itself, as root')
  })

  /**
   * The demo's agents run as root, so the answer naming this one is changed
   * on its way to the page.
   */
  test('a host whose agent is not root is built with a command', async ({ page }) => {
    await loginAsAdmin(page)
    await page.route(
      (url) => url.pathname === '/api/agents',
      async (route) => {
        const response = await route.fetch()
        const agents: { hostname: string; host_policy: object | null }[] = await response.json()
        const json = agents.map((agent) =>
          agent.hostname === 'db-server-01'
            ? {
                ...agent,
                host_policy: {
                  ...agent.host_policy,
                  runs_as_root: false,
                  user: 'assimilate',
                  vm_helper: 'ready',
                },
              }
            : agent,
        )
        await route.fulfill({ response, json })
      },
    )
    await page.goto('/agents/db-server-01?tab=sources&section=vms')
    await page
      .locator('tbody tr', { hasText: 'web01' })
      .getByRole('button', { name: 'Restore' })
      .click()

    const dialog = page.getByRole('dialog')
    await dialog.getByRole('switch', { name: 'Restore the files from an archive' }).click()
    await dialog.getByRole('button', { name: 'Next' }).click()
    await page
      .locator('#vm-restore-source')
      .fill('/var/lib/assimilate/restore/srv/vm-staging/web01')
    await dialog.getByRole('button', { name: 'Next' }).click()
    await dialog.getByRole('button', { name: 'Restore', exact: true }).click()

    await expect(page.getByTestId('vm-build-command')).toHaveText(
      'sudo assimilate-agent build-vm' +
        ' --source /var/lib/assimilate/restore/srv/vm-staging/web01' +
        ' --name web01-restored --image-dir /var/lib/libvirt/images',
    )
    await dialog.getByRole('button', { name: 'Done' }).click()
    await expect(dialog).toBeHidden()
  })

  test.describe('on a phone', () => {
    test.use({ viewport: { width: 390, height: 844 } })

    test('each domain folds to its state, size and switch', async ({ page }) => {
      await loginAsAdmin(page)
      await page.goto('/agents/db-server-01?tab=sources&section=vms')
      const row = page.locator('tbody tr', { hasText: 'web01' })
      await expect(row.locator('.fold-preview')).toContainText('Running')
      await expect(row.getByRole('switch', { name: 'Back up web01' })).toBeVisible()

      const limit = row.locator('input.vm-limit')
      await expect(limit).toBeHidden()
      await row.getByRole('button', { name: 'Details of web01' }).click()
      await expect(limit).toBeVisible()
      await expect(row.getByRole('button', { name: 'Restore' })).toBeVisible()
      await row.getByRole('button', { name: 'Details of web01' }).click()
      await expect(limit).toBeHidden()
    })
  })

  test('a schedule takes them from its Sources settings', async ({ page }) => {
    await loginAsAdmin(page)

    // The schedule is found by the flag rather than by clicking a card: the
    // list shows a schedule's name and repository, never its agent's hostname,
    // and the demo gives db-server-01 several schedules of which only the
    // hourly one takes them.
    const schedules = await (await page.request.get('/api/schedules')).json()
    const optedIn = (schedules as { id: number; vm_snapshot_enabled: boolean }[]).find(
      (s) => s.vm_snapshot_enabled,
    )
    expect(optedIn, 'seed-demo.sh seeds one schedule with vm_snapshot_enabled').toBeDefined()

    await page.goto(`/schedules/${optedIn!.id}?tab=settings&section=sources`)
    await page.waitForLoadState('networkidle')

    const pane = page.locator('.settings-pane')
    const optIn = pane.locator('.pane-row', { hasText: 'Virtual machines' })
    await expect(optIn).toBeVisible()
    await expect(optIn.locator('[role="switch"]')).toHaveAttribute('aria-checked', 'true')
  })
})
