// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount, type VueWrapper } from '@vue/test-utils'
import { createPinia, setActivePinia } from 'pinia'
import { createMemoryHistory, createRouter } from 'vue-router'
import AppLayout from './AppLayout.vue'
import { useAuthStore, type CurrentUserResponse } from '../stores/auth'
import { useUiStore } from '../stores/ui'

vi.mock('../composables/useTheme', () => ({ useTheme: () => ({ loadFromBackend: vi.fn() }) }))
vi.mock('../composables/useTimezone', () => ({
  useTimezone: () => ({ loadFromBackend: vi.fn() }),
}))
vi.mock('../components/BackendUnreachable.vue', () => ({ default: { render: () => null } }))

function signInAs(role: string): void {
  useAuthStore().user = {
    id: 1,
    username: 'sam',
    role,
    must_change_password: false,
  } as CurrentUserResponse
}

async function mountLayout(): Promise<VueWrapper> {
  const router = createRouter({
    history: createMemoryHistory(),
    routes: [{ path: '/:path(.*)*', component: { render: () => null } }],
  })
  await router.push('/')
  return mount(AppLayout, { global: { plugins: [router] } })
}

beforeEach(() => {
  localStorage.clear()
  setActivePinia(createPinia())
})

describe('AppLayout GitHub button', () => {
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

describe('AppLayout sidebar', () => {
  it('collapses and expands from its toggle', async () => {
    const wrapper = await mountLayout()

    await wrapper.get('button[aria-label="Collapse sidebar"]').trigger('click')
    expect(wrapper.classes()).toContain('collapsed')

    await wrapper.get('button[aria-label="Expand sidebar"]').trigger('click')
    expect(wrapper.classes()).not.toContain('collapsed')
  })

  it('opens from the mobile header and closes from the backdrop', async () => {
    const wrapper = await mountLayout()

    await wrapper.get('button[aria-label="Open menu"]').trigger('click')
    expect(wrapper.get('.sidebar').classes()).toContain('mobile-open')

    await wrapper.get('.backdrop').trigger('click')
    expect(wrapper.get('.sidebar').classes()).not.toContain('mobile-open')
  })

  it('closes the mobile sidebar on navigation', async () => {
    const wrapper = await mountLayout()
    await wrapper.get('button[aria-label="Open menu"]').trigger('click')

    await wrapper.get('a[href="/agents"]').trigger('click')
    await flushPromises()

    expect(wrapper.get('.sidebar').classes()).not.toContain('mobile-open')
  })

  it('unfolds the settings group', async () => {
    const wrapper = await mountLayout()
    const items = wrapper.get<HTMLElement>('.nav-group-items')
    expect(items.element.style.display).toBe('none')

    await wrapper.get('.nav-group-toggle').trigger('click')

    expect(items.element.style.display).toBe('')
  })

  it('offers the admin settings to admins only', async () => {
    signInAs('viewer')
    const viewer = await mountLayout()
    expect(viewer.find('a[href="/excludes"]').exists()).toBe(true)
    expect(viewer.find('a[href="/system"]').exists()).toBe(false)
    expect(viewer.find('a[href="/users"]').exists()).toBe(false)

    signInAs('admin')
    const admin = await mountLayout()
    for (const path of [
      '/locations',
      '/system',
      '/database-storage',
      '/server-backup',
      '/users',
      '/audit-log',
    ]) {
      expect(admin.find(`a[href="${path}"]`).exists()).toBe(true)
    }
    expect(admin.get('.nav-subgroup-label').text()).toBe('Access Control')
  })

  it('signs out from the footer', async () => {
    signInAs('viewer')
    const logout = vi.spyOn(useAuthStore(), 'logout').mockResolvedValue()
    const wrapper = await mountLayout()

    await wrapper.get('button[title="Sign out"]').trigger('click')

    expect(logout).toHaveBeenCalledOnce()
  })
})
