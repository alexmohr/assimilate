// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount, type VueWrapper } from '@vue/test-utils'
import { createPinia, setActivePinia } from 'pinia'
import BaseModal from './BaseModal.vue'
import { makeArchiveMount } from '../test-utils/archiveMount'
import { policyReport } from '../test-utils/hostPolicyFixtures'
import type { AgentRow } from '../types/agent'
import type { ArchiveEntryResponse } from '../types/generated'

vi.mock('../api/agents', () => ({ listAgents: vi.fn() }))
vi.mock('../api/mounts', () => ({ mountArchive: vi.fn() }))

import { listAgents } from '../api/agents'
import { mountArchive } from '../api/mounts'
import { useSystemModeStore } from '../stores/systemMode'
import MountDialog from './MountDialog.vue'

const ARCHIVE = {
  name: 'web-01-monday',
  start: '2026-06-05T02:00:00Z',
  hostname: 'web-01',
  agent_hostname: 'web-01',
  agent_domain: null,
} as ArchiveEntryResponse

function agent(id: number, hostname: string, overrides: Partial<AgentRow> = {}): AgentRow {
  return {
    id,
    hostname,
    display_name: null,
    domain: null,
    is_connected: true,
    ...overrides,
  } as AgentRow
}

let wrapper: VueWrapper | null = null

async function open(agents: AgentRow[]): Promise<VueWrapper> {
  vi.mocked(listAgents).mockResolvedValue(agents)
  wrapper = mount(MountDialog, {
    props: { open: true, repoId: 5, archive: ARCHIVE },
    global: { stubs: { teleport: true } },
  })
  await flushPromises()
  return wrapper
}

async function submit(w: VueWrapper): Promise<void> {
  await w.get('form').trigger('submit')
  await flushPromises()
}

function canSubmit(w: VueWrapper): boolean {
  return w.get('button[type="submit"]').attributes('disabled') === undefined
}

describe('MountDialog', () => {
  beforeEach(() => {
    setActivePinia(createPinia())
    vi.resetAllMocks()
  })

  afterEach(() => {
    wrapper?.unmount()
    wrapper = null
  })

  it('mounts the archive on the machine it came from, for half an hour unused', async () => {
    const w = await open([agent(2, 'db-01'), agent(3, 'web-01')])
    const mounted = makeArchiveMount({ status: 'mounting' })
    vi.mocked(mountArchive).mockResolvedValue(mounted)
    await submit(w)

    expect(mountArchive).toHaveBeenCalledWith(5, {
      agent_id: 3,
      archive_name: 'web-01-monday',
      idle_timeout_minutes: 30,
    })
    expect(w.emitted('mounted')).toEqual([[mounted]])
    expect(w.emitted('close')).toHaveLength(1)
  })

  it('mounts every archive on another agent, at a place and for a time of choice', async () => {
    const w = await open([
      agent(2, 'db-01', { display_name: 'Database', domain: 'lan' }),
      agent(3, 'web-01'),
    ])
    vi.mocked(mountArchive).mockResolvedValue(makeArchiveMount())
    expect(w.text()).toContain('Database (lan)')
    await w.findAll('#mount-agent option')[1]!.setValue()
    await w.findAll('#mount-what option')[1]!.setValue()
    await w.get('#mount-point').setValue(' /srv/mnt ')
    await w.get('#mount-idle').setValue('60')
    await submit(w)

    expect(mountArchive).toHaveBeenCalledWith(5, {
      agent_id: 2,
      mount_point: '/srv/mnt',
      idle_timeout_minutes: 60,
    })
  })

  it('offers no agent that cannot mount now', async () => {
    const off = policyReport({}, { restore: 'off' })
    const w = await open([
      agent(2, 'db-01', { host_policy: off }),
      agent(3, 'web-01', { is_connected: false }),
    ])
    const options = w.findAll('#mount-agent option')
    expect(options.map((o) => o.text())).toEqual([
      'Pick an agent',
      "db-01 - turned off in the host's policy",
      'web-01 - offline',
    ])
    expect(options.every((o) => o.attributes('disabled') !== undefined)).toBe(true)
    expect(canSubmit(w)).toBe(false)
    await submit(w)
    expect(mountArchive).not.toHaveBeenCalled()
  })

  it('leaves the place to a host that only restores into its staging directory', async () => {
    const w = await open([
      agent(3, 'web-01', { host_policy: policyReport({}, { restore: 'staging' }) }),
    ])
    expect(w.find('#mount-point').exists()).toBe(false)
    expect(w.get('[data-testid="mount-fixed-place"]').text()).toContain(
      'by default under /run/assimilate/mounts. Only root can read the files.',
    )
    vi.mocked(mountArchive).mockResolvedValue(makeArchiveMount())
    await submit(w)
    expect(vi.mocked(mountArchive).mock.calls[0]?.[1]).not.toHaveProperty('mount_point')
  })

  it('refuses a relative place, the root and a time out of bounds', async () => {
    const w = await open([agent(3, 'web-01')])
    await w.get('#mount-point').setValue('srv/mnt')
    expect(w.text()).toContain('Use an absolute path')
    await w.get('#mount-point').setValue('/')
    expect(w.text()).toContain('Nothing can be mounted on /.')
    expect(canSubmit(w)).toBe(false)
    await w.get('#mount-point').setValue('')

    await w.get('#mount-idle').setValue('4')
    expect(w.text()).toContain('Use 5 to 240 whole minutes.')
    expect(canSubmit(w)).toBe(false)
  })

  it('stays open and says why the server refused', async () => {
    const w = await open([agent(3, 'web-01')])
    vi.mocked(mountArchive).mockRejectedValue(new Error('nas-daily is in use'))
    await submit(w)
    expect(w.text()).toContain('nas-daily is in use')
    expect(w.emitted('close')).toBeUndefined()

    await w.get('.btn-ghost').trigger('click')
    expect(w.emitted('close')).toHaveLength(1)
  })

  it('closes with its frame', async () => {
    const w = await open([])
    w.getComponent(BaseModal).vm.$emit('close')
    expect(w.emitted('close')).toHaveLength(1)
  })

  it('reads the agents only once it opens', async () => {
    const w = await open([])
    await w.setProps({ open: false })
    expect(listAgents).toHaveBeenCalledTimes(1)
    await w.setProps({ open: true })
    expect(listAgents).toHaveBeenCalledTimes(2)
  })

  it('says where the desktop app mounts, and that its files need no root', async () => {
    const server = await open([agent(3, 'web-01')])
    expect(server.text()).toContain('under /run/assimilate/mounts. Only root can read the files.')
    server.unmount()

    useSystemModeStore().mode = 'desktop'
    const desktop = await open([agent(3, 'web-01')])
    expect(desktop.text()).toContain('the app makes one in its data folder')
    expect(desktop.text()).not.toContain('root')
  })

  it('says where the desktop app mounts when the policy fixes the place', async () => {
    useSystemModeStore().mode = 'desktop'
    const w = await open([
      agent(3, 'web-01', { host_policy: policyReport({}, { restore: 'staging' }) }),
    ])
    const place = w.get('[data-testid="mount-fixed-place"]').text()
    expect(place).toContain('only in its data folder')
    expect(place).not.toContain('root')
  })

  it('leaves the fixed place out for a host that mounts anywhere', async () => {
    const w = await open([agent(3, 'web-01')])
    expect(w.find('[data-testid="mount-fixed-place"]').exists()).toBe(false)
  })
})
