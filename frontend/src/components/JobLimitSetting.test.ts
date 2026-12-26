// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { describe, expect, it } from 'vitest'
import { mount, type VueWrapper } from '@vue/test-utils'
import JobLimitSetting from './JobLimitSetting.vue'

function mountLimit(modelValue: number): VueWrapper {
  const wrapper: VueWrapper = mount(JobLimitSetting, {
    props: {
      id: 'limit',
      label: 'Per agent',
      help: 'Jobs on one agent.',
      modelValue,
      'onUpdate:modelValue': (value: number) => wrapper.setProps({ modelValue: value }),
    },
  })
  return wrapper
}

function field(wrapper: VueWrapper): HTMLInputElement {
  return wrapper.get('input').element
}

describe('JobLimitSetting', () => {
  it('shows no limit as an empty field, and stores an empty field as none', async () => {
    const wrapper = mountLimit(0)
    expect(field(wrapper).value).toBe('')
    expect(field(wrapper).placeholder).toBe('No limit')

    await wrapper.get('input').setValue('4')
    expect(wrapper.props('modelValue')).toBe(4)
    await wrapper.get('input').setValue('')
    expect(wrapper.props('modelValue')).toBe(0)
  })

  it.each(['-1', '1.5', '1001'])('refuses %s', async (typed) => {
    const wrapper = mountLimit(2)
    await wrapper.get('input').setValue(typed)
    expect(wrapper.props('modelValue')).toBeNaN()
    expect(wrapper.text()).toContain('Use a whole number up to 1000.')
    expect(field(wrapper).value).toBe(typed)
  })

  it('refuses what the browser cannot read as a number', async () => {
    const wrapper = mountLimit(2)
    Object.defineProperty(field(wrapper), 'validity', { value: { badInput: true } })
    await wrapper.get('input').trigger('input')
    expect(wrapper.props('modelValue')).toBeNaN()
  })

  it('says what it counts', async () => {
    const wrapper = mountLimit(0)
    await wrapper.get('.help-hint-btn').trigger('click')
    expect(wrapper.text()).toContain('Jobs on one agent.')
  })

  it('follows a value set from outside', async () => {
    const wrapper = mountLimit(2)
    await wrapper.get('input').setValue('1001')
    await wrapper.setProps({ modelValue: 3 })
    expect(field(wrapper).value).toBe('3')
    await wrapper.setProps({ modelValue: 0 })
    expect(field(wrapper).value).toBe('')
  })
})
