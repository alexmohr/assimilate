// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { describe, expect, it } from 'vitest'
import type { VueWrapper } from '@vue/test-utils'
import { renderWithPlugins } from '../test-utils'
import DurationSetting from './DurationSetting.vue'

/** Mounts a row whose model writes back, as `v-model` does. */
function mountRow(props: Record<string, unknown>): VueWrapper {
  const wrapper: VueWrapper = renderWithPlugins(DurationSetting, {
    props: {
      id: 'row',
      label: 'Row',
      help: 'What it does.',
      'onUpdate:modelValue': (value: number) => wrapper.setProps({ modelValue: value }),
      ...props,
    },
  })
  return wrapper
}

const retention = (modelValue: number): VueWrapper =>
  mountRow({
    modelValue,
    baseUnit: 'days',
    units: ['days', 'weeks', 'years'],
    min: 1,
    max: 36500,
    defaultValue: 30,
    allowForever: true,
  })

const timeout = (modelValue: number): VueWrapper =>
  mountRow({
    modelValue,
    baseUnit: 'minutes',
    units: ['minutes', 'hours', 'days'],
    min: 15,
    max: 10080,
    defaultValue: 60,
  })

const model = (wrapper: VueWrapper): unknown => wrapper.props('modelValue' as never)

function shown(wrapper: VueWrapper): string {
  const select = wrapper.find('select').element as HTMLSelectElement
  const input = wrapper.find('input')
  const unit = select.selectedOptions[0]?.text.trim() ?? ''
  return input.exists() ? `${(input.element as HTMLInputElement).value} ${unit}` : unit
}

describe('DurationSetting', () => {
  it.each([
    [1, '1 day'],
    [30, '30 days'],
    [14, '2 weeks'],
    [365, '1 year'],
    [36500, '100 years'],
    [0, 'Forever'],
  ])('shows %i stored days as %s', (stored, text) => {
    expect(shown(retention(stored))).toBe(text)
  })

  it('keeps the number and changes the value when the unit changes', async () => {
    const wrapper = timeout(120)
    expect(shown(wrapper)).toBe('2 hours')
    await wrapper.find('select').setValue('days')
    expect(shown(wrapper)).toBe('2 days')
    expect(model(wrapper)).toBe(2880)
  })

  it('leaves the picked unit alone when a coarser one would fit', async () => {
    const wrapper = timeout(120)
    await wrapper.find('input').setValue('24')
    expect(shown(wrapper)).toBe('24 hours')
    expect(model(wrapper)).toBe(1440)
  })

  it('stores a fraction that is a whole number of the base unit, and no other', async () => {
    const wrapper = timeout(120)
    await wrapper.find('input').setValue('1.5')
    expect(model(wrapper)).toBe(90)

    await wrapper.find('select').setValue('minutes')
    await wrapper.find('input').setValue('20.5')
    expect(model(wrapper)).toBeNaN()
    expect(wrapper.find('[role="alert"]').text()).toBe('Must be a whole number of minutes.')
  })

  it.each([
    ['', 'Enter a number.'],
    ['14', 'At least 15 minutes.'],
    ['10081', 'At most 1 week.'],
  ])('refuses "%s" minutes and says why', async (typed, message) => {
    const wrapper = mountRow({
      modelValue: 16,
      baseUnit: 'minutes',
      units: ['minutes', 'hours', 'days', 'weeks'],
      min: 15,
      max: 10080,
      defaultValue: 60,
    })
    await wrapper.find('input').setValue(typed)
    expect(model(wrapper)).toBeNaN()
    const alert = wrapper.find('[role="alert"]')
    expect(alert.text()).toBe(message)
    const input = wrapper.find('input')
    expect(input.attributes('aria-invalid')).toBe('true')
    expect(input.attributes('aria-describedby')).toBe(alert.attributes('id'))
  })

  it('keeps the unit when the number is cleared and retyped', async () => {
    const wrapper = timeout(120)
    await wrapper.find('input').setValue('')
    await wrapper.find('input').setValue('3')
    expect(shown(wrapper)).toBe('3 hours')
    expect(model(wrapper)).toBe(180)
  })

  it('stores 0 only for Forever, never for a typed 0', async () => {
    const wrapper = retention(90)
    await wrapper.find('input').setValue('0')
    expect(model(wrapper)).toBeNaN()
    expect(wrapper.text()).toContain('At least 1 day.')

    await wrapper.find('select').setValue('forever')
    expect(model(wrapper)).toBe(0)
    expect(wrapper.find('input').exists()).toBe(false)
    expect(wrapper.find('label').attributes('for')).toBe('row-unit')
  })

  it('starts at 30 when Forever is changed to a length', async () => {
    const wrapper = retention(0)
    await wrapper.find('select').setValue('days')
    expect(shown(wrapper)).toBe('30 days')
    expect(model(wrapper)).toBe(30)
  })

  it('names the default only when the value differs from it, and goes back to it', async () => {
    const wrapper = timeout(120)
    expect(wrapper.text()).toContain('Default is 1 hour.')
    await wrapper.find('button[aria-label="Use default for Row"]').trigger('click')
    expect(shown(wrapper)).toBe('1 hour')
    expect(wrapper.text()).not.toContain('Default is')
  })

  it('follows a value set from outside, even over an invalid edit', async () => {
    const wrapper = timeout(120)
    await wrapper.find('input').setValue('')
    await wrapper.setProps({ modelValue: 45 })
    expect(shown(wrapper)).toBe('45 minutes')
  })
})
