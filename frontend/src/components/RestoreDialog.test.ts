// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount, type VueWrapper } from '@vue/test-utils'
import type { AgentResponse, ArchiveEntryResponse } from '../types/generated'

vi.mock('../api/client', () => ({
  apiClient: { get: vi.fn(), post: vi.fn(), delete: vi.fn() },
}))

import { apiClient } from '../api/client'
import RestoreDialog from './RestoreDialog.vue'
import { policyReport } from '../test-utils/hostPolicyFixtures'

const ARCHIVE: ArchiveEntryResponse = {
  name: 'web-server-01-backup-2026-06-05T02:00:00',
  start: '2026-06-05T02:00:00Z',
  hostname: 'web-server-01',
  comment: '',
  original_size: 2048,
  deduplicated_size: 1024,
  matched: true,
  agent_hostname: 'web-server-01',
  agent_domain: null,
}

const RESTORE_URL = '/repos/5/archives/web-server-01-backup-2026-06-05T02%3A00%3A00/restore'

function agent(
  id: number,
  hostname: string,
  overrides: Partial<AgentResponse> = {},
): AgentResponse {
  return {
    id,
    hostname,
    display_name: null,
    domain: null,
    is_connected: true,
    is_hidden: false,
    ...overrides,
  } as AgentResponse
}

const AGENTS = [
  agent(2, 'db-server-01', { is_connected: false }),
  agent(1, 'web-server-01'),
  agent(3, 'media-store-01'),
]

let wrapper: VueWrapper | null = null

async function open(paths: string[] = ['etc/nginx/nginx.conf']): Promise<VueWrapper> {
  vi.mocked(apiClient.get).mockResolvedValue({ data: AGENTS })
  wrapper = mount(RestoreDialog, {
    props: { open: true, repoId: 5, archive: ARCHIVE, paths },
    global: { stubs: { teleport: true } },
  })
  await flushPromises()
  return wrapper
}

async function submit(w: VueWrapper): Promise<void> {
  await w.get('form').trigger('submit')
  await flushPromises()
}

describe('RestoreDialog', () => {
  beforeEach(() => {
    vi.resetAllMocks()
  })

  afterEach(() => {
    wrapper?.unmount()
    wrapper = null
  })

  it('opens on the machine the archive came from, listed first', async () => {
    const w = await open()

    const names = w.findAll('input[name="restore-agent"]').map((i) => i.element as HTMLInputElement)
    expect(names[0]?.checked).toBe(true)
    expect(w.findAll('.restore-choice-name')[0]?.text()).toBe('web-server-01')
    expect(w.text()).toContain('the backup came from here')
    expect(w.text()).toContain('starts when it next connects')
  })

  it('restores the picked paths to their original locations on the matched host', async () => {
    vi.mocked(apiClient.post).mockResolvedValue({ data: { id: 'run-1', status: 'pending' } })
    const w = await open()

    await submit(w)

    expect(apiClient.post).toHaveBeenCalledWith(RESTORE_URL, {
      paths: ['etc/nginx/nginx.conf'],
      target_path: '/',
      hostname: 'web-server-01',
      domain: null,
    })
    expect(w.emitted('restored')?.[0]).toEqual([{ id: 'run-1', status: 'pending' }])
    expect(w.emitted('close')).toHaveLength(1)
  })

  it('restores the whole archive when no path is picked', async () => {
    vi.mocked(apiClient.post).mockResolvedValue({ data: { id: 'run-2' } })
    const w = await open([])

    expect(w.get('[data-testid="restore-preview"]').text()).toContain(
      'every path back where it was backed up from',
    )
    await submit(w)

    expect(apiClient.post).toHaveBeenCalledWith(
      RESTORE_URL,
      expect.objectContaining({ paths: [], target_path: '/' }),
    )
  })

  it('restores into a folder on another agent, and says where each path lands', async () => {
    vi.mocked(apiClient.post).mockResolvedValue({ data: { id: 'run-3' } })
    const w = await open(['etc/nginx/nginx.conf', 'home/sam/notes.md'])

    await w.get('input[name="restore-agent"][value="3"]').setValue(true)
    await w.get('input[name="restore-location"][value="folder"]').setValue(true)
    await w.get('#restore-folder').setValue('/srv/restore/')

    expect(w.get('[data-testid="restore-preview"]').text()).toContain(
      '/srv/restore/etc/nginx/nginx.conf',
    )
    expect(w.get('[data-testid="restore-submit"]').text()).toBe('Restore onto media-store-01')
    await submit(w)

    expect(apiClient.post).toHaveBeenCalledWith(RESTORE_URL, {
      paths: ['etc/nginx/nginx.conf', 'home/sam/notes.md'],
      target_path: '/srv/restore',
      hostname: 'media-store-01',
      domain: null,
    })
  })

  it('will not start with a folder that is not an absolute path', async () => {
    const w = await open()
    await w.get('input[name="restore-location"][value="folder"]').setValue(true)
    await w.get('#restore-folder').setValue('srv/restore')

    expect(w.text()).toContain('Use an absolute path')
    expect(w.get('[data-testid="restore-submit"]').attributes('disabled')).toBeDefined()
    await submit(w)
    expect(apiClient.post).not.toHaveBeenCalled()
  })

  it('needs an agent picked when no agent claims the archive', async () => {
    vi.mocked(apiClient.get).mockResolvedValue({ data: AGENTS })
    wrapper = mount(RestoreDialog, {
      props: {
        open: true,
        repoId: 5,
        archive: { ...ARCHIVE, matched: false, hostname: 'old-host' },
        paths: [],
      },
      global: { stubs: { teleport: true } },
    })
    await flushPromises()

    expect(wrapper.get('[data-testid="restore-submit"]').text()).toBe('Pick an agent')
    expect(wrapper.get('[data-testid="restore-submit"]').attributes('disabled')).toBeDefined()
  })

  it('shows why the restore could not be recorded, and stays open', async () => {
    vi.mocked(apiClient.post).mockRejectedValue(new Error('restore failed'))
    const w = await open()

    await submit(w)

    expect(w.get('.form-error').text()).toContain('restore failed')
    expect(w.emitted('close')).toBeUndefined()
  })

  it('says why the agents could not be listed, and offers nothing to restore onto', async () => {
    vi.mocked(apiClient.get).mockRejectedValue(new Error('agents unavailable'))
    wrapper = mount(RestoreDialog, {
      props: { open: true, repoId: 5, archive: ARCHIVE, paths: [] },
      global: { stubs: { teleport: true } },
    })
    await flushPromises()

    expect(wrapper.get('.error-banner').text()).toContain('agents unavailable')
    expect(wrapper.find('input[name="restore-agent"]').exists()).toBe(false)
    expect(wrapper.get('[data-testid="restore-submit"]').attributes('disabled')).toBeDefined()
  })

  it('goes back to the original paths after a folder was picked', async () => {
    vi.mocked(apiClient.post).mockResolvedValue({ data: { id: 'run-4' } })
    const w = await open()
    await w.get('input[name="restore-location"][value="folder"]').setValue(true)
    await w.get('#restore-folder').setValue('srv/not-absolute')
    await w.get('input[name="restore-location"][value="original"]').setValue(true)

    expect(w.find('#restore-folder').exists()).toBe(false)
    await submit(w)
    expect(apiClient.post).toHaveBeenCalledWith(
      RESTORE_URL,
      expect.objectContaining({ target_path: '/' }),
    )
  })

  it('closes from Cancel and from the header without restoring', async () => {
    const w = await open()
    await w.get('.modal-footer .btn-ghost').trigger('click')
    await w.get('.modal-close').trigger('click')

    expect(w.emitted('close')).toHaveLength(2)
    expect(apiClient.post).not.toHaveBeenCalled()
  })
})

describe('RestoreDialog and the host policy', () => {
  beforeEach(() => {
    vi.resetAllMocks()
  })

  afterEach(() => {
    wrapper?.unmount()
    wrapper = null
  })

  async function openWith(
    agents: AgentResponse[],
    paths: string[] = ['etc/nginx/nginx.conf'],
  ): Promise<VueWrapper> {
    vi.mocked(apiClient.get).mockResolvedValue({ data: agents })
    wrapper = mount(RestoreDialog, {
      props: { open: true, repoId: 5, archive: ARCHIVE, paths },
      global: { stubs: { teleport: true } },
    })
    await flushPromises()
    return wrapper
  }

  it('restores into the staging folder on a host that allows only that', async () => {
    vi.mocked(apiClient.post).mockResolvedValue({ data: { id: 'run-4' } })
    const w = await openWith([
      agent(1, 'web-server-01', { host_policy: policyReport({}, { restore: 'staging' }) }),
    ])

    const original = w.get('input[name="restore-location"][value="original"]')
    expect((original.element as HTMLInputElement).disabled).toBe(true)
    expect(w.text()).toContain("Refused by web-server-01's policy")
    const folder = w.get('#restore-folder').element as HTMLInputElement
    expect(folder.value).toBe(
      '/var/lib/assimilate/restore/web-server-01-backup-2026-06-05T02:00:00',
    )
    expect(w.find('[data-testid="restore-staging-warning"]').exists()).toBe(false)

    await submit(w)
    expect(apiClient.post).toHaveBeenCalledWith(
      RESTORE_URL,
      expect.objectContaining({
        target_path: '/var/lib/assimilate/restore/web-server-01-backup-2026-06-05T02:00:00',
      }),
    )
  })

  it('warns when a staging-only host is given a folder outside staging', async () => {
    const w = await openWith([
      agent(1, 'web-server-01', { host_policy: policyReport({}, { restore: 'staging' }) }),
    ])
    await w.get('#restore-folder').setValue('/srv/restore')
    expect(w.get('[data-testid="restore-staging-warning"]').text()).toContain(
      'only restores into /var/lib/assimilate/restore/',
    )
  })

  it('offers no restore onto a host whose policy turns restores off', async () => {
    const w = await openWith([
      agent(1, 'web-server-01', { host_policy: policyReport({}, { restore: 'off' }) }),
      agent(3, 'media-store-01'),
    ])

    const off = w.get('input[name="restore-agent"][value="1"]').element as HTMLInputElement
    expect(off.disabled).toBe(true)
    expect(off.checked).toBe(false)
    expect(w.text()).toContain("File restores are turned off in this host's policy")
    expect((w.get('[data-testid="restore-submit"]').element as HTMLButtonElement).disabled).toBe(
      true,
    )
  })

  const WINDOWS = agent(1, 'web-server-01', {
    host_policy: policyReport({ source: 'unsupported' }),
  })

  it('says which drive of a Windows host each path goes back to', async () => {
    const w = await openWith([WINDOWS], ['C/Users/alex/f.txt', 'D/shares'])

    const lines = w.findAll('.restore-dialog-paths li').map((line) => line.text())
    expect(lines).toEqual(['C:\\Users\\alex\\f.txt', 'D:\\shares'])
  })

  it('restores into a folder on a drive of a Windows host', async () => {
    vi.mocked(apiClient.post).mockResolvedValue({ data: { id: 'run-5' } })
    const w = await openWith([WINDOWS], [])
    await w.get('input[name="restore-location"][value="folder"]').setValue(true)
    const folder = w.get('#restore-folder')
    expect(folder.attributes('placeholder')).toBe('C:\\restore')

    await folder.setValue('/srv/restore')
    expect(w.text()).toContain('starting with a drive')
    await folder.setValue('D:\\restore\\')
    expect(w.get('[data-testid="restore-preview"]').text()).toContain(
      'everything under D:\\restore\\',
    )
    await submit(w)

    expect(apiClient.post).toHaveBeenCalledWith(
      RESTORE_URL,
      expect.objectContaining({ target_path: 'D:\\restore' }),
    )
  })

  it('offers a Windows host only a folder for a path that was on no drive', async () => {
    const w = await openWith([WINDOWS], ['C/Users', 'nas/share/x'])

    expect(w.text()).toContain('nas/share/x was not backed up from a drive')
    expect(w.find('[data-testid="restore-preview"]').exists()).toBe(false)
    await submit(w)
    expect(apiClient.post).not.toHaveBeenCalled()

    await w.get('input[name="restore-location"][value="folder"]').setValue(true)
    await w.get('#restore-folder').setValue('C:\\restore')
    expect(w.get('[data-testid="restore-preview"]').text()).toContain('C:\\restore\\nas\\share\\x')
  })
})
