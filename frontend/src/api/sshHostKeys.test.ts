// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { beforeEach, describe, expect, it, vi } from 'vitest'
import { apiClient } from './client'

vi.mock('./client')

import { pinSshHostKey, scanSshHostKey } from './sshHostKeys'

const scan = {
  ssh_host: 'nas.lan',
  ssh_port: 2222,
  host_key: 'ssh-ed25519 AAAA',
  fingerprint: 'SHA256:now',
  pinned_fingerprint: null,
}

describe('ssh host keys api', () => {
  beforeEach(() => {
    vi.mocked(apiClient.post).mockReset()
  })

  it('scans a host', async () => {
    vi.mocked(apiClient.post).mockResolvedValue({ data: scan })

    await expect(scanSshHostKey('nas.lan', 2222)).resolves.toEqual(scan)
    expect(apiClient.post).toHaveBeenCalledWith('/ssh/host-keys/scan', {
      ssh_host: 'nas.lan',
      ssh_port: 2222,
    })
  })

  it('pins the key a scan found', async () => {
    const pinned = { ...scan, pinned_fingerprint: 'SHA256:now' }
    vi.mocked(apiClient.post).mockResolvedValue({ data: pinned })

    await expect(pinSshHostKey(scan)).resolves.toEqual(pinned)
    expect(apiClient.post).toHaveBeenCalledWith('/ssh/host-keys', {
      ssh_host: 'nas.lan',
      ssh_port: 2222,
      host_key: 'ssh-ed25519 AAAA',
    })
  })
})
