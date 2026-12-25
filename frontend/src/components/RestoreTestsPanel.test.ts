// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { effectScope, type EffectScope } from 'vue'
import { flushPromises, type VueWrapper } from '@vue/test-utils'
import { mockToast, resetToastSpies, toastSpies } from '../test-utils/sharedMocks'
import { makeRestoreTest } from '../test-utils/restoreTest'

vi.mock('../composables/useWebSocket', () => import('../test-utils/wsMock'))
vi.mock('../composables/useToast', () => mockToast())
vi.mock('../api/restoreTests', () => ({ listRestoreTests: vi.fn(), runRestoreTestNow: vi.fn() }))

import { listRestoreTests, runRestoreTestNow } from '../api/restoreTests'
import { collectRestoreTests } from '../composables/useRestoreTests'
import { renderWithPlugins } from '../test-utils'
import { buttonLabelled } from '../test-utils/dom'
import RestoreTestsPanel from './RestoreTestsPanel.vue'

async function mount(intervalDays = 7): Promise<VueWrapper> {
  const wrapper = renderWithPlugins(RestoreTestsPanel, {
    props: { scheduleId: 1, intervalDays },
  })
  await flushPromises()
  return wrapper
}

describe('RestoreTestsPanel', () => {
  let app: EffectScope

  beforeEach(() => {
    app = effectScope()
    app.run(collectRestoreTests)
    vi.resetAllMocks()
    resetToastSpies()
    vi.mocked(listRestoreTests).mockResolvedValue([])
  })

  afterEach(() => app.stop())

  it('lists what the latest test of each target found', async () => {
    vi.mocked(listRestoreTests).mockResolvedValue([
      makeRestoreTest(),
      makeRestoreTest({
        agent_id: 4,
        hostname: 'db-01',
        state: 'failed',
        last_status: 'failed',
        last_error: 'Data integrity error',
      }),
      makeRestoreTest({
        agent_id: 5,
        hostname: 'new-01',
        state: 'pending',
        running: true,
        last_status: null,
        last_archive_name: null,
        last_finished_at: null,
      }),
      makeRestoreTest({ schedule_id: 2, hostname: 'elsewhere' }),
    ])
    const rows = (await mount()).findAll('tbody tr')
    expect(rows).toHaveLength(3)
    expect(rows[0].text()).toContain('Verified restorable')
    expect(rows[0].text()).toContain('50 files verified')
    expect(rows[0].find('[title="web-01-2026-05-30"]').exists()).toBe(true)
    expect(rows[1].find('.badge--danger').text()).toBe('Restore test failed')
    expect(rows[1].text()).toContain('Data integrity error')
    expect(rows[2].find('.badge--accent').text()).toBe('Testing...')
    expect(rows[2].text()).toContain('Never')
  })

  it('says how often it tests, and shows no table without targets', async () => {
    const wrapper = await mount()
    expect(wrapper.text()).toContain('every 7 days')
    expect(wrapper.find('table').exists()).toBe(false)
    expect((await mount(1)).text()).toContain('every day')
  })

  it('starts a test on request', async () => {
    const wrapper = await mount()
    let finish = (): void => {}
    vi.mocked(runRestoreTestNow).mockReturnValue(new Promise((resolve) => (finish = resolve)))
    await buttonLabelled(wrapper, 'Test now').trigger('click')
    expect(runRestoreTestNow).toHaveBeenCalledWith(1)
    expect(buttonLabelled(wrapper, 'Starting...').attributes('disabled')).toBeDefined()
    finish()
    await flushPromises()
    expect(toastSpies.success).toHaveBeenCalledOnce()

    vi.mocked(runRestoreTestNow).mockRejectedValue(new Error('nothing to test'))
    await buttonLabelled(wrapper, 'Test now').trigger('click')
    await flushPromises()
    expect(toastSpies.error).toHaveBeenCalledWith('nothing to test')
    expect(buttonLabelled(wrapper, 'Test now').attributes('disabled')).toBeUndefined()
  })
})
