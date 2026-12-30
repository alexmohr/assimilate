// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises } from '@vue/test-utils'

vi.mock('../api/client', () => ({
  apiClient: { get: vi.fn(), put: vi.fn(), post: vi.fn(), delete: vi.fn() },
}))
vi.mock('../composables/useWebSocket', () => import('../test-utils/wsMock'))
vi.mock('./CronBuilder.vue', () => ({ default: { template: '<div class="cron-stub" />' } }))

import { apiClient } from '../api/client'
import { renderWithPlugins } from '../test-utils'
import { appendOnlyStatusFixture } from '../test-utils/appendOnlyFixtures'
import { findButton } from '../test-utils/dom'
import { repoFixture } from '../test-utils/repoFixtures'
import RepoAppendOnlyPane from './RepoAppendOnlyPane.vue'
import type { AppendOnlyStatusResponse } from '../types/generated'

const CA_LINE = 'cert-authority,restrict ssh-ed25519 AAAAca assimilate-ca'
const KEY = appendOnlyStatusFixture()
const CERTIFICATES = appendOnlyStatusFixture({
  certificate_authority: { fingerprint: 'SHA256:cafp', authorized_keys_line: CA_LINE },
})

async function mount(status: AppendOnlyStatusResponse) {
  vi.mocked(apiClient.get).mockResolvedValue({ data: status })
  const wrapper = renderWithPlugins(RepoAppendOnlyPane, {
    props: { repo: repoFixture({ id: 12 }), currentOp: null },
  })
  await flushPromises()
  return wrapper
}

function toggle(wrapper: Awaited<ReturnType<typeof mount>>) {
  return wrapper.find('[role="switch"][aria-label="Certificate for each job"]')
}

describe('the certificates of an append-only login', () => {
  beforeEach(() => {
    vi.mocked(apiClient.put).mockReset()
    vi.mocked(apiClient.post).mockReset()
  })

  it('are offered only while append-only is on', async () => {
    const off = await mount(appendOnlyStatusFixture({ enabled: false, check: null }))
    expect(toggle(off).exists()).toBe(false)
    expect(toggle(await mount(KEY)).attributes('aria-checked')).toBe('false')
  })

  it('take the place of the restricted key once they are on', async () => {
    vi.mocked(apiClient.put).mockResolvedValue({ data: CERTIFICATES })
    const wrapper = await mount(KEY)
    expect(wrapper.text()).toContain('Backup key reaches borg')

    await toggle(wrapper).trigger('click')
    await flushPromises()

    expect(apiClient.put).toHaveBeenCalledWith('/repos/12/append-only/certificates', {
      enabled: true,
    })
    expect(toggle(wrapper).attributes('aria-checked')).toBe('true')
    expect(wrapper.emitted('changed')).toHaveLength(1)
    expect(wrapper.text()).toContain('A certificate reaches borg')
    expect(wrapper.text()).toContain('Host refuses the backup key without a certificate')
    await findButton(wrapper, /Show the lines/).trigger('click')
    expect(wrapper.find('.detail-pre').text()).toBe(CA_LINE)
    expect(wrapper.text()).toContain('Certificate authority')
  })

  it('can be turned off again', async () => {
    vi.mocked(apiClient.put).mockResolvedValue({ data: KEY })
    const wrapper = await mount(CERTIFICATES)

    await toggle(wrapper).trigger('click')
    await flushPromises()

    expect(apiClient.put).toHaveBeenCalledWith('/repos/12/append-only/certificates', {
      enabled: false,
    })
    expect(toggle(wrapper).attributes('aria-checked')).toBe('false')
  })

  it('stay off on a host that does not take them, which says why', async () => {
    const message = 'the host does not accept certificates'
    vi.mocked(apiClient.put).mockResolvedValue({
      data: { ...KEY, setup_failure: { needs_password: false, message } },
    })
    const wrapper = await mount(KEY)

    await toggle(wrapper).trigger('click')
    await flushPromises()

    expect(wrapper.find('.error-banner').text()).toContain(message)
    expect(toggle(wrapper).attributes('aria-checked')).toBe('false')
    expect(wrapper.emitted('changed')).toBeUndefined()
  })

  it('has a password the host needs go to Reapply', async () => {
    vi.mocked(apiClient.put).mockResolvedValue({
      data: { ...KEY, setup_failure: { needs_password: true, message: 'refused' } },
    })
    vi.mocked(apiClient.post).mockResolvedValue({ data: KEY })
    const wrapper = await mount(KEY)
    await toggle(wrapper).trigger('click')
    await flushPromises()

    await wrapper.find('input[type="password"]').setValue('pw')
    await wrapper.find('form').trigger('submit')
    await flushPromises()

    expect(apiClient.post).toHaveBeenCalledWith('/repos/12/append-only/reapply', {
      password: 'pw',
    })
  })
})
