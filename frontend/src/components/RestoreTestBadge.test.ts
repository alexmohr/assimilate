// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { effectScope, type EffectScope } from 'vue'
import { flushPromises, type VueWrapper } from '@vue/test-utils'
import { renderWithPlugins } from '../test-utils'
import { makeRestoreTest } from '../test-utils/restoreTest'
import { pushWs, resetWsMock, setWsStatus } from '../test-utils/wsMock'

vi.mock('../composables/useWebSocket', () => import('../test-utils/wsMock'))
vi.mock('../api/restoreTests', () => ({ listRestoreTests: vi.fn() }))

import { listRestoreTests } from '../api/restoreTests'
import { collectRestoreTests } from '../composables/useRestoreTests'
import type { RestoreTestScope } from '../utils/restoreTest'
import RestoreTestBadge from './RestoreTestBadge.vue'

async function mount(scope: RestoreTestScope): Promise<VueWrapper> {
  const wrapper = renderWithPlugins(RestoreTestBadge, { props: { scope } })
  await flushPromises()
  return wrapper
}

describe('RestoreTestBadge', () => {
  let app: EffectScope

  beforeEach(() => {
    vi.resetAllMocks()
    resetWsMock()
    app = effectScope()
    app.run(collectRestoreTests)
    vi.mocked(listRestoreTests).mockResolvedValue([
      makeRestoreTest(),
      makeRestoreTest({ hostname: 'db-01', repo_id: 6, state: 'failed' }),
    ])
  })

  afterEach(() => app.stop())

  it('shows only what concerns its page', async () => {
    expect((await mount({ repoId: 5 })).find('.badge--success').text()).toContain(
      'Verified restorable',
    )
    expect((await mount({ hostname: 'db-01' })).find('.badge--danger').text()).toBe(
      'Restore test failed',
    )
    expect((await mount({ scheduleId: 9 })).find('.badge').exists()).toBe(false)
  })

  it('follows changes the server announces, and those missed while offline', async () => {
    const wrapper = await mount({ repoId: 5 })
    vi.mocked(listRestoreTests).mockResolvedValue([makeRestoreTest({ state: 'stale' })])
    pushWs('DataChanged', undefined)
    await flushPromises()
    expect(wrapper.text()).toBe('Restore test overdue')

    setWsStatus('disconnected')
    await flushPromises()
    expect(listRestoreTests).toHaveBeenCalledTimes(2)
    vi.mocked(listRestoreTests).mockResolvedValue([makeRestoreTest({ state: 'failed' })])
    setWsStatus('connected')
    await flushPromises()
    expect(wrapper.text()).toBe('Restore test failed')
  })

  it('reads nothing while no page shows the tests', async () => {
    pushWs('DataChanged', undefined)
    await flushPromises()
    expect(listRestoreTests).not.toHaveBeenCalled()

    const wrapper = await mount({ repoId: 5 })
    wrapper.unmount()
    pushWs('DataChanged', undefined)
    await flushPromises()
    expect(listRestoreTests).toHaveBeenCalledOnce()
  })

  it('keeps what it showed when a read fails', async () => {
    const wrapper = await mount({ repoId: 5 })
    vi.mocked(listRestoreTests).mockRejectedValue(new Error('offline'))
    pushWs('DataChanged', undefined)
    await flushPromises()
    expect(wrapper.text()).toContain('Verified restorable')
  })
})
