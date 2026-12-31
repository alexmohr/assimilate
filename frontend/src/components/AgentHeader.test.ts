// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { describe, expect, it } from 'vitest'
import { renderWithPlugins } from '../test-utils'
import { clickMenuItemStartingWith, menuLabels, openMenu } from '../test-utils/overflowMenu'
import AgentHeader from './AgentHeader.vue'
import { policyReport } from '../test-utils/hostPolicyFixtures'
import type { AgentRow } from '../types/agent'

const AGENT = {
  id: 1,
  hostname: 'web-01',
  display_name: 'Production Web',
  agent_version: '1.0.0',
  agent_git_sha: 'abc1234',
  agent_build_time: '2026-05-01',
  created_at: '2026-01-01T00:00:00Z',
  last_seen_at: '2026-06-01T00:00:00Z',
  is_connected: true,
  is_imported: false,
  supports_restart: true,
  restart_unavailable_reason: null,
} as unknown as AgentRow

function mount(
  agentOverrides: Record<string, unknown> = {},
  props: Record<string, unknown> = {},
  mode: 'server' | 'desktop' | null = null,
) {
  return renderWithPlugins(AgentHeader, {
    storeState: { systemMode: { mode } },
    props: {
      agent: { ...AGENT, ...agentOverrides },
      powerPhase: null,
      deployLabel: null,
      canRedeploy: false,
      restartLoading: false,
      regenLoading: false,
      restartError: null,
      isAdmin: true,
      failedReportCount: 0,
      ...props,
    },
  })
}

/** Buttons on the header row itself. The overflow toggle is not one: it
    lives inside `OverflowMenu`'s own wrapper, so it is not a direct child. */
function visibleActions(wrapper: ReturnType<typeof mount>): string[] {
  return wrapper.findAll('.detail-actions > button').map((b) => b.text().trim())
}

describe('AgentHeader', () => {
  it('shows the hostname, display name and status', () => {
    const wrapper = mount()
    expect(wrapper.find('.detail-name').text()).toBe('web-01')
    expect(wrapper.find('.detail-subtitle').text()).toBe('Production Web')
    expect(wrapper.find('.badge--success').text()).toContain('Online')
  })

  it('has no documentation link beside the hostname', () => {
    expect(mount().find('.docs-link').exists()).toBe(false)
  })

  it('marks a disconnected agent offline', () => {
    expect(mount({ is_connected: false }).find('.badge--neutral').text()).toContain('Offline')
  })

  // A live power phase takes over the status badge - whether the agent is
  // still reporting itself online (mid shutdown) or not yet (mid wake).
  it('shows the power phase instead of Online/Offline while one is in flight', () => {
    const wrapper = mount({}, { powerPhase: { label: 'Waking host...', tone: 'info' } })
    const badge = wrapper.find('.badge--info')
    expect(badge.text()).toContain('Waking host...')
    expect(badge.classes()).toContain('badge--pulse')
    expect(wrapper.find('.badge--success').exists()).toBe(false)
  })

  it('falls back to Online/Offline once the power phase clears', () => {
    const wrapper = mount({ is_connected: true }, { powerPhase: null })
    expect(wrapper.find('.badge--success').text()).toContain('Online')
  })

  // The row used to hold up to eight identical ghost buttons. Now it holds
  // only the one thing that is actionable right now; everything else,
  // including navigation like Activity log, is one affordance away.
  it('keeps the visible row empty when no upgrade is available', () => {
    expect(visibleActions(mount())).toEqual([])
  })

  it('gives the accented slot to an available upgrade', () => {
    const wrapper = mount({}, { deployLabel: 'Upgrade' })
    expect(visibleActions(wrapper)).toEqual(['Upgrade agent'])
    expect(wrapper.find('.btn-primary').text()).toBe('Upgrade agent')
    expect(wrapper.find('.badge--info').text()).toBe('Upgrade available')
  })

  // Deploy is a first install rather than an upgrade, so it takes the slot
  // without claiming a newer build exists.
  it('does not claim an upgrade is available when the label is Deploy', () => {
    const wrapper = mount({}, { deployLabel: 'Deploy' })
    expect(wrapper.find('.btn-primary').text()).toBe('Deploy agent')
    expect(wrapper.find('.badge--info').exists()).toBe(false)
  })

  it('hides the rare actions until the overflow menu is opened', async () => {
    const wrapper = mount()
    expect(wrapper.findAll('.overflow-menu-item')).toHaveLength(0)

    await openMenu(wrapper)

    expect(menuLabels(wrapper)).toEqual([
      'Activity log',
      'Edit identity',
      'Deploy SSH key',
      'Regenerate token',
      'Restart agent',
      'Delete agent',
    ])
  })

  it('emits deploy from the visible row', async () => {
    const wrapper = mount({}, { deployLabel: 'Upgrade' })
    await wrapper
      .findAll('.detail-actions > button')
      .find((b) => b.text().trim() === 'Upgrade agent')!
      .trigger('click')

    expect(wrapper.emitted('deploy')).toHaveLength(1)
  })

  // Once an agent has been deployed at least once, Redeploy is always
  // reachable through the menu, regardless of whether an upgrade is also on
  // offer in the primary slot.
  it('offers Redeploy agent in the menu once the agent can be redeployed', async () => {
    const wrapper = mount({}, { canRedeploy: true })
    await openMenu(wrapper)
    expect(menuLabels(wrapper)).toEqual([
      'Activity log',
      'Edit identity',
      'Deploy SSH key',
      'Redeploy agent',
      'Regenerate token',
      'Restart agent',
      'Delete agent',
    ])
  })

  it('omits Redeploy agent from the menu until the agent can be redeployed', async () => {
    const wrapper = mount()
    await openMenu(wrapper)
    expect(menuLabels(wrapper)).not.toContain('Redeploy agent')
  })

  it('emits redeploy from the menu', async () => {
    const wrapper = mount({}, { canRedeploy: true })
    await openMenu(wrapper)
    await wrapper
      .findAll('.overflow-menu-item')
      .find((i) => i.text().trim() === 'Redeploy agent')!
      .trigger('click')

    expect(wrapper.emitted('redeploy')).toHaveLength(1)
  })

  it('emits activityLog from the menu', async () => {
    const wrapper = mount()
    await openMenu(wrapper)
    await wrapper
      .findAll('.overflow-menu-item')
      .find((i) => i.text().trim() === 'Activity log')!
      .trigger('click')

    expect(wrapper.emitted('activityLog')).toHaveLength(1)
  })

  // A failed run has no archive behind it, so clearing it out is safe - but
  // still admin-only, like every other destructive action, and absent
  // entirely rather than disabled when there is nothing to clear.
  describe('clean up failed backups', () => {
    it('is omitted when there are no failed reports', async () => {
      const wrapper = mount({}, { failedReportCount: 0 })
      await openMenu(wrapper)
      expect(menuLabels(wrapper).some((l) => l.startsWith('Clean up failed'))).toBe(false)
    })

    it('is omitted for a non-admin even with failed reports', async () => {
      const wrapper = mount({}, { isAdmin: false, failedReportCount: 3 })
      await openMenu(wrapper)
      expect(menuLabels(wrapper).some((l) => l.startsWith('Clean up failed'))).toBe(false)
    })

    it('shows the failed count for an admin', async () => {
      const wrapper = mount({}, { failedReportCount: 3 })
      await openMenu(wrapper)
      expect(menuLabels(wrapper)).toContain('Clean up failed backups (3)')
    })

    it('emits cleanFailedReports from the menu and closes it', async () => {
      const wrapper = mount({}, { failedReportCount: 3 })
      await openMenu(wrapper)
      await clickMenuItemStartingWith(wrapper, 'Clean up failed')

      expect(wrapper.emitted('cleanFailedReports')).toHaveLength(1)
      expect(wrapper.findAll('.overflow-menu-item')).toHaveLength(0)
    })
  })

  // Escape, an outside click and choosing an item all close the menu. That
  // behaviour belongs to OverflowMenu and is asserted once, in its own spec.

  it.each([
    ['Edit identity', 'editIdentity'],
    ['Deploy SSH key', 'deploySshKey'],
    ['Regenerate token', 'regenerateToken'],
    ['Restart agent', 'restart'],
    ['Delete agent', 'deleteAgent'],
  ])('emits %s from the menu', async (label, event) => {
    const wrapper = mount()
    await openMenu(wrapper)
    await wrapper
      .findAll('.overflow-menu-item')
      .find((i) => i.text().trim() === label)!
      .trigger('click')

    expect(wrapper.emitted(event)).toHaveLength(1)
    // Acting closes the menu, so no item has to remember to.
    expect(wrapper.findAll('.overflow-menu-item')).toHaveLength(0)
  })

  // Removing a host used to be the Settings tab's danger zone. It is still
  // admin-only, so it is absent rather than disabled for everyone else.
  it('offers no removal actions to a non-admin', async () => {
    const wrapper = mount({}, { isAdmin: false })
    await openMenu(wrapper)
    expect(menuLabels(wrapper)).not.toContain('Delete agent')
  })

  it('offers only Delete agent to a non-admin whose role allows it', async () => {
    const wrapper = mount({ is_hidden: true }, { isAdmin: false, canDelete: true })
    await openMenu(wrapper)
    expect(menuLabels(wrapper)).toContain('Delete agent')
    expect(menuLabels(wrapper)).not.toContain('Unhide agent')
    await clickMenuItemStartingWith(wrapper, 'Delete agent')
    expect(wrapper.emitted('deleteAgent')).toHaveLength(1)

    const imported = mount({ is_imported: true }, { isAdmin: false, canDelete: true })
    await openMenu(imported)
    expect(menuLabels(imported)).toEqual(['Activity log'])
  })

  // Restart is offered only where it can work: it needs a supervisor that
  // supports it and an agent that is reachable.
  it.each([
    [{ supports_restart: false }, 'unsupported'],
    [{ is_connected: false }, 'offline'],
  ])('omits Restart agent when the agent is %s', async (overrides) => {
    const wrapper = mount(overrides)
    await openMenu(wrapper)
    expect(menuLabels(wrapper)).not.toContain('Restart agent')
  })

  it('explains why restart is unavailable when the agent said so', async () => {
    const wrapper = mount({
      supports_restart: false,
      restart_unavailable_reason: 'not managed by systemd',
    })
    await openMenu(wrapper)
    expect(wrapper.find('.overflow-menu-note').text()).toBe('not managed by systemd')
  })

  // The desktop app's own agent never runs as a systemd service, so the note
  // would always say so, about an action the app never needs.
  // The desktop app issues its agent a fresh token at every launch; a token
  // regenerated from the menu would disconnect it until the app restarts.
  it('offers no Regenerate token in desktop mode', async () => {
    const wrapper = mount({}, {}, 'desktop')
    await openMenu(wrapper)
    expect(menuLabels(wrapper)).not.toContain('Regenerate token')
    expect(menuLabels(wrapper)).toContain('Deploy SSH key')
  })

  it('leaves out why restart is unavailable in desktop mode', async () => {
    const wrapper = mount(
      { supports_restart: false, restart_unavailable_reason: 'not managed by systemd' },
      {},
      'desktop',
    )
    await openMenu(wrapper)
    expect(wrapper.find('.overflow-menu-note').exists()).toBe(false)
    expect(menuLabels(wrapper)).not.toContain('Restart agent')
  })

  it('reports the build the agent is running', () => {
    const meta = mount().find('.detail-meta').text()
    expect(meta).toContain('1.0.0')
    expect(meta).toContain('abc1234')
  })

  describe('imported hosts', () => {
    const IMPORTED = { is_imported: true, agent_version: null, agent_git_sha: null }

    // An imported host has exactly one job: to stop being one.
    it('gives the primary slots to adoption', () => {
      expect(visibleActions(mount(IMPORTED))).toEqual(['Adopt', 'Merge into...'])
    })

    it('labels it imported rather than online or offline', () => {
      const wrapper = mount(IMPORTED)
      expect(wrapper.find('.badge--neutral').text()).toBe('Imported')
      expect(wrapper.find('.badge--success').exists()).toBe(false)
    })

    // There is no agent binary on an imported host, so rendering em dashes for
    // version and revision would imply one is there but silent.
    it('omits the agent build meta entirely', () => {
      const meta = mount(IMPORTED).find('.detail-meta').text()
      expect(meta).not.toContain('agent')
      expect(meta).not.toContain('rev')
      expect(meta).toContain('added')
    })

    it.each([
      ['Adopt', 'adopt'],
      ['Merge into...', 'merge'],
    ])('emits %s', async (label, event) => {
      const wrapper = mount(IMPORTED)
      await wrapper
        .findAll('.detail-actions > button')
        .find((b) => b.text().trim() === label)!
        .trigger('click')

      expect(wrapper.emitted(event)).toHaveLength(1)
    })

    it('disables Adopt while an adoption is in flight', () => {
      const wrapper = mount(IMPORTED, { adoptLoading: true })
      const adopt = wrapper
        .findAll('.detail-actions > button')
        .find((b) => b.text().trim() === 'Adopting...')
      expect(adopt).toBeDefined()
      expect(adopt!.attributes('disabled')).toBeDefined()
    })

    it('reaches the activity log through the menu instead', async () => {
      const wrapper = mount(IMPORTED)
      await openMenu(wrapper)
      await wrapper.find('.overflow-menu-item').trigger('click')

      expect(wrapper.emitted('activityLog')).toHaveLength(1)
    })

    it('offers no agent-only actions in the menu', async () => {
      const wrapper = mount(IMPORTED, { isAdmin: false })
      await openMenu(wrapper)
      expect(menuLabels(wrapper)).toEqual(['Activity log'])
    })

    // Nothing to delete but the archives, and hiding is the reversible option.
    it('offers hide and delete archives to an admin instead of delete agent', async () => {
      const wrapper = mount(IMPORTED)
      await openMenu(wrapper)
      expect(menuLabels(wrapper)).toEqual([
        'Activity log',
        'Hide agent',
        'Delete archives and remove',
      ])
    })

    it.each([
      ['Hide agent', 'hideAgent'],
      ['Delete archives and remove', 'deleteArchives'],
    ])('emits %s from the menu', async (label, event) => {
      const wrapper = mount(IMPORTED)
      await openMenu(wrapper)
      await wrapper
        .findAll('.overflow-menu-item')
        .find((i) => i.text().trim() === label)!
        .trigger('click')

      expect(wrapper.emitted(event)).toHaveLength(1)
    })

    // The agents list used to unhide a host from its row menu; that menu is
    // gone, so a hidden host comes back from here.
    it('offers Unhide agent instead of Hide agent once the host is hidden', async () => {
      const wrapper = mount({ ...IMPORTED, is_hidden: true })
      await openMenu(wrapper)
      expect(menuLabels(wrapper)).toEqual([
        'Activity log',
        'Unhide agent',
        'Delete archives and remove',
      ])

      await wrapper
        .findAll('.overflow-menu-item')
        .find((i) => i.text().trim() === 'Unhide agent')!
        .trigger('click')
      expect(wrapper.emitted('unhideAgent')).toHaveLength(1)
    })

    it('offers no Unhide agent to a non-admin', async () => {
      const wrapper = mount({ ...IMPORTED, is_hidden: true }, { isAdmin: false })
      await openMenu(wrapper)
      expect(menuLabels(wrapper)).not.toContain('Unhide agent')
    })
  })

  // A freshly created agent has connected but reported nothing about itself,
  // so every field in the meta strip is null at once.
  it('names the unknowns rather than leaving gaps', () => {
    const wrapper = mount({
      display_name: null,
      agent_version: null,
      agent_git_sha: null,
      agent_build_time: null,
      created_at: null,
      last_seen_at: null,
      is_connected: null,
    })

    expect(wrapper.find('.detail-subtitle').exists()).toBe(false)
    const meta = wrapper.find('.detail-meta').text()
    expect(meta).toContain('unknown')
    expect(meta).not.toContain('rev')
    expect(meta).not.toContain('seen')
    // A null connection state is not a connection.
    expect(wrapper.find('.badge--neutral').text()).toContain('Offline')
  })

  it('surfaces a failed restart', () => {
    expect(mount({}, { restartError: 'connection refused' }).find('.form-error').text()).toBe(
      'connection refused',
    )
  })

  it('marks a host whose policy narrows what the server may do', () => {
    const badges = (agent: Record<string, unknown>): string[] =>
      mount(agent)
        .findAll('.badge')
        .map((b) => b.text())
    expect(badges({ host_policy: policyReport({}, { restore: 'staging' }) })).toContain(
      'Locked down',
    )
    expect(badges({ host_policy: policyReport() })).not.toContain('Locked down')
    expect(badges({ host_policy: null })).not.toContain('Locked down')
  })
})
