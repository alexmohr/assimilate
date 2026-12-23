// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { afterEach, describe, expect, it } from 'vitest'
import type { SshHostKeyScan } from '../types/generated/SshHostKeyScan'
import { confirmHostKey, settleHostKey, useHostKeyConfirm } from './useHostKeyConfirm'

function scanOf(sshHost: string, sshPort = 22): SshHostKeyScan {
  return {
    ssh_host: sshHost,
    ssh_port: sshPort,
    host_key: 'ssh-ed25519 AAAA',
    fingerprint: 'SHA256:now',
    pinned_fingerprint: null,
  }
}

describe('useHostKeyConfirm', () => {
  afterEach(() => settleHostKey(false))

  it('shows the key and resolves with the answer', async () => {
    const { pending, settle } = useHostKeyConfirm()
    const answer = confirmHostKey(scanOf('nas.lan'))
    expect(pending.value?.ssh_host).toBe('nas.lan')

    settle(true)
    await expect(answer).resolves.toBe(true)
    expect(pending.value).toBeNull()
  })

  it('lets requests for the same host share one answer', async () => {
    const first = confirmHostKey(scanOf('nas.lan'))
    const second = confirmHostKey(scanOf('NAS.lan'))

    settleHostKey(false)
    await expect(first).resolves.toBe(false)
    await expect(second).resolves.toBe(false)
  })

  it('answers a key pinned elsewhere no while a dialog for the same host is open', async () => {
    const { target } = useHostKeyConfirm()
    const tunnel = { pin: (): Promise<void> => Promise.resolve(), unpinnedNote: '' }
    const first = confirmHostKey(scanOf('nas.lan'), tunnel)

    await expect(confirmHostKey(scanOf('nas.lan'))).resolves.toBe(false)
    expect(target.value).toBe(tunnel)

    settleHostKey(true)
    await expect(first).resolves.toBe(true)
    expect(target.value).toBeNull()
  })

  it('answers another host no while a dialog is open', async () => {
    const { pending } = useHostKeyConfirm()
    const first = confirmHostKey(scanOf('nas.lan'))

    await expect(confirmHostKey(scanOf('nas.lan', 2222))).resolves.toBe(false)
    expect(pending.value?.ssh_port).toBe(22)

    settleHostKey(true)
    await expect(first).resolves.toBe(true)
  })
})
