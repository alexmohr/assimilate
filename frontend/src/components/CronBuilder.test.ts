// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import CronBuilder from './CronBuilder.vue'
import { previewCron } from '../api/schedules'
import { logger } from '../utils/logger'
import type * as CronModule from '../utils/cron'
import type { CronPreviewResponse } from '../types/generated'

// Stands in for the server's validator: anything that is not five fields is
// rejected with the kind of message the server sends.
vi.mock('../api/schedules', () => ({
  previewCron: vi.fn(async (expr: string): Promise<CronPreviewResponse> =>
    expr.trim().split(/\s+/).length === 5
      ? {
          status: 'valid',
          next_runs: ['2026-01-01T02:00:00Z', '2026-01-02T02:00:00Z', '2026-01-03T02:00:00Z'],
        }
      : { status: 'invalid', error: 'invalid cron expression: expected 5 fields' },
  ),
}))

const mockPreviewCron = vi.mocked(previewCron)

vi.mock('../composables/useTimezone', () => ({
  getConfiguredTimezone: () => 'UTC',
}))

vi.mock('../utils/cron', async (importOriginal) => ({
  ...(await importOriginal<typeof CronModule>()),
  cronToHuman: (expr: string): string => {
    if (expr === '0 2 * * *') return 'Daily at 02:00'
    if (expr === '0 */6 * * *') return 'Every 6 hours'
    return ''
  },
}))

function mountCronBuilder(modelValue: string): ReturnType<typeof mount> {
  return mount(CronBuilder, {
    props: { modelValue },
  })
}

describe('CronBuilder', () => {
  beforeEach(() => {
    vi.clearAllMocks()
  })

  it('renders the cron expression input with the given modelValue', () => {
    const wrapper = mountCronBuilder('0 2 * * *')
    const input = wrapper.find('input.cron-input')
    expect(input.exists()).toBe(true)
    expect(input.attributes('value')).toBe('0 2 * * *')
  })

  it('renders the hint text', () => {
    const wrapper = mountCronBuilder('0 2 * * *')
    expect(wrapper.text()).toContain('minute hour day-of-month month day-of-week')
  })

  it('shows Helper toggle button', () => {
    const wrapper = mountCronBuilder('0 2 * * *')
    const btn = wrapper.find('button.helper-toggle')
    expect(btn.exists()).toBe(true)
    expect(btn.text()).toBe('Helper')
  })

  it('emits update:modelValue when user types in the input', async () => {
    const wrapper = mountCronBuilder('0 2 * * *')
    const input = wrapper.find('input.cron-input')
    const el = input.element as HTMLInputElement
    el.value = '0 3 * * *'
    await input.trigger('input')
    const emitted = wrapper.emitted('update:modelValue')
    expect(emitted).toBeTruthy()
    expect((emitted as string[][])[0][0]).toBe('0 3 * * *')
  })

  it('shows validation error for invalid cron expression', async () => {
    const wrapper = mountCronBuilder('invalid')
    await flushPromises()
    expect(wrapper.find('.cron-error').exists()).toBe(true)
  })

  it('does not show error for valid 5-field cron', () => {
    const wrapper = mountCronBuilder('0 2 * * *')
    expect(wrapper.find('.cron-error').exists()).toBe(false)
  })

  it('shows human description preview for valid cron', () => {
    const wrapper = mountCronBuilder('0 2 * * *')
    expect(wrapper.text()).toContain('Daily at 02:00')
  })

  it('toggles the helper panel when Helper button is clicked', async () => {
    const wrapper = mountCronBuilder('0 2 * * *')
    expect(wrapper.find('.helper-panel').exists()).toBe(false)
    await wrapper.find('button.helper-toggle').trigger('click')
    expect(wrapper.find('.helper-panel').exists()).toBe(true)
    expect(wrapper.find('button.helper-toggle').text()).toBe('Hide Helper')
  })

  it('emits the helper expression when Apply is clicked', async () => {
    const wrapper = mountCronBuilder('0 2 * * *')
    await wrapper.find('button.helper-toggle').trigger('click')
    await wrapper.find('button.helper-apply-btn').trigger('click')
    const emitted = wrapper.emitted('update:modelValue')
    expect(emitted).toBeTruthy()
  })

  it('parses daily cron into helper fields correctly', async () => {
    const wrapper = mountCronBuilder('0 2 * * *')
    await wrapper.find('button.helper-toggle').trigger('click')
    const select = wrapper.find('select.helper-select')
    expect(select.exists()).toBe(true)
    expect((select.element as HTMLSelectElement).value).toBe('daily')
  })

  it('parses hourly cron into helper fields correctly', async () => {
    const wrapper = mountCronBuilder('0 */6 * * *')
    await wrapper.find('button.helper-toggle').trigger('click')
    const select = wrapper.find('select.helper-select')
    expect((select.element as HTMLSelectElement).value).toBe('hourly')
  })

  describe('helper', () => {
    async function openHelper(modelValue: string): Promise<ReturnType<typeof mount>> {
      const wrapper = mountCronBuilder(modelValue)
      await wrapper.find('button.helper-toggle').trigger('click')
      return wrapper
    }

    const applyButton = 'button.helper-apply-btn'

    it.each([
      '0 2 * * 1-5',
      '0,30 2 * * *',
      '0 2 1,15 * *',
      '0 2 1-7 * *',
      '*/15 2 * * *',
      '0 2 * * MON',
      '0 2 * * 1,MON',
      '0 2 * 6 *',
      '0 2 1 * 1',
      '30 */6 * * *',
      '0 2 * * 8',
      '60 2 * * *',
      '0 2 * *',
    ])('leaves %s alone and says so', async (expr) => {
      const wrapper = await openHelper(expr)
      expect(wrapper.find('[role="status"]').text()).toContain("can't show this expression")
      expect(wrapper.find('.helper-panel').exists()).toBe(false)
      expect(wrapper.find(applyButton).exists()).toBe(false)
      expect(wrapper.emitted('update:modelValue')).toBeUndefined()
    })

    it.each([
      ['0 */6 * * *', '0 */6 * * *'],
      ['0 * * * *', '0 */1 * * *'],
      ['17 2 * * *', '17 2 * * *'],
      ['  05   02 * *  * ', '5 2 * * *'],
      ['0 2 * * 1,3,5', '0 2 * * 1,3,5'],
      ['0 2 * * 7', '0 2 * * 0'],
      ['0 2 31 * *', '0 2 31 * *'],
    ])('opens on %s without changing it, and applies %s', async (expr, applied) => {
      const wrapper = await openHelper(expr)
      expect(wrapper.find('[role="status"]').exists()).toBe(false)
      expect(wrapper.emitted('update:modelValue')).toBeUndefined()
      await wrapper.find(applyButton).trigger('click')
      expect(wrapper.emitted('update:modelValue')).toEqual([[applied]])
    })

    it('shows a minute that is not a multiple of five', async () => {
      const wrapper = await openHelper('17 2 * * *')
      const minute = wrapper.findAll('select.time-select')[1]?.element as HTMLSelectElement
      expect(minute.value).toBe('17')
      const minutes = [...minute.options].map((option) => Number(option.value))
      expect(minutes).toEqual([0, 5, 10, 15, 17, 20, 25, 30, 35, 40, 45, 50, 55])
    })

    it('selects Sunday for day 7 and can deselect it', async () => {
      const wrapper = await openHelper('0 2 * * 1,7')
      const selected = (): string[] => wrapper.findAll('.day-btn.selected').map((b) => b.text())
      expect(selected()).toEqual(['Mon', 'Sun'])
      await wrapper.findAll('.day-btn')[6]?.trigger('click')
      expect(selected()).toEqual(['Mon'])
    })

    it('follows the expression while it is open', async () => {
      const wrapper = await openHelper('0 2 * * *')
      await wrapper.setProps({ modelValue: '30 4 15 * *' })
      expect(wrapper.find('.helper-preview').text()).toBe('30 4 15 * *')
      await wrapper.setProps({ modelValue: '30 4 1,15 * *' })
      expect(wrapper.find('.helper-panel').exists()).toBe(false)
      await wrapper.setProps({ modelValue: '' })
      expect(wrapper.find(applyButton).exists()).toBe(true)
    })

    it.each([
      ['0 */6 * * *', ['', '0', '24', '1.5']],
      ['0 2 1 * *', ['', '0', '32', '1.5']],
    ])('does not apply an empty or out-of-range number to %s', async (expr, values) => {
      const wrapper = await openHelper(expr)
      for (const value of values) {
        await wrapper.find('input.helper-input').setValue(value)
        expect(wrapper.find(applyButton).attributes('disabled')).toBeDefined()
      }
      await wrapper.find('input.helper-input').setValue('12')
      expect(wrapper.find(applyButton).attributes('disabled')).toBeUndefined()
    })
  })

  describe('server-side preview', () => {
    afterEach(() => {
      vi.useRealTimers()
    })

    const display = (iso: string): string =>
      new Intl.DateTimeFormat(undefined, {
        timeZone: 'UTC',
        weekday: 'short',
        month: 'short',
        day: 'numeric',
        hour: '2-digit',
        minute: '2-digit',
      }).format(new Date(iso))

    it('shows the next runs the server computed', async () => {
      const wrapper = mountCronBuilder('0 2 * * MON-FRI')
      await flushPromises()
      expect(mockPreviewCron).toHaveBeenCalledWith('0 2 * * MON-FRI')
      const runs = wrapper.findAll('.next-run').map((r) => r.text())
      expect(runs).toHaveLength(3)
      expect(runs[0]).toContain(display('2026-01-01T02:00:00Z'))
      expect(wrapper.find('.cron-error').exists()).toBe(false)
    })

    it("shows the server's error message", async () => {
      const wrapper = mountCronBuilder('60 2 * *')
      await flushPromises()
      expect(wrapper.find('.cron-error').text()).toBe('invalid cron expression: expected 5 fields')
      expect(wrapper.find('.next-runs').exists()).toBe(false)
    })

    it('waits for typing to pause before asking the server again', async () => {
      vi.useFakeTimers()
      const wrapper = mountCronBuilder('0 2 * * *')
      await flushPromises()
      mockPreviewCron.mockClear()

      await wrapper.setProps({ modelValue: '0 3 * * *' })
      await wrapper.setProps({ modelValue: '0 4 * * *' })
      expect(mockPreviewCron).not.toHaveBeenCalled()

      await vi.advanceTimersByTimeAsync(300)
      expect(mockPreviewCron).toHaveBeenCalledTimes(1)
      expect(mockPreviewCron).toHaveBeenCalledWith('0 4 * * *')
    })

    it('ignores a response that arrives after a newer one was requested', async () => {
      vi.useFakeTimers()
      let resolveStale: (value: CronPreviewResponse) => void = () => {}
      mockPreviewCron.mockImplementationOnce(
        () => new Promise((resolve) => (resolveStale = resolve)),
      )
      const wrapper = mountCronBuilder('0 2 * * *')

      await wrapper.setProps({ modelValue: 'bad' })
      await vi.advanceTimersByTimeAsync(300)
      await flushPromises()
      resolveStale({ status: 'valid', next_runs: ['2026-01-01T02:00:00Z'] })
      await flushPromises()

      expect(wrapper.find('.cron-error').exists()).toBe(true)
      expect(wrapper.findAll('.next-run')).toHaveLength(0)
    })

    it('does not ask the server about an empty expression', async () => {
      mountCronBuilder('   ')
      await flushPromises()
      expect(mockPreviewCron).not.toHaveBeenCalled()
    })

    it('shows no next runs when the preview request fails', async () => {
      const warn = vi.spyOn(logger, 'warn').mockImplementation(() => {})
      mockPreviewCron.mockRejectedValueOnce(new Error('network down'))
      const wrapper = mountCronBuilder('0 2 * * *')
      await flushPromises()
      expect(wrapper.find('.next-runs').exists()).toBe(false)
      expect(warn).toHaveBeenCalledWith('cron preview failed', expect.any(Error))
    })

    it('drops an old error when checking a corrected expression fails', async () => {
      vi.useFakeTimers()
      vi.spyOn(logger, 'warn').mockImplementation(() => {})
      const wrapper = mountCronBuilder('60 2 * *')
      await flushPromises()
      expect(wrapper.find('.cron-error').exists()).toBe(true)

      mockPreviewCron.mockRejectedValueOnce(new Error('network down'))
      await wrapper.setProps({ modelValue: '0 2 * * *' })
      await vi.advanceTimersByTimeAsync(300)
      await flushPromises()

      expect(wrapper.find('.cron-error').exists()).toBe(false)
      expect(wrapper.find('.next-runs').exists()).toBe(false)
    })

    it('stops a pending check when the builder is removed', async () => {
      vi.useFakeTimers()
      const wrapper = mountCronBuilder('0 2 * * *')
      await flushPromises()
      mockPreviewCron.mockClear()
      await wrapper.setProps({ modelValue: '0 3 * * *' })
      wrapper.unmount()
      await vi.advanceTimersByTimeAsync(300)
      expect(mockPreviewCron).not.toHaveBeenCalled()
    })
  })
})
