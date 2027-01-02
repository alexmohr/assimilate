// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { mockApiClientRw, mockErrorUtils } from '../test-utils/sharedMocks'
import { flushPromises, mount, type VueWrapper } from '@vue/test-utils'
import { effectScope, type EffectScope } from 'vue'
import { AxiosError, type AxiosResponse } from 'axios'
import UpgradeAgentsDialog from './UpgradeAgentsDialog.vue'
import UpgradeAgentsReview from './UpgradeAgentsReview.vue'
import UpgradeSshFields from './UpgradeSshFields.vue'
import { apiClient } from '../api/client'
import {
  useAgentUpgradeRollout,
  type UseAgentUpgradeRolloutReturn,
} from '../composables/useAgentUpgradeRollout'
import { dialogButton } from '../test-utils/dom'
import { policyReport, upgradeAgent } from '../test-utils/hostPolicyFixtures'
import type { AgentRow } from '../types/agent'
import type {
  UpgradeHostState,
  UpgradeHostStatus,
  UpgradeMethod,
  UpgradeRolloutResponse,
} from '../types/generated'

vi.mock('../api/client', () => mockApiClientRw())
vi.mock('../utils/error', () => mockErrorUtils())

const postMock = vi.mocked(apiClient.post)
const getMock = vi.mocked(apiClient.get)
const deleteMock = vi.mocked(apiClient.delete)

/** Three hosts behind: one self-updates, one needs SSH, one is locked by its policy. */
const AGENTS: AgentRow[] = [
  upgradeAgent({ id: 1, hostname: 'web-01', agent_version: '0.1.0' }),
  upgradeAgent({
    id: 2,
    hostname: 'db-01',
    domain: 'lan',
    agent_version: '0.0.9',
    last_ssh_user: 'deploy',
    host_policy: null,
  }),
  upgradeAgent({
    id: 3,
    hostname: 'vault-01',
    host_policy: policyReport({ self_update: 'disabled_by_host' }, { updates: 'off' }),
  }),
]

function hostStatus(
  agentId: number,
  hostname: string,
  method: UpgradeMethod,
  state: UpgradeHostState,
  error: string | null = null,
): UpgradeHostStatus {
  return {
    agent_id: agentId,
    hostname,
    domain: null,
    method,
    state,
    from_version: '0.1.0',
    error,
  }
}

function rollout(
  web: UpgradeHostState,
  db: UpgradeHostState,
  state: UpgradeRolloutResponse['state'] = 'running',
): UpgradeRolloutResponse {
  return {
    state,
    target_version: '0.2.0',
    concurrency: 2,
    hosts: [
      hostStatus(1, 'web-01', 'self_update', web),
      hostStatus(2, 'db-01', 'ssh', db, db === 'failed' ? 'Permission denied (publickey)' : null),
    ],
    started_at: '2026-12-17T10:00:00Z',
  }
}

let wrapper: VueWrapper | null = null
let scope: EffectScope | null = null
let controller: UseAgentUpgradeRolloutReturn

function mountDialog(
  preselect: number[] | null = null,
  overrides: {
    agents?: AgentRow[]
    signedAgentAvailable?: boolean
    signedWindowsAgentAvailable?: boolean
    offerSsh?: boolean
  } = {},
): VueWrapper {
  scope = effectScope()
  controller = scope.run(() => useAgentUpgradeRollout()) as UseAgentUpgradeRolloutReturn
  wrapper = mount(UpgradeAgentsDialog, {
    props: {
      agents: AGENTS,
      targetVersion: '0.2.0',
      signedAgentAvailable: true,
      canSsh: true,
      backingUp: new Set<number>(),
      rollout: controller,
      preselect,
      ...overrides,
    },
    attachTo: document.body,
  })
  return wrapper
}

/** Starts the rollout with every host the review selects. */
async function startRollout(): Promise<void> {
  mountDialog()
  await flushPromises()
  dialogButton('Upgrade 2 agents').click()
  await flushPromises()
}

/** Hands the one SSH login form on screen a whole new login, as a replaced model. */
async function replaceSshLogin(user: string, port: number): Promise<void> {
  wrapper?.findComponent(UpgradeSshFields).vm.$emit('update:modelValue', {
    user,
    password: '',
    port,
  })
  await flushPromises()
}

function body(): string {
  return document.querySelector('.modal-dialog')?.textContent ?? ''
}

function hostRow(hostname: string): HTMLElement {
  const row = document.querySelector<HTMLElement>(`[data-hostname="${hostname}"]`)
  if (!row) throw new Error(`no row for ${hostname}`)
  return row
}

describe('UpgradeAgentsDialog', () => {
  beforeEach(() => {
    vi.useFakeTimers()
    postMock.mockReset()
    getMock.mockReset()
    deleteMock.mockReset()
    deleteMock.mockResolvedValue({})
  })

  afterEach(() => {
    wrapper?.unmount()
    wrapper = null
    scope?.stop()
    scope = null
    vi.useRealTimers()
  })

  it('reviews each host with how it will be upgraded', async () => {
    mountDialog()
    await flushPromises()

    expect(document.querySelector('.modal-title')?.textContent).toBe('Upgrade agents')
    expect(body()).toContain('0.1.0, 0.0.9')
    expect(body()).toContain('2 of 3 hosts selected')
    expect(body()).toContain('No credentials needed for 1 host.')

    expect(hostRow('web-01').textContent).toContain('Self-update')
    expect(hostRow('db-01').textContent).toContain('SSH · deploy')
    expect(hostRow('db-01').textContent).toContain('Installed before signed updates')
    const locked = hostRow('vault-01')
    expect(locked.textContent).toContain('Locked by host')
    expect(locked.textContent).toContain("Updates turned off in the host's policy.toml")
    expect(locked.querySelector<HTMLInputElement>('input[type="checkbox"]')?.disabled).toBe(true)

    // Only the SSH host asks for a login, prefilled with its last user.
    expect(document.querySelector<HTMLInputElement>('#upgrade-ssh-2-user')?.value).toBe('deploy')
    expect(document.querySelector('#upgrade-ssh-1-user')).toBeNull()
    expect(dialogButton('Upgrade 2 agents').disabled).toBe(false)
  })

  it('starts with only the hosts it was opened on', async () => {
    mountDialog([2])
    await flushPromises()
    expect(body()).toContain('1 of 3 hosts selected')
    expect(document.querySelector('[data-testid="upgrade-self-update-note"]')).toBeNull()
    expect(dialogButton('Upgrade 1 agent').disabled).toBe(false)
  })

  it('says why a host needs SSH, offline or not, when the build is unsigned', async () => {
    mountDialog(null, {
      agents: [upgradeAgent({ is_connected: false })],
      signedAgentAvailable: false,
    })
    await flushPromises()
    expect(hostRow('web-01').textContent).toContain('Offline · updates as soon as it reconnects')
    expect(hostRow('web-01').textContent).toContain('agent build is not signed')
    expect(body()).toContain('every upgrade needs an SSH login')
    expect(body()).not.toContain('One upgrade over SSH installs the updater')
    // One host has no pace to choose.
    expect(body()).not.toContain('Rollout pace')
  })

  it('upgrades a Windows host by itself, or says it is done by hand', async () => {
    const windows = policyReport({ source: 'unsupported' })
    const off = policyReport({ source: 'unsupported' }, { updates: 'off' })
    const agents = [
      upgradeAgent({ id: 1, hostname: 'win-01', host_policy: windows }),
      upgradeAgent({
        id: 2,
        hostname: 'win-old',
        host_policy: { ...windows, self_update: 'unsupported' },
      }),
      upgradeAgent({ id: 3, hostname: 'win-off', host_policy: off }),
    ]
    mountDialog(null, { agents, signedWindowsAgentAvailable: true })
    await flushPromises()

    expect(hostRow('win-01').textContent).toContain('Self-update')
    expect(hostRow('win-old').textContent).toContain('By hand')
    expect(hostRow('win-old').textContent).toContain('run the install command on the host again')
    expect(hostRow('win-off').textContent).toContain('Locked by host')
    expect(body()).toContain('1 of 3 hosts selected')
  })

  it('never offers SSH for a Mac or a container, which are upgraded by hand', async () => {
    const mac = policyReport({ self_update: 'unsupported' })
    const off = policyReport({ self_update: 'unsupported' }, { updates: 'off' })
    const agents = [
      upgradeAgent({ id: 1, hostname: 'web-01' }),
      upgradeAgent({ id: 2, hostname: 'mac-01', host_policy: mac }),
      upgradeAgent({ id: 3, hostname: 'mac-off', host_policy: off }),
    ]
    mountDialog(null, { agents })
    await flushPromises()

    expect(hostRow('mac-01').textContent).toContain('By hand')
    expect(hostRow('mac-01').textContent).toContain('upgrade the agent on the host')
    expect(hostRow('mac-01').textContent).not.toContain('SSH')
    expect(hostRow('mac-01').querySelector('input')?.disabled).toBe(true)
    expect(hostRow('mac-off').textContent).toContain('Locked by host')
    expect(body()).toContain('1 of 3 hosts selected')
  })

  it('offers SSH in place of a self-update, but not while the rollout runs', async () => {
    const offered = (): boolean => body().includes('Upgrade over SSH instead')
    postMock.mockResolvedValueOnce({ data: rollout('fetching', 'done') })
    getMock.mockResolvedValueOnce({ data: rollout('failed', 'done', 'finished') })
    mountDialog([1], { offerSsh: true })
    await flushPromises()
    expect(offered()).toBe(true)
    // A deploy over SSH does not touch borg.
    expect(body()).not.toContain('borg')

    dialogButton('Upgrade 1 agent').click()
    await flushPromises()
    expect(offered()).toBe(false)

    await vi.advanceTimersByTimeAsync(1000)
    dialogButton('Upgrade over SSH instead').click()
    expect(wrapper?.emitted('useSsh')).toHaveLength(1)
  })

  it('starts the rollout and follows it until it finishes', async () => {
    postMock.mockResolvedValueOnce({ data: rollout('fetching', 'queued') })
    getMock
      .mockResolvedValueOnce({ data: rollout('installing', 'fetching') })
      .mockResolvedValueOnce({ data: rollout('done', 'done', 'finished') })
    mountDialog()
    await flushPromises()

    const password = document.querySelector<HTMLInputElement>('#upgrade-ssh-2-password')
    if (!password) throw new Error('no password field')
    password.value = 'hunter2'
    password.dispatchEvent(new Event('input'))
    // All at once: both hosts together.
    const all = [...document.querySelectorAll<HTMLButtonElement>('.segmented-option')].find(
      (b) => b.textContent?.trim() === 'All at once',
    )
    all?.click()
    await flushPromises()

    dialogButton('Upgrade 2 agents').click()
    await flushPromises()

    expect(postMock).toHaveBeenCalledWith('/agent-upgrades', {
      hosts: [
        { agent_id: 1, method: 'self_update', ssh: null },
        { agent_id: 2, method: 'ssh', ssh: { user: 'deploy', port: 22, password: 'hunter2' } },
      ],
      concurrency: 2,
    })
    expect(document.querySelector('.modal-title')?.textContent).toBe('Upgrading agents')
    expect(hostRow('web-01').textContent).toContain('Fetching and checking the build')
    expect(hostRow('web-01').querySelector('.spinner-wrapper')).not.toBeNull()
    expect(hostRow('db-01').textContent).toContain('Queued')
    expect(body()).toContain('The rollout runs on the server.')

    await vi.advanceTimersByTimeAsync(1000)
    expect(hostRow('db-01').textContent).toContain('Uploading over SSH')

    await vi.advanceTimersByTimeAsync(1000)
    expect(document.querySelector('.modal-title')?.textContent).toBe('Upgrade finished')
    expect(document.querySelector('[data-testid="upgrade-summary"]')?.textContent).toContain(
      '2 of 2 upgraded to 0.2.0',
    )

    dialogButton('Done').click()
    await flushPromises()
    expect(deleteMock).toHaveBeenCalledWith('/agent-upgrades')
    expect(wrapper?.emitted('close')).toHaveLength(1)
  })

  it('retries a failed SSH host with a new login', async () => {
    postMock
      .mockResolvedValueOnce({ data: rollout('done', 'failed', 'finished') })
      .mockResolvedValueOnce({ data: rollout('done', 'queued') })
    getMock.mockResolvedValue({ data: rollout('done', 'fetching') })
    mountDialog()
    await flushPromises()
    dialogButton('Upgrade 2 agents').click()
    await flushPromises()

    expect(document.querySelector('.modal-title')?.textContent).toBe('Upgrade finished with errors')
    expect(hostRow('db-01').textContent).toContain('Permission denied (publickey)')

    // The first click opens the login, prefilled with what the rollout used.
    dialogButton('Retry').click()
    await flushPromises()
    const user = document.querySelector<HTMLInputElement>('#upgrade-retry-2-user')
    expect(user?.value).toBe('deploy')
    if (!user) throw new Error('no user field')
    user.value = 'admin'
    user.dispatchEvent(new Event('input'))
    await flushPromises()

    dialogButton('Retry with this login').click()
    await flushPromises()
    expect(postMock).toHaveBeenLastCalledWith('/agent-upgrades/hosts/2/retry', {
      ssh: { user: 'admin', port: 22, password: null },
    })
    expect(hostRow('db-01').textContent).toContain('Queued')
  })

  it('retries a failed self-updating host straight away', async () => {
    postMock
      .mockResolvedValueOnce({ data: rollout('failed', 'done', 'finished') })
      .mockResolvedValueOnce({ data: rollout('queued', 'done') })
    getMock.mockResolvedValue({ data: rollout('fetching', 'done') })
    mountDialog()
    await flushPromises()
    dialogButton('Upgrade 2 agents').click()
    await flushPromises()

    dialogButton('Retry').click()
    await flushPromises()
    expect(postMock).toHaveBeenLastCalledWith('/agent-upgrades/hosts/1/retry', { ssh: null })
  })

  it('stops after the hosts under way', async () => {
    postMock
      .mockResolvedValueOnce({ data: rollout('fetching', 'queued') })
      .mockResolvedValueOnce({ data: { ...rollout('fetching', 'queued'), state: 'stopping' } })
    getMock.mockResolvedValue({ data: { ...rollout('fetching', 'queued'), state: 'stopping' } })
    mountDialog()
    await flushPromises()
    dialogButton('Upgrade 2 agents').click()
    await flushPromises()

    dialogButton('Stop after current hosts').click()
    await flushPromises()
    expect(postMock).toHaveBeenLastCalledWith('/agent-upgrades/stop')
    expect(dialogButton('Stopping...').disabled).toBe(true)

    // Closing leaves the rollout running on the server.
    dialogButton('Close').click()
    await flushPromises()
    expect(wrapper?.emitted('close')).toHaveLength(1)
    expect(deleteMock).not.toHaveBeenCalled()
  })

  it('keeps the review open when the server refuses the rollout', async () => {
    postMock.mockRejectedValueOnce(new Error('409'))
    mountDialog()
    await flushPromises()
    dialogButton('Upgrade 2 agents').click()
    await flushPromises()
    expect(document.querySelector('.modal-title')?.textContent).toBe('Upgrade agents')
    expect(body()).toContain('API error')
  })
  it('closes from the review without starting anything', async () => {
    mountDialog()
    await flushPromises()

    dialogButton('Cancel').click()
    await flushPromises()
    document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' }))
    await flushPromises()

    expect(wrapper?.emitted('close')).toHaveLength(2)
    expect(postMock).not.toHaveBeenCalled()
  })

  it('sends only the hosts left selected, with the login as last edited', async () => {
    postMock.mockResolvedValueOnce({ data: rollout('queued', 'queued') })
    getMock.mockResolvedValue({ data: rollout('queued', 'queued') })
    mountDialog()
    await flushPromises()

    const checkbox = (hostname: string): HTMLInputElement => {
      const input = hostRow(hostname).querySelector<HTMLInputElement>('input[type="checkbox"]')
      if (!input) throw new Error(`no checkbox for ${hostname}`)
      return input
    }
    // Unticking the self-updating host leaves it out.
    checkbox('web-01').checked = false
    checkbox('web-01').dispatchEvent(new Event('change'))
    await flushPromises()
    expect(body()).toContain('1 of 3 hosts selected')

    // A locked host cannot be ticked from the UI; even forced on, it is never requested.
    checkbox('vault-01').checked = true
    checkbox('vault-01').dispatchEvent(new Event('change'))
    await flushPromises()
    expect(body()).toContain('2 of 3 hosts selected')

    const port = document.querySelector<HTMLInputElement>('#upgrade-ssh-2-port')
    if (!port) throw new Error('no port field')
    port.value = '2222'
    port.dispatchEvent(new Event('input'))
    await flushPromises()
    expect(hostRow('db-01').textContent).toContain('SSH · deploy')

    await replaceSshLogin('ops', 2200)
    expect(hostRow('db-01').textContent).toContain('SSH · ops')

    dialogButton('Upgrade 2 agents').click()
    await flushPromises()
    expect(postMock).toHaveBeenCalledWith('/agent-upgrades', {
      hosts: [{ agent_id: 2, method: 'ssh', ssh: { user: 'ops', port: 2200, password: null } }],
      concurrency: 1,
    })
  })

  it('upgrades an SSH host at the host name typed in, and retries at another', async () => {
    postMock
      .mockResolvedValueOnce({ data: rollout('done', 'failed', 'finished') })
      .mockResolvedValueOnce({ data: rollout('done', 'queued') })
    getMock.mockResolvedValue({ data: rollout('done', 'fetching') })
    mountDialog([2])
    await flushPromises()

    const host = document.querySelector<HTMLInputElement>('#upgrade-ssh-2-host')
    if (!host) throw new Error('no host field')
    expect(host.value).toBe('')
    expect(host.placeholder).toBe('db-01')
    host.value = 'db-01.example.com'
    host.dispatchEvent(new Event('input'))
    await flushPromises()

    dialogButton('Upgrade 1 agent').click()
    await flushPromises()
    expect(postMock).toHaveBeenCalledWith('/agent-upgrades', {
      hosts: [
        {
          agent_id: 2,
          method: 'ssh',
          ssh: { host: 'db-01.example.com', user: 'deploy', port: 22, password: null },
        },
      ],
      concurrency: 1,
    })

    // The retry starts from the host the rollout used, and can change it.
    dialogButton('Retry').click()
    await flushPromises()
    const retryHost = document.querySelector<HTMLInputElement>('#upgrade-retry-2-host')
    if (!retryHost) throw new Error('no retry host field')
    expect(retryHost.value).toBe('db-01.example.com')
    retryHost.value = '10.0.0.5'
    retryHost.dispatchEvent(new Event('input'))
    await flushPromises()
    dialogButton('Retry with this login').click()
    await flushPromises()
    expect(postMock).toHaveBeenLastCalledWith('/agent-upgrades/hosts/2/retry', {
      ssh: { host: '10.0.0.5', user: 'deploy', port: 22, password: null },
    })
  })

  it('starts with the login forms the review hands back', async () => {
    postMock.mockResolvedValueOnce({ data: rollout('queued', 'queued') })
    getMock.mockResolvedValue({ data: rollout('queued', 'queued') })
    mountDialog([2])
    await flushPromises()

    wrapper?.findComponent(UpgradeAgentsReview).vm.$emit('update:sshForms', {
      2: { user: 'ci', password: 'pw', port: 22 },
    })
    await flushPromises()
    expect(hostRow('db-01').textContent).toContain('SSH · ci')

    dialogButton('Upgrade 1 agent').click()
    await flushPromises()
    expect(postMock).toHaveBeenCalledWith('/agent-upgrades', {
      hosts: [{ agent_id: 2, method: 'ssh', ssh: { user: 'ci', port: 22, password: 'pw' } }],
      concurrency: 1,
    })
  })

  it('retries an SSH host with a login replaced as a whole', async () => {
    postMock
      .mockResolvedValueOnce({ data: rollout('done', 'failed', 'finished') })
      .mockResolvedValueOnce({ data: rollout('done', 'queued') })
    getMock.mockResolvedValue({ data: rollout('done', 'fetching') })
    await startRollout()

    dialogButton('Retry').click()
    await flushPromises()
    await replaceSshLogin('admin', 2022)

    dialogButton('Retry with this login').click()
    await flushPromises()
    expect(postMock).toHaveBeenLastCalledWith('/agent-upgrades/hosts/2/retry', {
      ssh: { user: 'admin', port: 2022, password: null },
    })
  })

  it('keeps polling through a few failed polls and gives up after five in a row', async () => {
    postMock.mockResolvedValueOnce({ data: rollout('fetching', 'queued') })
    getMock.mockRejectedValue(new Error('502'))
    await startRollout()

    await vi.advanceTimersByTimeAsync(4000)
    expect(getMock).toHaveBeenCalledTimes(4)
    expect(document.querySelector('.modal-dialog .form-error')).toBeNull()

    await vi.advanceTimersByTimeAsync(1000)
    expect(getMock).toHaveBeenCalledTimes(5)
    expect(document.querySelector('.modal-dialog .form-error')?.textContent).toContain('API error')

    // Having given up, it asks no more.
    await vi.advanceTimersByTimeAsync(5000)
    expect(getMock).toHaveBeenCalledTimes(5)
  })

  it('reads a rollout the server no longer has as none, back on the review', async () => {
    postMock.mockResolvedValueOnce({ data: rollout('fetching', 'queued') })
    getMock.mockRejectedValue(
      new AxiosError('Not Found', 'ERR_BAD_REQUEST', undefined, undefined, {
        status: 404,
      } as AxiosResponse),
    )
    await startRollout()
    expect(document.querySelector('.modal-title')?.textContent).toBe('Upgrading agents')

    await vi.advanceTimersByTimeAsync(1000)
    expect(document.querySelector('.modal-title')?.textContent).toBe('Upgrade agents')
    expect(document.querySelector('.modal-dialog .form-error')).toBeNull()
  })

  it('shows why a stop failed and keeps following the rollout', async () => {
    postMock
      .mockResolvedValueOnce({ data: rollout('fetching', 'queued') })
      .mockRejectedValueOnce(new Error('500'))
    getMock.mockResolvedValue({ data: rollout('fetching', 'queued') })
    await startRollout()

    dialogButton('Stop after current hosts').click()
    await flushPromises()
    expect(postMock).toHaveBeenLastCalledWith('/agent-upgrades/stop')
    expect(document.querySelector('.modal-dialog .form-error')?.textContent).toContain('API error')
    expect(dialogButton('Stop after current hosts').disabled).toBe(false)
  })
})
