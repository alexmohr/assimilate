// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import type { Page } from '@playwright/test'
import { expect, loginAsAdmin, test } from './fixtures'

interface PolicyMock {
  policy: {
    updates: string
    hooks: string
    restore: string
    database_dumps: boolean
    vms: boolean
    ssh_deploy: boolean
  }
  source: string
  hook_scripts: string[]
  runs_as_root: boolean
  user: string | null
  self_update: string
  release_key: string | null
}

interface AgentMock {
  id: number
  hostname: string
  domain: string | null
  display_name: string | null
  agent_version: string | null
  agent_git_sha: string | null
  agent_build_time: string | null
  agent_commit_count: number | null
  created_at: string
  last_seen_at: string | null
  is_connected: boolean
  is_imported: boolean
  is_hidden: boolean
  default_backup_paths: string[]
  last_ssh_user: string | null
  host_policy: PolicyMock | null
}

const DEFAULT_POLICY: PolicyMock = {
  policy: {
    updates: 'signed',
    hooks: 'any',
    restore: 'anywhere',
    database_dumps: true,
    vms: true,
    ssh_deploy: true,
  },
  source: 'file',
  hook_scripts: [],
  runs_as_root: true,
  user: 'root',
  self_update: 'ready',
  release_key: 'RWQ3f9a2',
}

function makeAgent(id: number, hostname: string, overrides: Partial<AgentMock> = {}): AgentMock {
  return {
    id,
    hostname,
    domain: null,
    display_name: null,
    agent_version: '0.1.0',
    agent_git_sha: null,
    agent_build_time: null,
    agent_commit_count: null,
    created_at: '2026-01-01T00:00:00Z',
    last_seen_at: '2026-01-01T00:00:00Z',
    is_connected: true,
    is_imported: false,
    is_hidden: false,
    default_backup_paths: [],
    last_ssh_user: null,
    host_policy: DEFAULT_POLICY,
    ...overrides,
  }
}

async function mockAgents(page: Page, agents: AgentMock[]): Promise<void> {
  await page.route(
    (url) => url.pathname === '/api/agents',
    async (route) =>
      route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify(agents),
      }),
  )
  await page.route(
    (url) => url.pathname === '/api/system/version',
    async (route) =>
      route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({
          server_version: '0.2.0',
          server_git_sha: '',
          build_timestamp: 'unknown',
          server_commit_count: null,
          agent_version: '0.2.0',
          signed_agent_available: true,
          signed_windows_agent_available: true,
        }),
      }),
  )
}

function hostStatus(agentId: number, hostname: string, method: string, state: string): object {
  return {
    agent_id: agentId,
    hostname,
    domain: null,
    method,
    state,
    from_version: '0.1.0',
    error: null,
  }
}

function rolloutBody(rolloutState: string, webState: string, dbState: string): string {
  return JSON.stringify({
    state: rolloutState,
    target_version: '0.2.0',
    concurrency: 2,
    hosts: [
      hostStatus(1, 'web-01', 'self_update', webState),
      hostStatus(2, 'db-01', 'ssh', dbState),
    ],
    started_at: '2026-12-17T10:00:00Z',
  })
}

// The rollout runs on the server: the request that starts it answers at once,
// and the dialog follows it host by host until every one has reconnected.
test('upgrades every agent that is behind from the Agents page', async ({ page }) => {
  await loginAsAdmin(page)
  await mockAgents(page, [
    makeAgent(1, 'web-01'),
    makeAgent(2, 'db-01', { host_policy: null, last_ssh_user: 'deploy' }),
  ])

  let started: unknown = null
  let reads = 0
  let dismissed = false
  await page.route(
    (url) => url.pathname === '/api/agent-upgrades',
    async (route) => {
      const method = route.request().method()
      if (method === 'POST') {
        started = route.request().postDataJSON()
        return route.fulfill({
          status: 202,
          contentType: 'application/json',
          body: rolloutBody('running', 'fetching', 'queued'),
        })
      }
      if (method === 'DELETE') {
        dismissed = true
        return route.fulfill({ status: 204 })
      }
      // Before the start, the page looks for a rollout already under way.
      if (started === null) {
        return route.fulfill({ status: 404, contentType: 'application/json', body: '{}' })
      }
      reads += 1
      const body =
        reads === 1
          ? rolloutBody('running', 'installing', 'fetching')
          : rolloutBody('finished', 'done', 'done')
      return route.fulfill({ status: 200, contentType: 'application/json', body })
    },
  )

  await page.goto('/agents')
  await expect(page.getByTestId('agent-upgrade-notice')).toContainText(
    '2 agents run an older version than 0.2.0',
    { timeout: 10_000 },
  )
  await page.getByRole('button', { name: 'Upgrade all · 2' }).click()

  const dialog = page.getByRole('dialog')
  await expect(dialog.getByRole('heading', { name: 'Upgrade agents' })).toBeVisible()
  await expect(dialog.locator('[data-hostname="web-01"]')).toContainText('Self-update')
  await expect(dialog.locator('[data-hostname="db-01"]')).toContainText('SSH · deploy')
  await expect(dialog.getByTestId('upgrade-self-update-note')).toContainText(
    'No credentials needed for 1 host.',
  )
  await dialog.getByLabel('SSH password for db-01').fill('hunter2')

  await dialog.getByRole('button', { name: 'Upgrade 2 agents' }).click()

  await expect(dialog.getByRole('heading', { name: 'Upgrading agents' })).toBeVisible()
  expect(started).toEqual({
    hosts: [
      { agent_id: 1, method: 'self_update', ssh: null },
      { agent_id: 2, method: 'ssh', ssh: { user: 'deploy', port: 22, password: 'hunter2' } },
    ],
    concurrency: 2,
  })

  await expect(dialog.getByRole('heading', { name: 'Upgrade finished' })).toBeVisible({
    timeout: 15_000,
  })
  await expect(dialog.getByTestId('upgrade-summary')).toContainText('2 of 2 upgraded to 0.2.0')

  await dialog.getByRole('button', { name: 'Done' }).click()
  await expect(page.getByRole('dialog')).toBeHidden()
  expect(dismissed).toBe(true)
})

// The agent's own page upgrades a host that can update itself the same way.
test('upgrades one agent from its page without an SSH login', async ({ page }) => {
  await loginAsAdmin(page)
  await mockAgents(page, [makeAgent(1, 'web-01')])
  let started: unknown = null
  const one = (rolloutState: string, webState: string): string =>
    JSON.stringify({
      state: rolloutState,
      target_version: '0.2.0',
      concurrency: 1,
      hosts: [hostStatus(1, 'web-01', 'self_update', webState)],
      started_at: '2026-12-17T10:00:00Z',
    })
  await page.route(
    (url) => url.pathname === '/api/agent-upgrades',
    async (route) => {
      if (route.request().method() === 'POST') {
        started = route.request().postDataJSON()
        return route.fulfill({
          status: 202,
          contentType: 'application/json',
          body: one('running', 'fetching'),
        })
      }
      if (route.request().method() === 'DELETE') return route.fulfill({ status: 204 })
      if (started === null) {
        return route.fulfill({ status: 404, contentType: 'application/json', body: '{}' })
      }
      return route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: one('finished', 'done'),
      })
    },
  )

  await page.goto('/agents/web-01')
  await page
    .locator('.detail-actions')
    .getByRole('button', { name: 'Upgrade agent', exact: true })
    .click()
  const dialog = page.getByRole('dialog')
  await expect(dialog.getByTestId('upgrade-self-update-note')).toBeVisible()
  await expect(dialog.getByRole('button', { name: 'Upgrade over SSH instead' })).toBeVisible()
  await expect(dialog.getByLabel(/SSH password/)).toHaveCount(0)

  await dialog.getByRole('button', { name: 'Upgrade 1 agent' }).click()
  await expect(dialog.getByTestId('upgrade-summary')).toContainText('1 of 1 upgraded to 0.2.0', {
    timeout: 15_000,
  })
  expect(started).toEqual({
    hosts: [{ agent_id: 1, method: 'self_update', ssh: null }],
    concurrency: 1,
  })
  await dialog.getByRole('button', { name: 'Done' }).click()
  await expect(page.getByRole('dialog')).toBeHidden()
})

// Nothing is installed on Windows over SSH: the agent updates itself, or the
// host is upgraded by hand.
test('a Windows host updates itself without an SSH login', async ({ page }) => {
  const windows = { ...DEFAULT_POLICY, source: 'unsupported', runs_as_root: false, user: null }
  await loginAsAdmin(page)
  await mockAgents(page, [
    makeAgent(1, 'win-01', { host_policy: windows }),
    makeAgent(2, 'win-old', { host_policy: { ...windows, self_update: 'unsupported' } }),
  ])
  let started: unknown = null
  const hosts = (state: string): string =>
    JSON.stringify({
      state: 'running',
      target_version: '0.2.0',
      concurrency: 1,
      hosts: [hostStatus(1, 'win-01', 'self_update', state)],
      started_at: '2026-12-17T10:00:00Z',
    })
  await page.route(
    (url) => url.pathname === '/api/agent-upgrades',
    async (route) => {
      if (route.request().method() === 'POST') started = route.request().postDataJSON()
      return started === null
        ? route.fulfill({ status: 404, contentType: 'application/json', body: '{}' })
        : route.fulfill({ status: 202, contentType: 'application/json', body: hosts('fetching') })
    },
  )

  await page.goto('/agents')
  await page.getByRole('button', { name: 'Upgrade all' }).first().click()
  const dialog = page.getByRole('dialog')
  await expect(dialog.locator('[data-hostname="win-01"]')).toContainText('Self-update')
  const old = dialog.locator('[data-hostname="win-old"]')
  await expect(old).toContainText('By hand')
  await expect(old).toContainText('run the install command on the host again')
  await expect(old.getByRole('checkbox')).toBeDisabled()

  await dialog.getByRole('button', { name: 'Upgrade 1 agent' }).click()
  await expect(dialog.locator('[data-hostname="win-01"]')).toContainText('Fetching')
  expect(started).toEqual({
    hosts: [{ agent_id: 1, method: 'self_update', ssh: null }],
    concurrency: 1,
  })
})

// An SSH deploy needs Linux with systemd, so neither a Mac nor a container gets one.
test('a host without systemd is upgraded by hand, not over SSH', async ({ page }) => {
  await loginAsAdmin(page)
  await mockAgents(page, [
    makeAgent(1, 'web-01'),
    makeAgent(2, 'mac-01', { host_policy: { ...DEFAULT_POLICY, self_update: 'unsupported' } }),
  ])
  await page.route(
    (url) => url.pathname === '/api/agent-upgrades',
    (route) => route.fulfill({ status: 404, contentType: 'application/json', body: '{}' }),
  )

  await page.goto('/agents')
  await page.getByRole('button', { name: 'Upgrade all' }).first().click()
  const dialog = page.getByRole('dialog')
  const mac = dialog.locator('[data-hostname="mac-01"]')
  await expect(mac).toContainText('By hand')
  await expect(mac).toContainText('upgrade the agent on the host')
  await expect(mac).not.toContainText('SSH')
  await expect(mac.getByRole('checkbox')).toBeDisabled()
  await expect(dialog.getByRole('button', { name: 'Upgrade 1 agent' })).toBeEnabled()
})

test("shows a locked-down host's policy on its settings", async ({ page }) => {
  await loginAsAdmin(page)
  await mockAgents(page, [
    makeAgent(999, 'fixture-agent', {
      agent_version: '0.2.0',
      host_policy: {
        ...DEFAULT_POLICY,
        policy: {
          ...DEFAULT_POLICY.policy,
          hooks: 'local',
          restore: 'staging',
          ssh_deploy: false,
        },
        hook_scripts: ['pre-mail-flush.sh'],
        runs_as_root: false,
        user: 'assimilate',
      },
    }),
  ])

  await page.goto('/agents/fixture-agent')
  await expect(page.locator('.detail-name')).toHaveText('fixture-agent', { timeout: 10_000 })
  await expect(page.locator('.detail-header .badge', { hasText: 'Locked down' })).toBeVisible()

  // The host policy has a settings section of its own.
  await page.getByRole('tab', { name: 'Settings' }).click()
  await page.getByRole('button', { name: 'Host policy', exact: true }).click()
  const policy = page.getByTestId('host-policy')
  await expect(policy).toContainText('Set on the host in /etc/assimilate/policy.toml')
  await expect(policy).toContainText('Only scripts in /etc/assimilate/hooks.d: pre-mail-flush.sh')
  await expect(policy).toContainText('Staging only, to /var/lib/assimilate/restore/')
  await expect(policy).toContainText('assimilate')
})

test('upgrades an agent over SSH at a host name other than its hostname', async ({ page }) => {
  await loginAsAdmin(page)
  await mockAgents(page, [
    makeAgent(2, 'db-01', { host_policy: null, last_ssh_user: 'deploy', domain: 'example.com' }),
  ])

  let started: unknown = null
  await page.route(
    (url) => url.pathname === '/api/agent-upgrades',
    async (route) => {
      if (route.request().method() === 'POST') {
        started = route.request().postDataJSON()
        return route.fulfill({
          status: 202,
          contentType: 'application/json',
          body: rolloutBody('running', 'done', 'queued'),
        })
      }
      if (started === null) {
        return route.fulfill({ status: 404, contentType: 'application/json', body: '{}' })
      }
      return route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: rolloutBody('running', 'done', 'fetching'),
      })
    },
  )

  await page.goto('/agents')
  await page.getByRole('button', { name: 'Upgrade all · 1' }).click()

  const dialog = page.getByRole('dialog')
  const host = dialog.getByLabel('SSH host for db-01 (example.com)')
  await expect(host).toHaveAttribute('placeholder', 'db-01')
  await host.fill('db-01.example.com')
  await dialog.getByRole('button', { name: 'Upgrade 1 agent' }).click()

  await expect(dialog.getByRole('heading', { name: 'Upgrading agents' })).toBeVisible()
  expect(started).toEqual({
    hosts: [
      {
        agent_id: 2,
        method: 'ssh',
        ssh: { host: 'db-01.example.com', user: 'deploy', port: 22, password: null },
      },
    ],
    concurrency: 1,
  })
})
