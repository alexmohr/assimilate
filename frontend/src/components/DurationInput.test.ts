// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { describe, expect, it } from 'vitest'
import type { VueWrapper } from '@vue/test-utils'
import { renderWithPlugins } from '../test-utils'
import DurationInput from './DurationInput.vue'

/** Mounts a picker whose model writes back, as `v-model` does. */
function mount(props: Record<string, unknown>): VueWrapper {
  const wrapper: VueWrapper = renderWithPlugins(DurationInput, {
    props: {
      id: 'duration',
      label: 'Stop after',
      baseUnit: 'minutes',
      units: ['minutes', 'hours', 'days'],
      min: 1,
      'onUpdate:modelValue': (value: number) => wrapper.setProps({ modelValue: value }),
      ...props,
    },
  })
  return wrapper
}

const amount = (wrapper: VueWrapper): string =>
  (wrapper.find('#duration').element as HTMLInputElement).value
const unit = (wrapper: VueWrapper): string =>
  (wrapper.find('#duration-unit').element as HTMLSelectElement).value
const model = (wrapper: VueWrapper): unknown => wrapper.props('modelValue' as never)

describe('DurationInput', () => {
  it('shows a stored value in the unit it reads naturally in', () => {
    const wrapper = mount({ modelValue: 180 })
    expect([amount(wrapper), unit(wrapper)]).toEqual(['3', 'hours'])
  })

  /**
   * Clearing the number to retype it is an ordinary edit, and must not drop the
   * unit it was shown in: "30" typed into an hours field is 30 hours.
   */
  it('keeps the unit when the number is cleared and retyped', async () => {
    const wrapper = mount({ modelValue: 180 })
    await wrapper.find('#duration').setValue('')
    expect(unit(wrapper)).toBe('hours')
    expect(model(wrapper)).toBeNaN()

    await wrapper.find('#duration').setValue('30')
    expect(model(wrapper)).toBe(30 * 60)
  })

  it('names both halves', () => {
    const wrapper = mount({ modelValue: 5 })
    expect(wrapper.find('#duration').attributes('aria-label')).toBe('Stop after')
    expect(wrapper.find('#duration-unit').attributes('aria-label')).toBe('Stop after unit')
  })

  it.each([
    ['forever', 'Forever'],
    ['never', 'Never'],
    ['default', 'Schedule default'],
  ])('offers a stored 0 as "%s" when asked to', (zero, label) => {
    const wrapper = mount({ modelValue: 0, zero })
    const select = wrapper.find('#duration-unit')
    expect((select.element as HTMLSelectElement).selectedOptions[0].text.trim()).toBe(label)
    expect(select.attributes('aria-label')).toBe('Stop after')
    expect(wrapper.find('#duration').exists()).toBe(false)
  })

  it('offers no zero choice otherwise', () => {
    const options = mount({ modelValue: 5 }).findAll('option')
    expect(options.map((o) => o.text())).toEqual(['minutes', 'hours', 'days'])
  })

  it('greys out both halves when disabled', () => {
    const wrapper = mount({ modelValue: 5, disabled: true })
    expect(wrapper.find('#duration').attributes('disabled')).toBeDefined()
    expect(wrapper.find('#duration-unit').attributes('disabled')).toBeDefined()
  })
})
