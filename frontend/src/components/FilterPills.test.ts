// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { describe, expect, it } from 'vitest'
import { mount } from '@vue/test-utils'
import FilterPills from './FilterPills.vue'

type Filter = 'all' | 'failing' | 'idle'

function mountPills() {
  return mount(FilterPills<Filter>, {
    props: {
      pills: [
        { value: 'all', label: 'All', dot: null, count: 3 },
        { value: 'failing', label: 'Failing', dot: 'status-dot--danger', count: 1 },
        { value: 'idle', label: 'Idle', dot: '', count: 2 },
      ],
      modelValue: 'all',
      label: 'Filter things',
    },
  })
}

describe('FilterPills', () => {
  it('counts each filter and marks the one that is on', () => {
    const wrapper = mountPills()
    const buttons = wrapper.findAll('button')

    expect(wrapper.get('[role="group"]').attributes('aria-label')).toBe('Filter things')
    expect(buttons.map((b) => b.text())).toEqual(['All · 3', 'Failing · 1', 'Idle · 2'])
    expect(buttons.map((b) => b.attributes('aria-pressed'))).toEqual(['true', 'false', 'false'])
  })

  it('shows a toned dot, a plain dot or none', () => {
    const buttons = mountPills().findAll('button')

    expect(buttons[0].find('.status-dot').exists()).toBe(false)
    expect(buttons[1].get('.status-dot').classes()).toContain('status-dot--danger')
    expect(buttons[2].get('.status-dot').classes()).toEqual(['status-dot'])
  })

  it('reports the filter that was chosen', async () => {
    const wrapper = mountPills()
    await wrapper.findAll('button')[1].trigger('click')

    expect(wrapper.emitted('update:modelValue')).toEqual([['failing']])
  })
})
