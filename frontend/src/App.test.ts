// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { describe, expect, it, vi } from 'vitest'
import { flushPromises, shallowMount } from '@vue/test-utils'
import { createRouter, createMemoryHistory } from 'vue-router'
import App from './App.vue'
import { collectHookOutput } from './composables/useHookOutputCache'

vi.mock('./composables/useHookOutputCache', () => ({ collectHookOutput: vi.fn() }))

describe('App', () => {
  it('collects script output for as long as the app is open', async () => {
    const router = createRouter({
      history: createMemoryHistory(),
      routes: [{ path: '/', component: { template: '<div />' } }],
    })
    await router.push('/')

    shallowMount(App, { global: { plugins: [router] } })
    await flushPromises()

    expect(collectHookOutput).toHaveBeenCalledOnce()
  })
})
