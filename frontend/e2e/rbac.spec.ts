// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import {
  adminRoutes,
  expect,
  loginAsAdmin,
  loginAsOperator,
  loginAsViewer,
  seededIdByName,
  test,
  verifyRedirectFromAdminRoutes,
} from './fixtures'

test.describe('RBAC - operator permissions', () => {
  test('operator can view hosts, repositories, and schedules', async ({ page }) => {
    await loginAsOperator(page)

    await page.goto('/agents')
    await page.waitForLoadState('networkidle')
    await expect(page).toHaveURL(/\/agents/)

    await page.goto('/repos')
    await page.waitForLoadState('networkidle')
    await expect(page).toHaveURL(/\/repos/)

    await page.goto('/schedules')
    await page.waitForLoadState('networkidle')
    await expect(page).toHaveURL(/\/schedules/)
  })

  // login-role.spec.ts covers the equivalent viewer-role redirect scenario, so
  // only the operator role (untested elsewhere) is checked here.
  test('operator is redirected away from admin routes', async ({ page }) => {
    await loginAsOperator(page)
    await verifyRedirectFromAdminRoutes(page, ['/users', ...adminRoutes])
  })
})

test.describe('RBAC - viewer permissions', () => {
  test('viewer can view the dashboard and hosts list', async ({ page }) => {
    await loginAsViewer(page)

    await page.goto('/')
    await page.waitForLoadState('networkidle')
    await expect(page).not.toHaveURL(/\/login/)

    await page.goto('/agents')
    await page.waitForLoadState('networkidle')
    await expect(page).toHaveURL(/\/agents/)
  })
})

test.describe('RBAC - repository grants decide what a viewer sees', () => {
  test('a viewer sees only the repository they may read, and nothing behind the others', async ({
    page,
  }) => {
    // The demo grants viewer1 can_view on server-daily alone.
    await loginAsAdmin(page)
    const hiddenRepoId = await seededIdByName(page, '/api/repos', 'database-hourly')
    await page.context().clearCookies()

    await loginAsViewer(page)
    await page.goto('/repos')
    await page.waitForLoadState('networkidle')
    await expect(page.getByText('server-daily', { exact: true }).first()).toBeVisible()
    await expect(page.getByText('database-hourly', { exact: true })).toHaveCount(0)

    const repos = (await (await page.request.get('/api/repos')).json()) as { name: string }[]
    expect(repos.map((repo) => repo.name)).toEqual(['server-daily'])

    // A repository the viewer may not read answers like one that does not exist.
    expect((await page.request.get(`/api/repos/${hiddenRepoId}`)).status()).toBe(404)
    const activity = (await (await page.request.get('/api/stats/activity?limit=200')).json()) as {
      target_name: string
    }[]
    expect(activity.every((row) => row.target_name === 'server-daily')).toBe(true)
  })
})

test.describe('RBAC - a viewer sees only the dependencies of what they see', () => {
  test('lists files-01, needed by server-daily, but not nas-media, which only another schedule needs', async ({
    page,
  }) => {
    // files-01 is required by the repository host server-daily lives on;
    // nas-media only by "Media share nightly", into media-weekly.
    await loginAsAdmin(page)
    const hiddenId = await seededIdByName(page, '/api/dependency-hosts', 'nas-media')
    await page.context().clearCookies()

    await loginAsViewer(page)
    await page.goto('/dependencies')
    const rows = page.locator('[data-testid="dependency-row"]')
    await rows.filter({ hasText: 'files-01' }).first().waitFor()
    await expect(rows.filter({ hasText: 'nas-media' })).toHaveCount(0)

    const hosts = (await (await page.request.get('/api/dependency-hosts')).json()) as {
      name: string
    }[]
    expect(hosts.map((host) => host.name)).toEqual(['files-01'])
    // One the viewer may not see answers like one that does not exist.
    expect((await page.request.get(`/api/dependency-hosts/${hiddenId}`)).status()).toBe(404)
    expect((await page.request.get(`/api/dependency-hosts/${hiddenId}/usage`)).status()).toBe(404)
  })
})

test.describe('RBAC - a viewer sees only the roles of a machine they can see', () => {
  test('the localhost machine leaves out nas-media, and nas-media power pane reads as not found', async ({
    page,
  }) => {
    // nas-media shares the machine of the "localhost" repository host, which
    // server-daily lives on; only "Media share nightly", into media-weekly,
    // needs it. files-01, which the viewer sees, is on a machine of its own.
    type Machine = {
      roles: { repo_host: { ssh_host: string } | null; dependencies: { name: string }[] }
    }
    const dependencyNames = (machine: Machine) => machine.roles.dependencies.map((d) => d.name)

    await loginAsAdmin(page)
    const nasId = await seededIdByName(page, '/api/dependency-hosts', 'nas-media')
    const filesId = await seededIdByName(page, '/api/dependency-hosts', 'files-01')
    const hosts = (await (await page.request.get('/api/repo-hosts')).json()) as {
      ssh_host: string
      machine_id: number
    }[]
    const machineId = hosts.find((host) => host.ssh_host === 'localhost')?.machine_id
    expect(machineId).toBeDefined()
    const uri = `/api/machines/${machineId}`
    const asAdmin = (await (await page.request.get(uri)).json()) as Machine
    expect(dependencyNames(asAdmin)).toContain('nas-media')
    await page.context().clearCookies()

    await loginAsViewer(page)
    const response = await page.request.get(uri)
    expect(response.status()).toBe(200)
    const asViewer = (await response.json()) as Machine
    expect(asViewer.roles.repo_host?.ssh_host).toBe('localhost')
    expect(dependencyNames(asViewer)).not.toContain('nas-media')

    const detail = page.locator('.dependency-host-detail')
    await page.goto(`/dependency-hosts/${filesId}?section=power`)
    await expect(detail.locator('.settings-pane').first()).toBeVisible()
    await expect(detail.locator('.error-banner')).toHaveCount(0)

    await page.goto(`/dependency-hosts/${nasId}?section=power`)
    await expect(detail.locator('.error-banner')).toBeVisible()
    await expect(detail.locator('.settings-pane')).toHaveCount(0)
  })
})
