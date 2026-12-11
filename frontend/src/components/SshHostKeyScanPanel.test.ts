// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import SshHostKeyScanPanel from './SshHostKeyScanPanel.vue'
import { scanSshHostKey } from '../api/sshHostKeys'
import { confirmHostKey } from '../composables/useHostKeyConfirm'
import { useToast } from '../composables/useToast'

vi.mock('../api/sshHostKeys', () => ({ scanSshHostKey: vi.fn(), pinSshHostKey: vi.fn() }))
vi.mock('../composables/useHostKeyConfirm', () => ({ confirmHostKey: vi.fn() }))

const scan = {
  ssh_host: 'nas.lan',
  ssh_port: 2222,
  host_key: 'ssh-ed25519 AAAA',
  fingerprint: 'SHA256:presented',
  pinned_fingerprint: null as string | null,
}

async function scanHost(): Promise<ReturnType<typeof mount>> {
  const wrapper = mount(SshHostKeyScanPanel)
  await wrapper.find('#host-key-host').setValue(' nas.lan ')
  await wrapper.find('#host-key-port').setValue(2222)
  await wrapper.find('form').trigger('submit')
  await flushPromises()
  return wrapper
}

function lastToast(): string | undefined {
  return useToast().toasts.value.at(-1)?.message
}

describe('SshHostKeyScanPanel', () => {
  beforeEach(() => {
    vi.mocked(scanSshHostKey).mockReset()
    vi.mocked(confirmHostKey).mockReset()
  })

  it('needs a host before it scans', () => {
    const wrapper = mount(SshHostKeyScanPanel)
    expect(wrapper.find('button[type="submit"]').attributes('disabled')).toBeDefined()
  })

  it('asks to confirm the key of an unpinned host', async () => {
    vi.mocked(scanSshHostKey).mockResolvedValue(scan)
    vi.mocked(confirmHostKey).mockResolvedValue(true)

    await scanHost()

    expect(scanSshHostKey).toHaveBeenCalledWith('nas.lan', 2222)
    expect(confirmHostKey).toHaveBeenCalledWith(scan)
    expect(lastToast()).toBe('SSH host key of nas.lan:2222 pinned')
  })

  it('says so when the host presents the pinned key', async () => {
    vi.mocked(scanSshHostKey).mockResolvedValue({
      ...scan,
      pinned_fingerprint: scan.fingerprint,
    })

    await scanHost()

    expect(confirmHostKey).not.toHaveBeenCalled()
    expect(lastToast()).toBe('nas.lan:2222 presents the key already pinned for it')
  })

  it('shows why a scan failed', async () => {
    vi.mocked(scanSshHostKey).mockRejectedValue(new Error('connection refused'))

    const wrapper = await scanHost()

    expect(wrapper.find('.form-error').text()).toBe('connection refused')
  })
})
