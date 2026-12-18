// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { describe, expect, it } from 'vitest'
import { mount } from '@vue/test-utils'
import AgentUpgradeBanner from './AgentUpgradeBanner.vue'
import type { UpgradeHostState, UpgradeRolloutResponse } from '../types/generated'

function rollout(
  states: UpgradeHostState[],
  state: UpgradeRolloutResponse['state'],
): UpgradeRolloutResponse {
  return {
    state,
    target_version: '0.2.0',
    concurrency: 2,
    hosts: states.map((s, i) => ({
      agent_id: i + 1,
      hostname: `host-${i + 1}`,
      domain: null,
      method: 'self_update',
      state: s,
      from_version: '0.1.0',
      error: null,
    })),
    started_at: '2026-12-17T10:00:00Z',
  }
}

describe('AgentUpgradeBanner', () => {
  it('counts the agents behind and offers to upgrade them', async () => {
    const wrapper = mount(AgentUpgradeBanner, {
      props: { behind: 3, targetVersion: '0.2.0', rollout: null },
    })
    expect(wrapper.text()).toContain(
      '3 agents run an older version than 0.2.0, the version this server ships.',
    )
    await wrapper.get('button').trigger('click')
    expect(wrapper.emitted('upgrade')).toHaveLength(1)
  })

  it('shows a running rollout instead, and reopens it', async () => {
    const wrapper = mount(AgentUpgradeBanner, {
      props: {
        behind: 3,
        targetVersion: '0.2.0',
        rollout: rollout(['done', 'fetching'], 'running'),
      },
    })
    expect(wrapper.text()).toContain('Upgrading 1 of 2 agents')
    await wrapper.get('button').trigger('click')
    expect(wrapper.emitted('view')).toHaveLength(1)
  })

  it('keeps a rollout that finished with failures, but not a clean one', () => {
    const failed = mount(AgentUpgradeBanner, {
      props: {
        behind: 1,
        targetVersion: '0.2.0',
        rollout: rollout(['done', 'failed'], 'finished'),
      },
    })
    expect(failed.text()).toContain('Upgrade finished with errors · 1 of 2 upgraded')

    const clean = mount(AgentUpgradeBanner, {
      props: { behind: 0, targetVersion: '0.2.0', rollout: rollout(['done'], 'finished') },
    })
    expect(clean.text()).toBe('')
  })
})
