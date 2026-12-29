// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { beforeEach, describe, expect, it, vi } from 'vitest'
import { mount, type VueWrapper } from '@vue/test-utils'
import { createPinia, setActivePinia } from 'pinia'
import { createMemoryHistory, createRouter } from 'vue-router'
import AppLayout from './AppLayout.vue'
import { useUiStore } from '../stores/ui'

vi.mock('../composables/useTheme', () => ({ useTheme: () => ({ loadFromBackend: vi.fn() }) }))
vi.mock('../composables/useTimezone', () => ({
  useTimezone: () => ({ loadFromBackend: vi.fn() }),
}))
vi.mock('../components/BackendUnreachable.vue', () => ({ default: { render: () => null } }))

async function mountLayout(): Promise<VueWrapper> {
  const router = createRouter({
    history: createMemoryHistory(),
    routes: [{ path: '/:path(.*)*', component: { render: () => null } }],
  })
  await router.push('/')
  return mount(AppLayout, { global: { plugins: [router] } })
}

describe('AppLayout GitHub button', () => {
  beforeEach(() => {
    setActivePinia(createPinia())
  })

  it('opens the project page in a new tab', async () => {
    const link = (await mountLayout()).get('.sidebar-actions a[title="GitHub"]')

    expect(link.attributes('href')).toBe('https://github.com/alexmohr/assimilate')
    expect(link.attributes('target')).toBe('_blank')
    expect(link.attributes('rel')).toBe('noopener noreferrer')
    expect(link.text()).toBe('GitHub')
    expect(link.get('svg').attributes('width')).toBe('16')
  })

  it('keeps its icon and tooltip in the collapsed sidebar', async () => {
    useUiStore().sidebarCollapsed = true
    const wrapper = await mountLayout()

    expect(wrapper.classes()).toContain('collapsed')
    expect(wrapper.find('.sidebar-actions a[title="GitHub"] svg').exists()).toBe(true)
  })
})
