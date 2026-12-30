// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import HostKeyConfirmDialog from './HostKeyConfirmDialog.vue'
import { confirmHostKey, settleHostKey } from '../composables/useHostKeyConfirm'
import { pinSshHostKey } from '../api/sshHostKeys'

vi.mock('../api/sshHostKeys', () => ({ pinSshHostKey: vi.fn(), scanSshHostKey: vi.fn() }))

const scan = {
  ssh_host: 'nas.lan',
  ssh_port: 2222,
  host_key: 'ssh-ed25519 AAAA',
  fingerprint: 'SHA256:presented',
  pinned_fingerprint: null as string | null,
}

function mountDialog(): ReturnType<typeof mount> {
  return mount(HostKeyConfirmDialog, { global: { stubs: { Teleport: true } } })
}

describe('HostKeyConfirmDialog', () => {
  beforeEach(() => {
    vi.mocked(pinSshHostKey).mockReset()
  })

  afterEach(() => settleHostKey(false))

  it('stays closed until a key waits for confirmation', () => {
    expect(mountDialog().find('.modal-backdrop').exists()).toBe(false)
  })

  it('shows the fingerprint of a new host and pins it', async () => {
    const wrapper = mountDialog()
    const answer = confirmHostKey(scan)
    await flushPromises()

    expect(wrapper.find('.modal-title').text()).toBe('Confirm SSH host key')
    expect(wrapper.find('[data-testid="host-key-fingerprint"]').text()).toBe('SHA256:presented')
    expect(wrapper.text()).toContain('nas.lan:2222')
    expect(wrapper.text()).toContain('ssh-ed25519')
    expect(wrapper.find('[data-testid="host-key-changed"]').exists()).toBe(false)

    vi.mocked(pinSshHostKey).mockResolvedValue({ ...scan, pinned_fingerprint: scan.fingerprint })
    await wrapper.find('button.btn-primary').trigger('click')
    await expect(answer).resolves.toBe(true)
    expect(pinSshHostKey).toHaveBeenCalledWith(scan)
  })

  it('pins the key where the caller asks, with its own note', async () => {
    const wrapper = mountDialog()
    const pin = vi.fn().mockResolvedValue(undefined)
    const answer = confirmHostKey(scan, { pin, unpinnedNote: ' on this tunnel.' })
    await flushPromises()

    expect(wrapper.text()).toContain('SSH host key for nas.lan:2222 on this tunnel.')
    expect(wrapper.text()).not.toContain('will not log in')

    await wrapper.find('button.btn-primary').trigger('click')
    await expect(answer).resolves.toBe(true)
    expect(pin).toHaveBeenCalledWith(scan)
    expect(pinSshHostKey).not.toHaveBeenCalled()
  })

  it('warns about a changed key and shows the pinned one', async () => {
    const wrapper = mountDialog()
    void confirmHostKey({ ...scan, pinned_fingerprint: 'SHA256:pinned' })
    await flushPromises()

    expect(wrapper.find('.modal-title').text()).toBe('SSH host key changed')
    expect(wrapper.find('.docs-link').attributes('href')).toBe(
      '/docs/ssh-host-keys/#when-a-host-key-changes',
    )
    expect(wrapper.find('[data-testid="host-key-changed"]').exists()).toBe(true)
    expect(wrapper.text()).toContain('SHA256:pinned')
    expect(wrapper.find('button.btn-danger').text()).toBe('Pin key')
  })

  it('keeps the dialog open with the error when pinning fails', async () => {
    const wrapper = mountDialog()
    const answer = confirmHostKey(scan)
    await flushPromises()
    vi.mocked(pinSshHostKey).mockRejectedValue(new Error('forbidden'))

    await wrapper.find('button.btn-primary').trigger('click')
    await flushPromises()

    expect(wrapper.find('.form-error').text()).toBe('forbidden')
    expect(wrapper.find('.modal-backdrop').exists()).toBe(true)
    settleHostKey(false)
    await expect(answer).resolves.toBe(false)
  })

  it('answers no when cancelled', async () => {
    const wrapper = mountDialog()
    const answer = confirmHostKey(scan)
    await flushPromises()

    await wrapper.find('button.btn-ghost').trigger('click')
    await expect(answer).resolves.toBe(false)
    expect(pinSshHostKey).not.toHaveBeenCalled()
  })

  it('answers no when the dialog is closed', async () => {
    const wrapper = mountDialog()
    const answer = confirmHostKey(scan)
    await flushPromises()

    await wrapper.find('.modal-close').trigger('click')
    await expect(answer).resolves.toBe(false)
    expect(pinSshHostKey).not.toHaveBeenCalled()
  })
})
