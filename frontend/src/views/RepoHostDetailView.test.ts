// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises } from '@vue/test-utils'
import { ref } from 'vue'
import { mockApiClientRw, mockToast } from '../test-utils/sharedMocks'

vi.mock('../api/client', () => mockApiClientRw())
vi.mock('../composables/useToast', () => mockToast())

const wsHandlers: Record<string, (payload: unknown) => void> = {}
vi.mock('../composables/useWebSocket', () => ({
  useWebSocket: () => ({
    status: ref('connected'),
    onMessage: (type: string, cb: (p: unknown) => void) => {
      wsHandlers[type] = cb
    },
  }),
}))

import { renderWithPlugins } from '../test-utils'
import { dialogButton } from '../test-utils/dom'
import { apiClient } from '../api/client'
import { machine } from '../test-utils/machineFixtures'
import RepoHostDetailView from './RepoHostDetailView.vue'
import type { RepoHost } from '../api/repoHosts'

function host(overrides: Partial<RepoHost> = {}): RepoHost {
  return {
    id: 5,
    ssh_host: 'nas.lan',
    ssh_port: 22,
    ssh_host_key: 'ssh-ed25519 AAAAPINNED',
    provider: 'generic',
    machine_id: 20,
    intermittent: true,
    power: {
      wake_enabled: true,
      wake_mac_address: '9C:B6:D0:1A:44:7F',
      wake_broadcast_address: null,
      wake_timeout_seconds: 180,
      shutdown_after_backup: false,
    },
    repositories: [
      { id: 1, name: 'inhouse-global', ssh_user: 'root', repo_path: '/mnt/borg', enabled: true },
      { id: 2, name: 'laptops', ssh_user: 'borg', repo_path: '/mnt/laptops', enabled: true },
    ],
    ...overrides,
  }
}

let current: RepoHost

function setupApi(value: RepoHost = host()): void {
  current = value
  vi.mocked(apiClient.get).mockImplementation((url: string) => {
    if (url === '/repo-hosts/5') return Promise.resolve({ data: current }) as never
    if (url === '/machines/20') {
      return Promise.resolve({
        data: machine({
          availability: {
            intermittent: current.intermittent,
            catch_up_recheck_minutes: 15,
            catch_up_give_up_minutes: 0,
          },
        }),
      }) as never
    }
    if (url === '/server-quotas') {
      return Promise.resolve({
        data: [
          {
            ssh_host: current.ssh_host,
            repo_count: 2,
            total_deduplicated_size: 5_368_709_120,
            configured: true,
            warn_bytes: 8_589_934_592,
            critical_bytes: 10_737_418_240,
            warn_action: 'notify_only',
            critical_action: 'block_backups',
            enabled: true,
            updated_at: null,
          },
        ],
      }) as never
    }
    if (url === '/repo-hosts/5/dependencies') {
      return Promise.resolve({ data: { dependency_host_ids: [] } }) as never
    }
    return Promise.resolve({ data: [] }) as never
  })
  vi.mocked(apiClient.post).mockResolvedValue({
    data: { ssh_host_key: current.ssh_host_key },
  } as never)
  vi.mocked(apiClient.delete).mockResolvedValue({} as never)
}

/** Renders the page, then opens `section` from its collapsible heading the way a click does. */
async function render(section?: string): Promise<ReturnType<typeof renderWithPlugins>> {
  const wrapper = renderWithPlugins(RepoHostDetailView, {
    props: { id: '5' },
    storeState: { auth: { user: { role: 'admin' } } },
  })
  await flushPromises()
  if (section) {
    const item = wrapper
      .findAll('.accordion-head')
      .find((b) => b.text().toLowerCase().startsWith(section))
    if (!item) throw new Error(`no section heading for ${section}`)
    await item.trigger('click')
    await flushPromises()
  }
  return wrapper
}

describe('RepoHostDetailView', () => {
  beforeEach(() => {
    document.body.innerHTML = ''
    vi.clearAllMocks()
    setupApi()
  })

  it('names the host and says whether it sleeps', async () => {
    const wrapper = await render()
    const text = wrapper.text()
    expect(text).toContain('nas.lan')
    expect(text).toContain('2 repositories')
    const badge = wrapper.findAll('.badge').find((b) => b.text() === 'Intermittent')
    expect(badge).toBeDefined()
    expect(badge!.classes()).toContain('badge--neutral')
    expect(badge!.attributes('title')).toContain('Missed backups run once it is back.')
  })

  it('names no availability badge for a host that is always online', async () => {
    setupApi(host({ intermittent: false }))
    const wrapper = await render()
    expect(wrapper.text()).not.toContain('Intermittent')
    expect(wrapper.text()).not.toContain('Always online')
  })

  it('opens on the connection section', async () => {
    const wrapper = await render()
    expect(wrapper.findComponent({ name: 'RepoHostConnectionCard' }).exists()).toBe(true)
  })

  it("holds its machine's power and availability settings and its dependencies together", async () => {
    const wrapper = await render('power')
    expect(wrapper.findComponent({ name: 'MachinePowerSection' }).exists()).toBe(true)
    expect(wrapper.findComponent({ name: 'MachineAvailabilitySection' }).exists()).toBe(true)
    expect(wrapper.findComponent({ name: 'RepoHostDependenciesCard' }).exists()).toBe(true)
    expect(apiClient.get).toHaveBeenCalledWith('/machines/20')
    expect(apiClient.get).toHaveBeenCalledWith('/repo-hosts/5/dependencies')
  })

  it("reloads the host once its machine's settings change, for the header's badge", async () => {
    const wrapper = await render('power')
    vi.mocked(apiClient.get).mockClear()
    wrapper.findComponent({ name: 'MachinePane' }).vm.$emit('changed', machine())
    await flushPromises()
    expect(apiClient.get).toHaveBeenCalledWith('/repo-hosts/5')
  })

  it("holds the storage quota the host's repositories share", async () => {
    const wrapper = await render('storage quota')
    const panel = wrapper.findComponent({ name: 'QuotaPanel' })
    expect(panel.props('sshHost')).toBe('nas.lan')
    expect(panel.props('isAdmin')).toBe(true)
    expect(apiClient.get).toHaveBeenCalledWith('/server-quotas')
    expect(wrapper.text()).toContain('Block backups')
  })

  it('lists the repositories on the host', async () => {
    const wrapper = await render('repositories')
    expect(wrapper.find('a[href="/repos/1"]').text()).toBe('inhouse-global')
    expect(wrapper.find('a[href="/repos/2"]').text()).toBe('laptops')
  })

  it('refuses to remove a host repositories still use', async () => {
    const wrapper = await render('danger')
    const remove = wrapper.findAll('button').find((b) => b.text() === 'Remove host')!
    expect(remove.attributes('disabled')).toBeDefined()
  })

  it('removes an unused host after confirmation', async () => {
    setupApi(host({ repositories: [] }))
    const wrapper = await render('danger')
    await wrapper
      .findAll('button')
      .find((b) => b.text() === 'Remove host')!
      .trigger('click')
    await flushPromises()
    dialogButton('Remove').click()
    await flushPromises()

    expect(apiClient.delete).toHaveBeenCalledWith('/repo-hosts/5')
  })

  it('keeps showing an unused host when removing it fails', async () => {
    setupApi(host({ repositories: [] }))
    vi.mocked(apiClient.delete).mockRejectedValue(new Error('repository host 5 is in use'))
    const wrapper = await render('danger')
    await wrapper
      .findAll('button')
      .find((b) => b.text() === 'Remove host')!
      .trigger('click')
    await flushPromises()
    dialogButton('Remove').click()
    await flushPromises()

    expect(document.body.querySelector('.modal-dialog')?.textContent).toContain('in use')
    expect(wrapper.text()).toContain('nas.lan')
  })

  it('closes the remove dialog on cancel without removing anything', async () => {
    setupApi(host({ repositories: [] }))
    const wrapper = await render('danger')
    await wrapper
      .findAll('button')
      .find((b) => b.text() === 'Remove host')!
      .trigger('click')
    await flushPromises()
    dialogButton('Cancel').click()
    await flushPromises()

    expect(document.body.querySelector('.modal-dialog')).toBeNull()
    expect(apiClient.delete).not.toHaveBeenCalled()
  })

  it('shows the address the connection card saved', async () => {
    const wrapper = await render()
    wrapper
      .findComponent({ name: 'RepoHostConnectionCard' })
      .vm.$emit('saved', host({ ssh_host: 'nas.home' }))
    await flushPromises()
    expect(wrapper.find('.detail-name').text()).toBe('nas.home')
  })

  it('loads the other host when the route switches to it', async () => {
    const wrapper = await render()
    vi.mocked(apiClient.get).mockImplementation((url: string) => {
      if (url === '/repo-hosts/6') {
        return Promise.resolve({ data: host({ id: 6, ssh_host: 'backup.lan' }) }) as never
      }
      return Promise.resolve({ data: [] }) as never
    })
    await wrapper.setProps({ id: '6' })
    await flushPromises()
    expect(apiClient.get).toHaveBeenCalledWith('/repo-hosts/6')
    expect(wrapper.find('.detail-name').text()).toBe('backup.lan')
  })

  it('keeps the page when a background refresh fails', async () => {
    const wrapper = await render()
    vi.mocked(apiClient.get).mockRejectedValue(new Error('network down'))
    wsHandlers.DataChanged?.({})
    await flushPromises()
    expect(wrapper.find('.detail-name').text()).toBe('nas.lan')
    expect(wrapper.find('.error-banner').exists()).toBe(false)
  })

  it('reloads when anything changes', async () => {
    await render()
    vi.mocked(apiClient.get).mockClear()
    wsHandlers.DataChanged?.({})
    await flushPromises()
    expect(apiClient.get).toHaveBeenCalledWith('/repo-hosts/5')
  })

  it('shows why the host could not be loaded', async () => {
    vi.mocked(apiClient.get).mockRejectedValue(new Error('repository host 5 not found'))
    const wrapper = await render()
    expect(wrapper.find('.error-banner').text()).toContain('not found')
  })
})
