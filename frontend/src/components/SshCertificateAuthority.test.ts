// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises } from '@vue/test-utils'

vi.mock('../api/system', () => ({
  getSshCertificateAuthority: vi.fn(),
  regenerateSshCertificateAuthority: vi.fn(),
}))

import { getSshCertificateAuthority, regenerateSshCertificateAuthority } from '../api/system'
import { renderWithPlugins } from '../test-utils'
import { findButton } from '../test-utils/dom'
import SshCertificateAuthority from './SshCertificateAuthority.vue'

const LINE = 'cert-authority,restrict ssh-ed25519 AAAAca assimilate-ca'
const NEW_LINE = 'cert-authority,restrict ssh-ed25519 AAAAnew assimilate-ca'

async function mount(line: string | null) {
  vi.mocked(getSshCertificateAuthority).mockResolvedValue({
    authorized_keys_line: line,
    failed_repos: [],
  })
  const wrapper = renderWithPlugins(SshCertificateAuthority, {
    global: { stubs: { teleport: true } },
  })
  await flushPromises()
  return wrapper
}

describe('SshCertificateAuthority', () => {
  beforeEach(() => {
    vi.mocked(getSshCertificateAuthority).mockReset()
    vi.mocked(regenerateSshCertificateAuthority).mockReset()
  })

  it('says when an authority is created while there is none', async () => {
    const wrapper = await mount(null)

    expect(wrapper.text()).toContain('Created when the first login switches to certificates.')
    expect(wrapper.find('button').exists()).toBe(false)
  })

  it('shows and copies the line hosts trust', async () => {
    const writeText = vi.fn().mockResolvedValue(undefined)
    Object.defineProperty(navigator, 'clipboard', { value: { writeText }, configurable: true })
    const wrapper = await mount(LINE)

    expect(wrapper.find('.token-text').text()).toBe(LINE)
    await findButton(wrapper, /^Copy$/).trigger('click')
    await flushPromises()
    expect(writeText).toHaveBeenCalledWith(LINE)
    expect(wrapper.text()).toContain('Copied!')
  })

  it('shows why the authority could not be loaded', async () => {
    vi.mocked(getSshCertificateAuthority).mockRejectedValue(new Error('cannot decrypt'))
    const wrapper = renderWithPlugins(SshCertificateAuthority)
    await flushPromises()

    expect(wrapper.find('.form-error').text()).toContain('cannot decrypt')
  })

  it('replaces the authority once confirmed and links the hosts left behind', async () => {
    vi.mocked(regenerateSshCertificateAuthority).mockResolvedValue({
      authorized_keys_line: NEW_LINE,
      failed_repos: [{ id: 7, name: 'vault' }],
    })
    const wrapper = await mount(LINE)

    await findButton(wrapper, /^Regenerate$/).trigger('click')
    expect(regenerateSshCertificateAuthority).not.toHaveBeenCalled()
    await findButton(wrapper, /^Regenerate authority$/).trigger('click')
    await flushPromises()

    expect(wrapper.find('.token-text').text()).toBe(NEW_LINE)
    const failed = wrapper.find('[data-testid="ssh-certificate-authority-failed"]')
    expect(failed.text()).toContain('1 append-only repository')
    expect(failed.find('a').attributes('href')).toBe('/repos/7?tab=settings&section=append-only')
    expect(wrapper.text()).not.toContain('Regenerate authority')
  })

  it('keeps the old authority when it is not replaced', async () => {
    vi.mocked(regenerateSshCertificateAuthority).mockRejectedValue(new Error('no database'))
    const wrapper = await mount(LINE)

    await findButton(wrapper, /^Regenerate$/).trigger('click')
    await findButton(wrapper, /^Regenerate authority$/).trigger('click')
    await flushPromises()

    expect(wrapper.find('.form-error').text()).toContain('no database')
    expect(wrapper.find('.token-text').text()).toBe(LINE)
    await findButton(wrapper, /^Cancel$/).trigger('click')
    expect(wrapper.text()).not.toContain('Regenerate authority')

    await findButton(wrapper, /^Regenerate$/).trigger('click')
    await wrapper.find('.modal-close').trigger('click')
    expect(wrapper.text()).not.toContain('Regenerate authority')
  })
})
