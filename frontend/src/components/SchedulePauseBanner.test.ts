// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount, type VueWrapper } from '@vue/test-utils'
import { pushWs, resetWsMock } from '../test-utils/wsMock'

vi.mock('../composables/useWebSocket', () => import('../test-utils/wsMock'))
vi.mock('../api/schedulePause', () => ({ getSchedulePause: vi.fn(), resumeSchedules: vi.fn() }))
const auth = { isAdmin: true }
vi.mock('../stores/auth', () => ({ useAuthStore: () => auth }))
const toastError = vi.fn()
vi.mock('../composables/useToast', () => ({ useToast: () => ({ error: toastError }) }))

import { getSchedulePause, resumeSchedules } from '../api/schedulePause'
import type { SchedulePauseResponse } from '../types/generated'
import SchedulePauseBanner from './SchedulePauseBanner.vue'

const NOW = new Date('2026-12-25T14:00:00Z')
const HOUR = 3_600_000

function inHours(hours: number): { paused_until: string } {
  return { paused_until: new Date(NOW.getTime() + hours * HOUR).toISOString() }
}

let wrapper: VueWrapper | null = null

async function open(): Promise<VueWrapper> {
  wrapper = mount(SchedulePauseBanner)
  await flushPromises()
  return wrapper
}

describe('SchedulePauseBanner', () => {
  beforeEach(() => {
    vi.useFakeTimers({ now: NOW })
    vi.resetAllMocks()
    resetWsMock()
    auth.isAdmin = true
  })

  afterEach(() => {
    wrapper?.unmount()
    wrapper = null
    vi.useRealTimers()
  })

  it('shows nothing until schedules are paused', async () => {
    vi.mocked(getSchedulePause).mockResolvedValue({ paused_until: null })
    const w = await open()
    expect(w.find('[data-testid="schedule-pause"]').exists()).toBe(false)

    vi.mocked(getSchedulePause).mockResolvedValue(inHours(4))
    pushWs('DataChanged', null)
    await flushPromises()
    expect(w.text()).toContain('All schedules are paused until Dec 25')
  })

  it('goes away when the pause ends by itself', async () => {
    vi.mocked(getSchedulePause).mockResolvedValue(inHours(1))
    const w = await open()

    vi.mocked(getSchedulePause).mockResolvedValue({ paused_until: null })
    await vi.advanceTimersByTimeAsync(HOUR)
    expect(w.find('[data-testid="schedule-pause"]').exists()).toBe(true)
    await vi.advanceTimersByTimeAsync(1000)
    expect(w.find('[data-testid="schedule-pause"]').exists()).toBe(false)
  })

  it('does not ask again and again during a pause longer than a timer', async () => {
    vi.mocked(getSchedulePause).mockResolvedValue(inHours(60 * 24))
    await open()
    await vi.advanceTimersByTimeAsync(24 * HOUR)
    expect(getSchedulePause).toHaveBeenCalledTimes(1)
  })

  it('lets an admin resume', async () => {
    vi.mocked(getSchedulePause).mockResolvedValue(inHours(4))
    let answer: (pause: SchedulePauseResponse) => void = () => undefined
    vi.mocked(resumeSchedules).mockReturnValue(new Promise((resolve) => (answer = resolve)))
    const w = await open()
    await w.get('button').trigger('click')
    expect(w.get('button').text()).toBe('Resuming...')
    answer({ paused_until: null })
    await flushPromises()
    expect(w.find('[data-testid="schedule-pause"]').exists()).toBe(false)
  })

  it('stays and says why when resuming fails', async () => {
    vi.mocked(getSchedulePause).mockResolvedValue(inHours(4))
    vi.mocked(resumeSchedules).mockRejectedValue(new Error('no connection'))
    const w = await open()
    await w.get('button').trigger('click')
    await flushPromises()
    expect(toastError).toHaveBeenCalledWith('Resume schedules: no connection')
    expect(w.get('button').text()).toBe('Resume')
  })

  it('offers no button to others, and stays away when the lookup fails', async () => {
    auth.isAdmin = false
    vi.mocked(getSchedulePause).mockResolvedValue(inHours(4))
    const w = await open()
    expect(w.find('button').exists()).toBe(false)

    vi.mocked(getSchedulePause).mockRejectedValue(new Error('down'))
    const other = mount(SchedulePauseBanner)
    await flushPromises()
    expect(other.find('[data-testid="schedule-pause"]').exists()).toBe(false)
    other.unmount()
  })
})
