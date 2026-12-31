// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { effectScope, type Component, type EffectScope } from 'vue'
import { flushPromises, type VueWrapper } from '@vue/test-utils'
import { renderWithPlugins } from '../test-utils'
import { makeProtection, makeRule } from '../test-utils/protection'
import { resetWsMock } from '../test-utils/wsMock'

vi.mock('../composables/useWebSocket', () => import('../test-utils/wsMock'))
vi.mock('../api/protection', () => ({ listHostProtection: vi.fn() }))

import { listHostProtection } from '../api/protection'
import { collectProtection } from '../composables/useProtection'
import type { HostProtection } from '../types/generated'
import ProtectionBadge from './ProtectionBadge.vue'
import ProtectionBreakdown from './ProtectionBreakdown.vue'
import ProtectionScores from './ProtectionScores.vue'

let app: EffectScope

async function mount(
  component: Component,
  hosts: HostProtection[],
  props: Record<string, unknown> = { agentId: 3 },
): Promise<VueWrapper> {
  vi.mocked(listHostProtection).mockResolvedValue(hosts)
  const wrapper = renderWithPlugins(component, { props })
  await flushPromises()
  return wrapper
}

beforeEach(() => {
  vi.resetAllMocks()
  resetWsMock()
  localStorage.clear()
  app = effectScope()
  app.run(collectProtection)
})

afterEach(() => app.stop())

describe('ProtectionBadge', () => {
  it('shows the score of its host and names what is missing', async () => {
    const wrapper = await mount(ProtectionBadge, [], { host: makeProtection() })
    const badge = wrapper.get('.badge--warning')
    expect(badge.text()).toMatch(/^Protection\s+72%$/)
    expect(badge.attributes('title')).toBe('Protection score 72%. Missing: Second copy')
  })

  it('has an icon instead of the word in a list', async () => {
    const wrapper = await mount(ProtectionBadge, [], { host: makeProtection(), compact: true })
    expect(wrapper.text()).toBe('72%')
    expect(wrapper.find('svg[aria-label="Protection"]').exists()).toBe(true)
  })

  it('is absent for a host without a score', async () => {
    for (const host of [undefined, makeProtection({ score: null })]) {
      const wrapper = await mount(ProtectionBadge, [], { host })
      expect(wrapper.find('.badge').exists()).toBe(false)
    }
  })
})

describe('ProtectionBreakdown', () => {
  it('lists every rule with its reason, and links only what is missing', async () => {
    const other = makeProtection({ agent_id: 4, score: 10, rules: [] })
    const wrapper = await mount(ProtectionBreakdown, [other, makeProtection()])
    expect(wrapper.findAll('tbody tr').map((row) => row.attributes('data-rule'))).toEqual([
      'second_copy',
      'recent_backup',
    ])
    const missing = wrapper.get('[data-rule="second_copy"]').text()
    expect(missing).toContain('nightly backs up to nas alone')
    expect(missing).toContain('0 of 15')
    expect(wrapper.findAll('tbody a')).toHaveLength(1)
    expect(wrapper.get('tbody a').attributes('aria-label')).toBe('Fix: Second copy')
    expect(wrapper.text()).toContain('72%')
    expect(wrapper.text()).not.toContain('you may see')
  })

  it('leaves out what the host has no need of', async () => {
    const wrapper = await mount(ProtectionBreakdown, [
      makeProtection({
        rules: [
          makeRule(),
          makeRule({ rule: 'databases', outcome: 'not_applicable' }),
          makeRule({ rule: 'offsite_copy', outcome: 'unknown' }),
        ],
      }),
    ])
    expect(wrapper.findAll('tbody tr').map((row) => row.attributes('data-rule'))).toEqual([
      'offsite_copy',
      makeRule().rule,
    ])
    expect(wrapper.text()).not.toContain('Not needed')
  })

  it('says when it speaks only for what the user may see', async () => {
    const wrapper = await mount(ProtectionBreakdown, [
      makeProtection({ score: null, limited_view: true, rules: [] }),
    ])
    expect(wrapper.text()).toContain('Only the repositories you may see are taken into account.')
    expect(wrapper.text()).toContain('Not known yet')
  })
})

describe('ProtectionScores', () => {
  const names = (wrapper: VueWrapper): string[] =>
    wrapper.findAll('tbody tr td:first-child').map((cell) => cell.text())

  it('lists the lowest scores first and sorts the other way or by name', async () => {
    const wrapper = await mount(
      ProtectionScores,
      [
        makeProtection({ agent_id: 1, hostname: 'c', score: 90, rules: [makeRule()] }),
        makeProtection({ agent_id: 2, hostname: 'b', score: 20 }),
        makeProtection({ agent_id: 3, hostname: 'a', score: 90 }),
      ],
      {},
    )
    const [byScore, byName] = wrapper.findAll('.sort-controls button')
    expect(names(wrapper)).toEqual(['b', 'a', 'c'])
    await byScore.trigger('click')
    expect(names(wrapper)).toEqual(['a', 'c', 'b'])
    await byName.trigger('click')
    expect(names(wrapper)).toEqual(['a', 'b', 'c'])
    expect(wrapper.find('.protection-all').exists()).toBe(false)
  })

  it('tells two hosts of one name apart by their domain', async () => {
    const wrapper = await mount(
      ProtectionScores,
      [makeProtection({ hostname: 'edge', domain: 'dc1.example.com' })],
      {},
    )
    expect(names(wrapper)[0]).toMatch(/^edge\s+\(dc1\.example\.com\)$/)
  })

  it('shows ten hosts and links to the rest', async () => {
    const hosts = Array.from({ length: 11 }, (_, index) =>
      makeProtection({ agent_id: index, hostname: `host-${index}` }),
    )
    const wrapper = await mount(ProtectionScores, hosts, {})
    expect(names(wrapper)).toHaveLength(10)
    expect(wrapper.get('.protection-all').text()).toBe('All 11 hosts')
  })

  it('is absent while there is no host', async () => {
    expect((await mount(ProtectionScores, [], {})).find('section').exists()).toBe(false)
  })
})
