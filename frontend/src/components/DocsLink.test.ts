// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { describe, expect, it } from 'vitest'
import { renderWithPlugins } from '../test-utils'
import DocsLink from './DocsLink.vue'

describe('DocsLink', () => {
  it('opens the topic in a new tab and says what it leads to', () => {
    const link = renderWithPlugins(DocsLink, { props: { topic: 'providerBorgbase' } }).get('a')

    expect(link.attributes('href')).toBe('/docs/provider-guides/#borgbase')
    expect(link.attributes('target')).toBe('_blank')
    expect(link.attributes('aria-label')).toBe('Documentation')
    expect(link.attributes('title')).toBe('Documentation: BorgBase')
  })

  it('follows its topic', async () => {
    const wrapper = renderWithPlugins(DocsLink, { props: { topic: 'providerBorgbase' } })
    await wrapper.setProps({ topic: 'providerHetzner' })

    expect(wrapper.get('a').attributes('href')).toBe('/docs/provider-guides/#hetzner-storage-box')
  })
})
