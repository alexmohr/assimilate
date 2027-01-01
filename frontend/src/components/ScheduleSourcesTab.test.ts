// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises } from '@vue/test-utils'
import { renderWithPlugins } from '../test-utils'
import { getAgentDatabases } from '../api/databases'
import { getAgentVms } from '../api/vms'
import ScheduleSourcesTab from './ScheduleSourcesTab.vue'
import { DEFAULT_SCHEDULE_FORM_STATE } from '../types/scheduleForm'
import type { ScheduleAgentOverrides, ScheduleFormState } from '../types/scheduleForm'
import type { AgentRow } from '../types/agent'

// The pane counts the VMs and databases each host includes, to warn about
// hosts with none; answer with none found so no request goes out.
vi.mock('../api/vms', () => ({
  getAgentVms: vi.fn().mockResolvedValue({ vms: [] }),
}))
vi.mock('../api/databases', () => ({
  getAgentDatabases: vi.fn().mockResolvedValue({ sources: [] }),
}))

/** What the preview reads from each host. */
const HOST_FILES = {
  default_backup_paths: ['/etc'],
  default_pre_backup_commands: [],
  default_post_backup_commands: [],
}

const AGENTS = [
  { id: 10, hostname: 'web-server-01', display_name: 'Web Server', ...HOST_FILES },
  { id: 11, hostname: 'db-server-01', display_name: null, ...HOST_FILES },
] as unknown as AgentRow[]

/** A fresh copy, never the shared constant itself - the pane mutates it in place. */
function baseForm(): ScheduleFormState {
  return {
    ...DEFAULT_SCHEDULE_FORM_STATE,
    vm_snapshot_enabled: true,
    database_backup_enabled: true,
  }
}

function baseOverrides(): ScheduleAgentOverrides {
  return {
    usePerHostExcludes: false,
    perHostExcludes: {},
    usePerHostIncludes: false,
    perHostIncludes: {},
    usePerHostFileChangePatterns: false,
    perHostFileChangePatterns: {},
    usePerAgentCmds: false,
    perAgentPreCmds: {},
    perAgentPostCmds: {},
  }
}

function mount(props: Record<string, unknown> = {}) {
  return renderWithPlugins(ScheduleSourcesTab, {
    storeState: { auth: { user: { role: 'admin' } } },
    props: {
      section: 'files',
      agents: AGENTS,
      agentIds: [10, 11],
      agentLabel: (id: number) => AGENTS.find((a) => a.id === id)?.display_name ?? `#${id}`,
      form: baseForm(),
      overrides: baseOverrides(),
      usePerHostPaths: false,
      perHostSources: {},
      commit: vi.fn().mockResolvedValue(null),
      ...props,
    },
  })
}

function rowTitles(wrapper: ReturnType<typeof mount>): string[] {
  return wrapper.findAll('.pane-row .field-title').map((t) => t.text())
}

describe('ScheduleSourcesTab', () => {
  beforeEach(() => {
    vi.mocked(getAgentVms).mockClear()
    vi.mocked(getAgentDatabases).mockClear()
  })

  it("lists the same kinds of source as an agent's Sources tab, then the preview", () => {
    const heads = mount().findAll('.accordion-head')
    expect(heads.map((h) => h.text())).toEqual([
      'Files',
      'Virtual machines',
      'Databases',
      'What each host will back up',
    ])
    expect(heads.map((h) => h.attributes('aria-expanded'))).toEqual([
      'true',
      'false',
      'false',
      'false',
    ])
  })

  it('shows only the files in Files', async () => {
    const wrapper = mount()
    await flushPromises()
    expect(rowTitles(wrapper)).toEqual(['Files', "Run each host's backup commands"])
    expect(wrapper.find('table').exists()).toBe(false)
  })

  it('asks each host for its sources once, however many sections are open', async () => {
    const wrapper = mount()
    await wrapper.get('.accordion-tools button').trigger('click')
    await flushPromises()
    expect(wrapper.findAllComponents({ name: 'ScheduleSourcesPane' })).toHaveLength(4)
    expect(getAgentVms).toHaveBeenCalledTimes(2)
    expect(getAgentDatabases).toHaveBeenCalledTimes(2)
  })

  it.each([
    ['vms', 'Virtual machines', 'databases'],
    ['databases', 'Databases', 'vms'],
  ])('shows only its own switch and warning in %s', async (section, title, other) => {
    const wrapper = mount({ section })
    await flushPromises()
    expect(rowTitles(wrapper)).toEqual([title])
    expect(wrapper.find(`[data-testid="source-not-set-up-${section}"]`).exists()).toBe(true)
    expect(wrapper.find(`[data-testid="source-not-set-up-${other}"]`).exists()).toBe(false)
    expect(wrapper.find('.group-label').exists()).toBe(false)
  })

  it('shows only the table of hosts in the preview', async () => {
    const wrapper = mount({ section: 'preview' })
    await flushPromises()
    expect(rowTitles(wrapper)).toEqual([])
    expect(wrapper.findAll('tbody tr')).toHaveLength(2)
    expect(wrapper.find('.group-label').exists()).toBe(false)
  })

  it('says where to choose hosts when there are none to preview', () => {
    const wrapper = mount({ section: 'preview', agentIds: [] })
    expect(wrapper.find('table').exists()).toBe(false)
    expect(wrapper.text()).toContain('Choose them under Settings › Targets.')
  })

  it('reports the section that was opened', async () => {
    const wrapper = mount()
    await wrapper.findAll('.accordion-head')[2].trigger('click')
    expect(wrapper.emitted('update:section')).toEqual([['databases']])
  })

  it('renders the Files section via ScheduleSourcesPane, over the selected hosts', () => {
    const commit = vi.fn()
    const overrides = { ...baseOverrides(), usePerAgentCmds: true }
    const perHostSources = { 10: '/data' }
    const wrapper = mount({
      overrides,
      usePerHostPaths: true,
      perHostSources,
      commit,
    })
    const pane = wrapper.findComponent({ name: 'ScheduleSourcesPane' })
    expect(pane.exists()).toBe(true)
    expect(pane.props()).toMatchObject({
      agentIds: [10, 11],
      section: 'files',
      agents: AGENTS,
      overrides,
      usePerHostPaths: true,
      perHostSources,
      commit,
    })
  })

  it('propagates ScheduleSourcesPane updates for every model it edits', async () => {
    const wrapper = mount()
    const pane = wrapper.findComponent({ name: 'ScheduleSourcesPane' })

    const newForm = { ...baseForm(), files_mode: 'own' as const }
    const newOverrides = { ...baseOverrides(), clearPerHost: true }
    await pane.vm.$emit('update:form', newForm)
    await pane.vm.$emit('update:overrides', newOverrides)
    await pane.vm.$emit('update:usePerHostPaths', true)
    await pane.vm.$emit('update:perHostSources', { 11: '/srv' })

    expect(wrapper.emitted('update:form')?.at(-1)?.[0]).toEqual(newForm)
    expect(wrapper.emitted('update:overrides')?.at(-1)?.[0]).toEqual(newOverrides)
    expect(wrapper.emitted('update:usePerHostPaths')?.at(-1)?.[0]).toBe(true)
    expect(wrapper.emitted('update:perHostSources')?.at(-1)?.[0]).toEqual({ 11: '/srv' })
  })

  it("writes the schedule's own backup paths into the form and saves", async () => {
    const form = { ...baseForm(), files_mode: 'own' as const }
    const commit = vi.fn().mockResolvedValue(null)
    const wrapper = mount({ agentIds: [10, 11], form, commit })
    await wrapper
      .findAll('button')
      .find((b) => b.text() === 'Edit')!
      .trigger('click')
    await wrapper.find('#file-sources-paths').setValue('/data\n/etc')
    await wrapper
      .findAll('button')
      .find((b) => b.text() === 'Save')!
      .trigger('click')
    await flushPromises()

    expect(form.backup_sources).toBe('/data\n/etc')
    expect(commit).toHaveBeenCalledTimes(1)
  })

  it('writes into a per-host Backup Paths textarea in the Files section', async () => {
    const perHostSources: Record<number, string> = {}
    const wrapper = mount({
      agentIds: [10, 11],
      form: { ...baseForm(), files_mode: 'own' },
      usePerHostPaths: true,
      perHostSources,
    })
    await wrapper
      .findAll('button')
      .find((b) => b.text() === 'Edit')!
      .trigger('click')
    await wrapper.findAll('textarea')[0].setValue('/custom/path')
    // The form edits a copy until Save, like every other field in it.
    expect(perHostSources[10]).toBeUndefined()
    await wrapper
      .findAll('button')
      .find((b) => b.text() === 'Save')!
      .trigger('click')
    await flushPromises()
    expect(wrapper.emitted('update:perHostSources')?.at(-1)).toEqual([{ 10: '/custom/path' }])
  })
})
