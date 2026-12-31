// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises } from '@vue/test-utils'
import {
  mockApiClientRw,
  mockErrorUtilsPassthrough,
  mockWebSocket,
  resetWsHandlers,
  wsHandlers,
} from '../test-utils/sharedMocks'

vi.mock('../api/client', () => mockApiClientRw())
vi.mock('../utils/error', () => mockErrorUtilsPassthrough())
vi.mock('../composables/useWebSocket', () => mockWebSocket())

const toast = vi.hoisted(() => ({ success: vi.fn(), warning: vi.fn(), error: vi.fn() }))
vi.mock('../composables/useToast', () => ({
  useToast: (): typeof toast => toast,
}))

import { clickSectionButton, renderWithPlugins, startEditingSection } from '../test-utils'
import { dialogButton } from '../test-utils/dom'
import { menuLabels, openMenu } from '../test-utils/overflowMenu'
import { dependencyHost } from '../test-utils/dependencyFixtures'
import { machine } from '../test-utils/machineFixtures'
import { apiClient } from '../api/client'
import { router } from '../router'
import { logger } from '../utils/logger'
import DependencyHostDetailView from './DependencyHostDetailView.vue'
import type { DependencyHostResponse, DependencyUsageResponse } from '../types/generated'

const USAGE: DependencyUsageResponse[] = [
  {
    schedule_id: 4,
    schedule_name: 'Media share nightly',
    agent_id: 7,
    hostname: 'media-store-01',
    source: 'agent_default',
  },
  {
    schedule_id: 4,
    schedule_name: 'Media share nightly',
    agent_id: 8,
    hostname: 'web-server-01',
    source: 'schedule',
  },
  {
    schedule_id: 5,
    schedule_name: 'Offsite weekly',
    agent_id: 8,
    hostname: 'web-server-01',
    source: 'repo_host',
  },
]

let current: DependencyHostResponse
let usage: DependencyUsageResponse[]

function setupApi(
  host: DependencyHostResponse = dependencyHost({
    intermittent: true,
    last_check_reachable: false,
  }),
  used: DependencyUsageResponse[] = USAGE,
): void {
  current = host
  usage = used
  vi.mocked(apiClient.get).mockImplementation((url: string) => {
    if (url === '/dependency-hosts/3') return Promise.resolve({ data: current }) as never
    if (url === '/dependency-hosts/3/usage') return Promise.resolve({ data: usage }) as never
    if (url === '/repo-hosts') {
      return Promise.resolve({ data: [{ id: 9, ssh_host: 'nas-01' }] }) as never
    }
    if (url === '/machines/20') return Promise.resolve({ data: machine() }) as never
    if (url === '/machines/30') {
      return Promise.resolve({
        data: machine({
          id: 30,
          label: 'nas-media',
          roles: { agent: null, repo_host: null, dependencies: [{ id: 3, name: 'nas-media' }] },
          can_shut_down: false,
          power: { ...machine().power, shutdown_after_backup: false },
        }),
      }) as never
    }
    return Promise.resolve({ data: [] }) as never
  })
  vi.mocked(apiClient.delete).mockResolvedValue({} as never)
}

type Wrapper = ReturnType<typeof renderWithPlugins>

const POWER = 'power & dependencies'

/** Mounts the page as `role`, then opens the settings section labelled `section`, if any. */
async function render(role = 'admin', section?: string): Promise<Wrapper> {
  const page = renderWithPlugins(DependencyHostDetailView, {
    props: { id: '3' },
    storeState: { auth: { user: { role } } },
  })
  await flushPromises()
  if (section === undefined) return page
  const heads = page.findAll('.accordion-head')
  const index = railItems(page).findIndex((label) => label.toLowerCase() === section)
  expect(index, `section ${section}`).toBeGreaterThanOrEqual(0)
  await heads[index]!.trigger('click')
  await flushPromises()
  expect(heads[index]!.attributes('aria-expanded')).toBe('true')
  return page
}

/** The collapsible settings sections, in order. */
function railItems(wrapper: Wrapper): string[] {
  return wrapper.findAll('.accordion-head').map((b) => b.text())
}

/** Opens the header's overflow menu and picks "Remove dependency". */
async function startRemove(wrapper: Wrapper): Promise<void> {
  await openMenu(wrapper)
  await wrapper
    .findAll('.overflow-menu-item')
    .find((i) => i.text().trim() === 'Remove dependency')!
    .trigger('click')
  await flushPromises()
}

function button(wrapper: Wrapper, label: string) {
  return wrapper.findAll('button').find((b) => b.text().trim() === label)
}

describe('DependencyHostDetailView', () => {
  beforeEach(() => {
    document.body.innerHTML = ''
    vi.clearAllMocks()
    resetWsHandlers()
    setupApi()
  })

  it('is routed for every signed-in user, not admins only', () => {
    const route = router.getRoutes().find((r) => r.name === 'dependency-host-detail')
    expect(route?.path).toBe('/dependency-hosts/:id')
    expect(route?.meta.requiresAdmin).toBeUndefined()
  })

  it('names the dependency, how it is checked and what its last check found', async () => {
    const wrapper = await render()
    expect(wrapper.get('h1').text()).toBe('nas-media')
    expect(wrapper.get('.detail-subtitle').text()).toBe('Dependency · SMB nas-media.lan:445')
    const badges = wrapper.findAll('.detail-header .badge').map((b) => b.text())
    expect(badges).toEqual(['Not answering', 'Intermittent'])
    const crumbs = wrapper.findAll('.detail-breadcrumb a').map((a) => a.attributes('href'))
    expect(crumbs).toEqual(['/dependencies'])
  })

  it('opens on the connection section, with removing it for admins only', async () => {
    const admin = await render()
    expect(admin.findComponent({ name: 'DependencyConnectionCard' }).exists()).toBe(true)
    expect(railItems(admin)).toEqual(['Connection', 'Power & dependencies', 'Used by'])
    expect(admin.findAll('.accordion-head').map((h) => h.attributes('aria-expanded'))).toEqual([
      'true',
      'false',
      'false',
    ])
    // Removing it lives in the header's overflow menu, not a danger-zone section.
    await openMenu(admin)
    expect(menuLabels(admin)).toEqual(['Remove dependency'])

    const viewer = await render('viewer')
    expect(railItems(viewer)).toEqual(['Connection', 'Power & dependencies', 'Used by'])
    expect(viewer.find('.overflow-toggle').exists()).toBe(false)
  })

  it('lets admins edit and test, and shows everyone else the same page read-only', async () => {
    // The machine it is on, how that machine is woken, whether it is always online, and where
    // it is.
    const admin = await render('admin', POWER)
    const power = admin.get('#acc-body-power')
    expect(power.findAll('button').filter((b) => b.text() === 'Edit')).toHaveLength(4)
    expect(button(admin, 'Test connection')).toBeDefined()

    const viewer = await render('viewer', POWER)
    expect(viewer.findComponent({ name: 'DependencyMachineCard' }).exists()).toBe(true)
    expect(viewer.findComponent({ name: 'MachinePowerSection' }).exists()).toBe(true)
    expect(viewer.findComponent({ name: 'MachineAvailabilitySection' }).exists()).toBe(true)
    expect(viewer.findAll('button').some((b) => b.text() === 'Edit')).toBe(false)
    expect(button(viewer, 'Test connection')).toBeUndefined()
  })

  it("holds its machine's power and availability settings together", async () => {
    const wrapper = await render('admin', POWER)
    expect(apiClient.get).toHaveBeenCalledWith('/machines/30')
    // Only a dependency on its machine, so it is never shut down.
    expect(wrapper.text()).toContain(
      'Assimilate never shuts down a machine that is only a dependency',
    )
  })

  it('lists every backup that needs it, each row linking to its schedule', async () => {
    const wrapper = await render('admin', 'used by')
    const rows = wrapper.findAll('a.agent-row')
    expect(rows.map((r) => r.attributes('href'))).toEqual([
      '/schedules/4',
      '/schedules/4',
      '/schedules/5',
    ])
    expect(rows[0]!.get('.meta-pill').text()).toBe('media-store-01')
    expect(rows[0]!.get('.agent-row-stats').text()).toBe('from agent defaults')
    expect(rows[1]!.get('.agent-row-stats').text()).toBe('set on the schedule')
    expect(rows[2]!.get('.agent-row-stats').text()).toBe('from its repository host')
  })

  it('names a schedule without a name by its number', async () => {
    setupApi(dependencyHost(), [{ ...USAGE[2]!, schedule_name: '' }])
    const wrapper = await render('admin', 'used by')
    expect(wrapper.get('a.agent-row .agent-row-name').text()).toBe('Schedule #5')
  })

  it('says where to add it when nothing needs it yet', async () => {
    setupApi(dependencyHost(), [])
    const wrapper = await render('admin', 'used by')
    expect(wrapper.text()).toContain('No schedule needs this dependency yet.')
  })

  it.each([
    [true, 'success', 'nas-media.lan answered on port 445'],
    [false, 'warning', 'nas-media.lan did not answer on port 445 within 5 seconds'],
  ] as const)('reports a connection test that answered: %s', async (reachable, kind, text) => {
    vi.mocked(apiClient.post).mockResolvedValue({
      data: { reachable, address: 'nas-media.lan', port: 445, timeout_seconds: 5 },
    } as never)
    const wrapper = await render()
    await button(wrapper, 'Test connection')!.trigger('click')
    await flushPromises()

    expect(apiClient.post).toHaveBeenCalledWith('/dependency-hosts/3/test')
    expect(toast[kind]).toHaveBeenCalledWith(text)
  })

  it('reports a connection test that could not run', async () => {
    vi.mocked(apiClient.post).mockRejectedValue(new Error('forbidden'))
    const wrapper = await render()
    await button(wrapper, 'Test connection')!.trigger('click')
    await flushPromises()
    expect(toast.error).toHaveBeenCalledWith('forbidden')
  })

  it('removes the dependency after confirmation and returns to the list', async () => {
    const wrapper = await render()
    await startRemove(wrapper)
    expect(document.body.textContent).toContain('runs waiting on it stop waiting')
    dialogButton('Remove').click()
    await flushPromises()

    expect(apiClient.delete).toHaveBeenCalledWith('/dependency-hosts/3')
    expect(wrapper.vm.$router.currentRoute.value.fullPath).toBe('/dependencies')
  })

  it('keeps the dialog open with the reason when removing fails', async () => {
    vi.mocked(apiClient.delete).mockRejectedValue(new Error('still in use'))
    const wrapper = await render()
    await startRemove(wrapper)
    dialogButton('Remove').click()
    await flushPromises()
    expect(document.body.textContent).toContain('still in use')
  })

  it('shows a failed load as an error', async () => {
    vi.mocked(apiClient.get).mockRejectedValue(new Error('not found'))
    const wrapper = await render()
    expect(wrapper.get('.error-banner').text()).toContain('not found')
  })

  it('refreshes the header when something changes', async () => {
    const wrapper = await render()
    current = dependencyHost({
      last_check_reachable: true,
      repo_host: { id: 9, ssh_host: 'nas-01' },
    })
    wsHandlers['DataChanged']!({})
    await flushPromises()
    expect(wrapper.get('.detail-header .badge').text()).toBe('Answering')
  })

  it('keeps showing the dependency when a background refresh fails', async () => {
    const logged = vi.spyOn(logger, 'error').mockImplementation(() => undefined)
    const wrapper = await render()
    const failure = new Error('connection lost')
    vi.mocked(apiClient.get).mockRejectedValue(failure)
    wsHandlers['DataChanged']!({})
    await flushPromises()

    expect(logged).toHaveBeenCalledWith('background dependency refresh failed', failure)
    expect(wrapper.get('h1').text()).toBe('nas-media')
    expect(wrapper.find('.error-banner').exists()).toBe(false)
    logged.mockRestore()
  })

  it('loads the other dependency when it is pointed at a different one', async () => {
    const wrapper = await render()
    const other = dependencyHost({ id: 5, name: 'files-01', address: 'files-01.lan', port: 2049 })
    vi.mocked(apiClient.get).mockImplementation((url: string) => {
      if (url === '/dependency-hosts/5') return Promise.resolve({ data: other }) as never
      return Promise.resolve({ data: [] }) as never
    })

    await wrapper.setProps({ id: '5' })
    await flushPromises()

    expect(apiClient.get).toHaveBeenCalledWith('/dependency-hosts/5')
    expect(apiClient.get).toHaveBeenCalledWith('/dependency-hosts/5/usage')
    expect(wrapper.get('h1').text()).toBe('files-01')
    expect(wrapper.get('.detail-subtitle').text()).toBe('Dependency · NFS files-01.lan:2049')
    expect(wrapper.get('.crumb-current').text()).toBe('files-01')
  })

  it('shows the saved connection in the header once the card saves it', async () => {
    const updated = dependencyHost({ name: 'files-01', last_check_reachable: false })
    vi.mocked(apiClient.put).mockResolvedValue({ data: updated } as never)
    const wrapper = await render()
    await startEditingSection(wrapper)
    await wrapper.get('#dependency-edit-name').setValue('files-01')
    await clickSectionButton(wrapper, 'Save')

    expect(apiClient.put).toHaveBeenCalledWith('/dependency-hosts/3', expect.anything())
    expect(wrapper.get('h1').text()).toBe('files-01')
    expect(wrapper.get('.crumb-current').text()).toBe('files-01')
  })

  it("moves it onto a repository host's machine and shows the shared machine", async () => {
    const updated = dependencyHost({
      intermittent: true,
      last_check_reachable: false,
      machine_id: 20,
      repo_host: { id: 9, ssh_host: 'nas-01' },
    })
    vi.mocked(apiClient.put).mockResolvedValue({ data: updated } as never)
    const wrapper = await render('admin', POWER)
    const card = wrapper.findComponent({ name: 'DependencyMachineCard' })
    expect(card.text()).toContain('Its own machine')

    await startEditingSection(card as unknown as Wrapper)
    await card.findComponent({ name: 'BaseSegmented' }).vm.$emit('update:modelValue', 'shared')
    await flushPromises()
    await card.get('#dependency-machine-repo-host').setValue('9')
    await clickSectionButton(card as unknown as Wrapper, 'Save')

    expect(apiClient.put).toHaveBeenCalledWith('/dependency-hosts/3/machine', {
      repo_host_id: 9,
    })
    expect(card.text()).toContain('nas-01')
    // The pane now shows the repository host's machine.
    expect(apiClient.get).toHaveBeenCalledWith('/machines/20')
  })

  it('leaves the dependency in place when removing it is cancelled', async () => {
    const wrapper = await render()
    await startRemove(wrapper)
    expect(document.body.querySelector('.modal-dialog')).not.toBeNull()

    dialogButton('Cancel').click()
    await flushPromises()

    expect(document.body.querySelector('.modal-dialog')).toBeNull()
    expect(apiClient.delete).not.toHaveBeenCalled()
    expect(wrapper.get('h1').text()).toBe('nas-media')
  })
})
