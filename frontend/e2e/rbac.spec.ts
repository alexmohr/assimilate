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

test.describe('RBAC - a failed sync names borg to an admin only', () => {
  test('an admin reads the lock path, a viewer only that the repository is locked', async ({
    page,
  }) => {
    // Runs of other specs add events and acknowledge them, so ask the server
    // for more than the first page and for acknowledged ones too.
    await page.route('**/api/stats/system-events?**', (route) => {
      const url = new URL(route.request().url())
      url.searchParams.set('limit', '1000')
      url.searchParams.set('acknowledged', 'all')
      return route.continue({ url: url.toString() })
    })
    // The demo's failed sync of server-daily.
    const failedSync = page.getByText("periodic sync failed for 'server-daily'").first()

    await loginAsAdmin(page)
    await page.goto('/activity?category=system')
    await expect(failedSync).toContainText('lock.exclusive')
    await page.context().clearCookies()

    await loginAsViewer(page)
    await page.goto('/activity?category=system')
    await expect(failedSync).toContainText('repository is locked by another operation')
    await expect(page.getByText('lock.exclusive')).toHaveCount(0)
  })
})

test.describe('RBAC - a viewer sees only the dependencies of what they see', () => {
  test('lists files-01, needed by server-daily, but not nas-media, which only another schedule needs', async ({
    page,
  }) => {
    // files-01 is required by media-store-01's backup defaults, an agent
    // "Fleet nightly demo" backs up into server-daily;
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

test.describe('RBAC - a viewer sees a machine only through a role they can see', () => {
  test('the machine of localhost and nas-media, and nas-media power pane, read as not found', async ({
    page,
  }) => {
    // nas-media shares the machine of the "localhost" repository host, which
    // holds no repository the viewer reads (server-daily lives on "demo"),
    // and only "Media share nightly", into media-weekly, needs nas-media.
    // files-01, which the viewer sees, is on a machine of its own.
    type Machine = {
      roles: { repo_host: { ssh_host: string } | null; dependencies: { name: string }[] }
    }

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
    expect(asAdmin.roles.repo_host?.ssh_host).toBe('localhost')
    expect(asAdmin.roles.dependencies.map((d) => d.name)).toContain('nas-media')
    await page.context().clearCookies()

    await loginAsViewer(page)
    expect((await page.request.get(uri)).status()).toBe(404)

    const detail = page.locator('.dependency-host-detail')
    await page.goto(`/dependency-hosts/${filesId}?section=power`)
    await expect(detail.locator('.settings-pane').first()).toBeVisible()
    await expect(detail.locator('.error-banner')).toHaveCount(0)

    await page.goto(`/dependency-hosts/${nasId}?section=power`)
    await expect(detail.locator('.error-banner')).toBeVisible()
    await expect(detail.locator('.settings-pane')).toHaveCount(0)
  })
})

test.describe('RBAC - the server keeps an administrator', () => {
  test("the built-in admin role's Delete Repo cannot be unticked, and the role stays as it was", async ({
    page,
  }) => {
    await loginAsAdmin(page)
    await page.goto('/admin/roles')

    const adminRow = page
      .locator('tbody tr')
      .filter({ has: page.locator('.role-name', { hasText: /^admin$/ }) })
    const deleteRepoCell = adminRow.locator('td[data-label="Delete Repo"]')
    await expect(deleteRepoCell.locator('.perm-yes')).toBeVisible()

    await adminRow.getByRole('button', { name: 'Edit' }).click()
    const dialog = page.getByRole('dialog', { name: /Edit Role/ })
    const deleteRepo = dialog.getByRole('checkbox', { name: 'Delete Repo', exact: true })
    await expect(deleteRepo).toBeChecked()
    await deleteRepo.uncheck()
    await dialog.getByRole('button', { name: 'Save' }).click()

    // The refusal is shown in the dialog, which stays open.
    await expect(dialog.locator('.form-error')).toContainText(
      "cannot take Delete Repo away from built-in role 'admin'",
    )
    await expect(dialog).toBeVisible()
    await dialog.getByRole('button', { name: 'Cancel' }).click()
    await expect(dialog).toBeHidden()

    const roles = (await (await page.request.get('/api/roles')).json()) as {
      name: string
      can_delete_repo: boolean
    }[]
    expect(roles.find((role) => role.name === 'admin')?.can_delete_repo).toBe(true)
    await page.reload()
    await expect(deleteRepoCell.locator('.perm-yes')).toBeVisible()
  })

  test('renaming a built-in role is refused and leaves the role as it was', async ({ page }) => {
    // The page offers no rename that would reach the server's refusal, so it
    // is checked through the API the Edit Role dialog calls.
    await loginAsAdmin(page)
    const roleNamed = async (name: string): Promise<Record<string, unknown> | undefined> =>
      ((await (await page.request.get('/api/roles')).json()) as { name: string }[]).find(
        (role) => role.name === name,
      )
    const before = await roleNamed('viewer')
    expect(before, 'seeded role "viewer" must exist').toBeDefined()

    const response = await page.request.put(`/api/roles/${String(before?.id)}`, {
      data: { ...before, name: 'viewer-renamed' },
    })
    expect(response.status()).toBe(400)
    expect(((await response.json()) as { error: string }).error).toContain(
      "cannot rename built-in role 'viewer'",
    )
    expect(await roleNamed('viewer')).toEqual(before)
    expect(await roleNamed('viewer-renamed')).toBeUndefined()
  })

  test("replacing the last admin's roles is refused and changes nothing", async ({ page }) => {
    // The demo's "admin" is its only user holding a role that grants Delete
    // Repo, and the page does not let an admin edit their own roles, so the
    // refusal is checked through the API the page would call.
    await loginAsAdmin(page)
    const users = (await (await page.request.get('/api/users')).json()) as {
      id: number
      username: string
    }[]
    const adminId = users.find((user) => user.username === 'admin')?.id
    expect(adminId, 'seeded user "admin" must exist').toBeDefined()
    const rolesUri = `/api/users/${adminId}/roles`
    const heldRoles = async (): Promise<string[]> =>
      ((await (await page.request.get(rolesUri)).json()) as { name: string }[])
        .map((role) => role.name)
        .sort()
    const before = await heldRoles()
    expect(before).toContain('admin')

    // Swapping admin for viewer would leave no administrator: nothing of the
    // replacement is kept, not even the viewer role it adds.
    const viewerId = await seededIdByName(page, '/api/roles', 'viewer')
    for (const roleIds of [[], [viewerId]]) {
      const response = await page.request.put(rolesUri, { data: { role_ids: roleIds } })
      expect(response.status()).toBe(409)
      expect(((await response.json()) as { error: string }).error).toContain(
        'would leave no user with admin rights',
      )
      expect(await heldRoles()).toEqual(before)
    }

    // The admin still holds admin rights.
    await page.goto('/admin/roles')
    await expect(page).toHaveURL(/\/admin\/roles/)
  })

  test("replacing a group's members with a user that does not exist is refused and changes nothing", async ({
    page,
  }) => {
    // The group is made for this test alone, without repository grants, so
    // its members see nothing they did not see before and the demo's groups
    // stay as seeded.
    await loginAsAdmin(page)
    const created = await page.request.post('/api/groups', {
      data: { name: `e2e-missing-member-${Date.now()}` },
    })
    expect(created.status()).toBe(201)
    const groupId = ((await created.json()) as { id: number }).id
    try {
      const users = (await (await page.request.get('/api/users')).json()) as {
        id: number
        username: string
      }[]
      const userId = (username: string): number => {
        const id = users.find((user) => user.username === username)?.id
        expect(id, `seeded user "${username}" must exist`).toBeDefined()
        return id ?? 0
      }
      const membersUri = `/api/groups/${groupId}/members`
      const members = async (): Promise<number[]> =>
        ((await (await page.request.get(membersUri)).json()) as { user_ids: number[] }).user_ids
      const kept = [userId('operator1')]
      const seeded = await page.request.put(membersUri, { data: { user_ids: kept } })
      expect(seeded.status()).toBe(204)
      expect(await members()).toEqual(kept)

      // No user has an id this large; neither the missing user alone nor
      // together with a real one replaces the members.
      const missing = Math.max(...users.map((user) => user.id)) + 1_000_000
      for (const userIds of [[missing], [userId('viewer1'), missing]]) {
        const response = await page.request.put(membersUri, { data: { user_ids: userIds } })
        expect(response.status()).toBe(400)
        expect(((await response.json()) as { error: string }).error).toContain(
          `user ${missing} does not exist`,
        )
        expect(await members()).toEqual(kept)
      }
    } finally {
      expect((await page.request.delete(`/api/groups/${groupId}`)).status()).toBe(204)
    }
  })
})
