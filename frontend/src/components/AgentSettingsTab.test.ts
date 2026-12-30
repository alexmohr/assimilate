// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises } from '@vue/test-utils'
import { renderWithPlugins } from '../test-utils'
import { apiClient } from '../api/client'
import { machine } from '../test-utils/machineFixtures'
import AgentSettingsTab from './AgentSettingsTab.vue'
import type { AgentRow } from '../types/agent'

vi.mock('../api/client', () => ({
  apiClient: { get: vi.fn(), put: vi.fn(), post: vi.fn(), delete: vi.fn() },
}))

const AGENT = {
  id: 1,
  hostname: 'web-01',
  display_name: 'Production Web',
  agent_version: '1.0.0',
  agent_git_sha: 'abc1234',
  agent_build_time: '2026-05-01',
  created_at: '2026-01-01T00:00:00Z',
  last_seen_at: '2026-06-01T00:00:00Z',
  is_imported: false,
  default_backup_paths: [],
  default_exclude_patterns: [],
  default_pre_backup_commands: [],
  default_post_backup_commands: [],
  default_file_change_patterns_raw: '',
  machine_id: 20,
  power: {
    wake: {
      wake_enabled: false,
      wake_mac_address: null,
      wake_broadcast_address: null,
      wake_timeout_seconds: 180,
      shutdown_after_backup: false,
    },
    start_agent_enabled: false,
    stop_agent_after_backup: false,
    ssh_host: null,
    ssh_port: 22,
    agent_service_name: 'assimilate-agent',
  },
} as unknown as AgentRow

function mount(props: Record<string, unknown> = {}, mode: 'server' | 'desktop' | null = null) {
  return renderWithPlugins(AgentSettingsTab, {
    storeState: { systemMode: { mode } },
    props: {
      agent: AGENT,
      section: 'identity',
      isAdmin: true,
      regenLoading: false,
      ...props,
    },
  })
}

function sectionTitles(wrapper: ReturnType<typeof mount>): string[] {
  return wrapper.findAll('.accordion-title').map((t) => t.text())
}

/** The sections whose body is showing. */
function openSections(wrapper: ReturnType<typeof mount>): string[] {
  return wrapper.findAll('.accordion-head[aria-expanded="true"]').map((h) => h.text())
}

function clickButton(wrapper: ReturnType<typeof mount>, label: string) {
  const button = wrapper.findAll('button').find((b) => b.text().trim() === label)
  if (!button) throw new Error(`no "${label}" button`)
  return button.trigger('click')
}

describe('AgentSettingsTab', () => {
  beforeEach(() => {
    vi.mocked(apiClient.get)
      .mockReset()
      .mockImplementation(((url: string) => {
        // The Power & dependencies pane loads the agent's machine and lists
        // its required dependencies.
        if (url === '/machines/20') return Promise.resolve({ data: machine() })
        return Promise.resolve(
          url.endsWith('/dependencies') ? { data: { dependency_host_ids: [] } } : { data: [] },
        )
      }) as never)
  })

  // Virtual machines, databases and the backup defaults (now Sources ›
  // Files) moved to the Sources tab and tags into the page header, so
  // Settings holds only what configures the agent.
  it('lists every settings section for an admin', () => {
    expect(sectionTitles(mount())).toEqual(['Identity', 'Host policy', 'Power & dependencies'])
  })

  // Power is admin-only, so it is absent rather than present-and-disabled.
  // The host policy is for everyone: what a host refuses explains failures
  // anyone can see.
  it('hides the admin-only sections from everyone else', () => {
    expect(sectionTitles(mount({ isAdmin: false }))).toEqual(['Identity', 'Host policy'])
  })

  it('shows the host policy in a section of its own', () => {
    const wrapper = mount({ section: 'policy' })
    expect(openSections(wrapper)).toEqual(['Host policy'])
    expect(wrapper.findComponent({ name: 'HostPolicyPane' }).exists()).toBe(true)
    expect(mount().findComponent({ name: 'HostPolicyPane' }).exists()).toBe(false)
  })

  // Hiding the nav button is not gating: `?section=` comes straight from the
  // URL, so a non-admin can ask for a pane they have no button for by typing
  // it. The pane has to be absent, not just unreachable by clicking.
  it.each([
    ['tags', 'EntityTags'],
    ['power', 'MachinePane'],
  ])('does not render the %s pane for a non-admin who asks for it', (section, component) => {
    const wrapper = mount({ isAdmin: false, section })
    expect(wrapper.findComponent({ name: component }).exists()).toBe(false)
  })

  it('says which borg 2 the host has', () => {
    const borg2 = (status: AgentRow['borg_2']): string => {
      const facts = mount({ agent: { ...AGENT, borg_2: status } }).get('.info-grid')
      const index = facts.findAll('dt').findIndex((dt) => dt.text() === 'Borg 2')
      return facts.findAll('dd')[index]!.text()
    }
    expect(borg2(null)).toBe('None reported')
    expect(borg2({ state: 'available', version: '2.0.0b25' })).toBe('2.0.0b25 (experimental)')
  })

  it('falls back to Identity when the requested section is not on offer', () => {
    const wrapper = mount({ isAdmin: false, section: 'tags' })
    expect(wrapper.text()).toContain('Hostname')
    expect(openSections(wrapper)).toEqual(['Identity'])
  })

  it('still renders the power pane for an admin', () => {
    expect(mount({ section: 'power' }).findComponent({ name: 'MachinePane' }).exists()).toBe(true)
  })

  // Tags live in the page header now, so even an admin asking for the old
  // section by URL lands on Identity rather than an empty pane.
  it('opens Identity for a stale tags link, since tags left Settings', () => {
    const wrapper = mount({ section: 'tags' })
    expect(wrapper.findComponent({ name: 'EntityTags' }).exists()).toBe(false)
    expect(openSections(wrapper)).toEqual(['Identity'])
  })

  describe('Power & dependencies', () => {
    beforeEach(() => {
      vi.mocked(apiClient.get).mockImplementation(async (url: string) => {
        if (url === '/machines/20') {
          return {
            data: machine({
              roles: {
                agent: { id: 1, hostname: 'web-01', domain: null },
                repo_host: null,
                dependencies: [],
              },
            }),
          }
        }
        if (url.endsWith('/dependencies')) return { data: { dependency_host_ids: [] } }
        return { data: [] }
      })
    })

    it("shows the agent's machine, its process and its required dependencies together", async () => {
      const wrapper = mount({ section: 'power' })
      await flushPromises()

      expect(apiClient.get).toHaveBeenCalledWith('/machines/20')
      expect(wrapper.findComponent({ name: 'MachinePowerSection' }).exists()).toBe(true)
      expect(wrapper.findComponent({ name: 'MachineAvailabilitySection' }).exists()).toBe(true)
      expect(wrapper.findComponent({ name: 'AgentProcessCard' }).exists()).toBe(true)
      expect(wrapper.findComponent({ name: 'AgentDependenciesCard' }).exists()).toBe(true)
    })

    it('forwards a saved agent from the process form', async () => {
      const wrapper = mount({ section: 'power' })
      await flushPromises()
      wrapper.findComponent({ name: 'AgentProcessCard' }).vm.$emit('saved', AGENT)
      await flushPromises()

      expect(wrapper.emitted('saved')).toEqual([[AGENT]])
    })

    it("tells the view the machine changed, so the agent's copy is reloaded", async () => {
      const wrapper = mount({ section: 'power' })
      await flushPromises()
      wrapper.findComponent({ name: 'MachinePane' }).vm.$emit('changed', machine())
      await flushPromises()

      expect(wrapper.emitted('machineChanged')).toHaveLength(1)
    })
  })

  // Backup defaults became the Sources tab's Files section, so an old
  // `?section=defaults` link lands on Identity instead of an empty pane.
  it('opens Identity for a stale defaults link, since the defaults moved to Sources', () => {
    const wrapper = mount({ section: 'defaults' })
    expect(wrapper.findComponent({ name: 'AgentDefaultsCard' }).exists()).toBe(false)
    expect(openSections(wrapper)).toEqual(['Identity'])
  })

  it('marks the current section', () => {
    const wrapper = mount({ section: 'power' })
    expect(openSections(wrapper)).toEqual(['Power & dependencies'])
  })

  it('asks the view to record the chosen section', async () => {
    const wrapper = mount()
    await wrapper
      .findAll('.accordion-head')
      .find((b) => b.text() === 'Power & dependencies')!
      .trigger('click')

    expect(wrapper.emitted('update:section')).toEqual([['power']])
    expect(openSections(wrapper)).toEqual(['Identity', 'Power & dependencies'])
  })

  // Deleting and hiding the host moved to the header's overflow menu.
  it('has no danger zone of its own', () => {
    const wrapper = mount()
    expect(wrapper.text()).not.toContain('Danger zone')
    expect(wrapper.findComponent({ name: 'AgentRemovalDialogs' }).exists()).toBe(false)
  })

  describe('identity', () => {
    it('shows the agent build details', () => {
      const text = mount().text()
      expect(text).toContain('1.0.0')
      expect(text).toContain('abc1234')
    })

    // A pane's lede is no longer a lone help icon: it is the pane's opening line.
    it('opens the identity pane with the host naming explanation', () => {
      const wrapper = mount()
      expect(wrapper.find('.pane-lede').text()).toBe(
        'How this host names itself, and what the server knows about it.',
      )
    })

    it('discloses what regenerating the token means behind its HelpHint', async () => {
      const wrapper = mount()
      await wrapper
        .find('[aria-label="Help: what a new token means for the agent"]')
        .trigger('click')
      expect(wrapper.find('.help-hint-pop').text()).toContain(
        'The agent stays disconnected until it is restarted with the new one.',
      )
    })

    it('opens the identity dialog from Edit', async () => {
      const wrapper = mount()
      await clickButton(wrapper, 'Edit')
      expect(wrapper.emitted('editIdentity')).toHaveLength(1)
    })

    it('asks the view to regenerate the token', async () => {
      const wrapper = mount()
      await clickButton(wrapper, 'Regenerate token')
      expect(wrapper.emitted('regenerateToken')).toHaveLength(1)
    })

    // The desktop app issues its agent a fresh token at every launch.
    it('leaves out the Connection section in desktop mode', () => {
      const wrapper = mount({}, 'desktop')
      expect(wrapper.text()).not.toContain('Connection')
      expect(wrapper.findAll('button').map((b) => b.text().trim())).not.toContain(
        'Regenerate token',
      )
    })

    it('disables the token button while a regeneration is in flight', () => {
      const wrapper = mount({ regenLoading: true })
      const button = wrapper.findAll('button').find((b) => b.text().includes('Regenerating'))
      expect(button!.attributes('disabled')).toBeDefined()
    })

    it('names the unknowns on an agent that has reported nothing', () => {
      const text = mount({
        agent: {
          ...AGENT,
          display_name: null,
          agent_version: null,
          agent_git_sha: null,
          agent_build_time: null,
          created_at: null,
          last_seen_at: null,
        },
      }).text()

      expect(text).toContain('Not set')
      expect(text).toContain('Unknown')
      expect(text).toContain('Never')
    })

    // Aliases are other names this host answers to, so they sit with the
    // hostname rather than behind a sub-nav entry of their own.
    it('shows the hostname aliases alongside the hostname', async () => {
      vi.mocked(apiClient.get).mockResolvedValue({
        data: [{ id: 7, pattern: 'web-*' }],
      } as never)
      const wrapper = mount()
      await flushPromises()

      expect(wrapper.findComponent({ name: 'AgentHostnameAliases' }).exists()).toBe(true)
      expect(wrapper.text()).toContain('Hostname aliases')
      expect(wrapper.text()).toContain('web-*')
      expect(wrapper.find('input[placeholder="e.g. myhost* or host-??"]').exists()).toBe(true)
    })

    it('keeps the aliases read-only for an imported host', async () => {
      const wrapper = mount({ agent: { ...AGENT, is_imported: true } })
      await flushPromises()

      expect(wrapper.findComponent({ name: 'AgentHostnameAliases' }).exists()).toBe(true)
      expect(wrapper.find('input[placeholder="e.g. myhost* or host-??"]').exists()).toBe(false)
    })

    // An imported host has no agent to hold a token or report a build.
    it('omits the connection card and build rows for an imported host', () => {
      const wrapper = mount({ agent: { ...AGENT, is_imported: true } })
      expect(wrapper.text()).not.toContain('Connection')
      expect(wrapper.text()).not.toContain('Agent version')
      expect(wrapper.findAll('button').some((b) => b.text().trim() === 'Edit')).toBe(false)
    })
  })

  // The view renames the agent, then offers to keep the old hostname as a
  // pattern; accepting that has to refresh the list this tab owns.
  it('reloads the alias list on request', async () => {
    const wrapper = mount()
    await flushPromises()
    vi.mocked(apiClient.get).mockClear()

    await (wrapper.vm as unknown as { reloadAliases: (h: string) => Promise<void> }).reloadAliases(
      'renamed-host',
    )
    await flushPromises()

    expect(apiClient.get).toHaveBeenCalledWith(
      expect.stringContaining('renamed-host/hostname-patterns'),
      expect.anything(),
    )
  })
})
