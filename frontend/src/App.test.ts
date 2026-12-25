// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import { defineComponent, h, type Component } from 'vue'
import { createRouter, createMemoryHistory, type Router } from 'vue-router'
import App from './App.vue'
import { collectHookOutput } from './composables/useHookOutputCache'
import { collectProtection } from './composables/useProtection'
import { collectRestoreTests } from './composables/useRestoreTests'
import { storeErrorDetails } from './utils/errorDetails'

vi.mock('./composables/useHookOutputCache', () => ({ collectHookOutput: vi.fn() }))
vi.mock('./composables/useProtection', () => ({ collectProtection: vi.fn() }))
vi.mock('./composables/useRestoreTests', () => ({ collectRestoreTests: vi.fn() }))
vi.mock('./layouts/AppLayout.vue', () => ({ default: { render: () => 'app layout' } }))
vi.mock('./components/ToastContainer.vue', () => ({ default: { render: () => null } }))
vi.mock('./components/HostKeyConfirmDialog.vue', () => ({ default: { render: () => null } }))
vi.mock('./utils/errorDetails', () => ({ storeErrorDetails: vi.fn() }))
vi.mock('./utils/logger', () => ({ logger: { error: vi.fn() } }))

/** A page that fails to render with `error`. */
function failingPage(error: Error): Component {
  return defineComponent({
    setup() {
      return () => {
        throw error
      }
    },
  })
}

/** Mounts the app on `path`, with `login` rendered outside the layout. */
async function mountApp(path: string, login: Component = { render: () => h('p', 'login page') }) {
  const page = { render: () => null }
  const router: Router = createRouter({
    history: createMemoryHistory(),
    routes: [
      { path: '/', component: page },
      { path: '/login', name: 'login', component: login },
      { path: '/error', name: 'error', component: page },
    ],
  })
  await router.push(path)
  const handled = vi.fn()
  const wrapper = mount(App, {
    global: { plugins: [router], config: { errorHandler: handled } },
  })
  await flushPromises()
  return { wrapper, router, handled }
}

describe('App', () => {
  beforeEach(() => {
    vi.clearAllMocks()
  })

  it('collects script output for as long as the app is open', async () => {
    const { wrapper } = await mountApp('/')

    expect(collectHookOutput).toHaveBeenCalledOnce()
    expect(wrapper.text()).toContain('app layout')
  })

  it('keeps the restore tests current for as long as the app is open', async () => {
    await mountApp('/')

    expect(collectRestoreTests).toHaveBeenCalledOnce()
  })

  it('keeps the protection scores current for as long as the app is open', async () => {
    await mountApp('/')

    expect(collectProtection).toHaveBeenCalledOnce()
  })

  it('renders a full page route without the layout', async () => {
    const { wrapper } = await mountApp('/login')

    expect(wrapper.text()).toBe('login page')
  })

  it('sends an unrecoverable render error to the error page', async () => {
    const { router, handled } = await mountApp('/login', failingPage(new TypeError('boom')))

    expect(router.currentRoute.value.name).toBe('error')
    expect(storeErrorDetails).toHaveBeenCalledWith(
      expect.objectContaining({ source: 'frontend', message: 'boom' }),
    )
    expect(handled).not.toHaveBeenCalled()
  })

  it('lets any other error propagate', async () => {
    const failure = new Error('offline')
    const { handled } = await mountApp('/login', failingPage(failure))

    expect(handled).toHaveBeenCalledWith(failure, expect.anything(), expect.anything())
    expect(storeErrorDetails).not.toHaveBeenCalled()
  })
})
