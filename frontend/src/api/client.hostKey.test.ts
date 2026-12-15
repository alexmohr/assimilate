// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { beforeEach, describe, expect, it, vi } from 'vitest'

type ErrorHandler = (error: unknown) => Promise<unknown>

const responseUse = vi.hoisted(() => vi.fn())
const instanceRequest = vi.hoisted(() => vi.fn())
const confirmHostKey = vi.hoisted(() => vi.fn())

vi.mock('axios', () => ({
  isCancel: () => false,
  default: {
    request: vi.fn(),
    create: vi.fn(() => ({
      request: instanceRequest,
      interceptors: { response: { use: responseUse } },
    })),
  },
}))

vi.mock('../composables/useHostKeyConfirm', () => ({ confirmHostKey }))

import './client'

const scan = {
  ssh_host: 'nas.lan',
  ssh_port: 22,
  host_key: 'ssh-ed25519 AAAA',
  fingerprint: 'SHA256:now',
  pinned_fingerprint: null,
}

function refused(config: Record<string, unknown> = { url: '/ssh/list-dir', method: 'post' }): {
  response: { status: number; data: unknown }
  config: Record<string, unknown>
} {
  return { response: { status: 409, data: { error: 'not pinned', host_key: scan } }, config }
}

describe('apiClient host key refusals', () => {
  const errorHandler = (responseUse.mock.calls[0] as [unknown, ErrorHandler])[1]

  beforeEach(() => {
    instanceRequest.mockReset()
    confirmHostKey.mockReset()
  })

  it('asks for the key and sends the request again once it is pinned', async () => {
    confirmHostKey.mockResolvedValue(true)
    instanceRequest.mockResolvedValue('listed')

    await expect(errorHandler(refused())).resolves.toBe('listed')
    expect(confirmHostKey).toHaveBeenCalledWith(scan)
    expect(instanceRequest).toHaveBeenCalledWith({
      url: '/ssh/list-dir',
      method: 'post',
      hostKeyPinned: true,
    })
  })

  // docs/ssh-host-keys.md: saving power settings that log in over SSH in the
  // background asks for the key; the save is sent again unchanged.
  it('sends a refused power settings save again with the same settings', async () => {
    confirmHostKey.mockResolvedValue(true)
    instanceRequest.mockResolvedValue('saved')
    const save = {
      url: '/machines/3/power',
      method: 'put',
      data: '{"shutdown_after_backup":true}',
    }

    await expect(errorHandler(refused(save))).resolves.toBe('saved')
    expect(instanceRequest).toHaveBeenCalledWith({ ...save, hostKeyPinned: true })
  })

  it('keeps the error when the key is not pinned', async () => {
    confirmHostKey.mockResolvedValue(false)
    const error = refused()

    await expect(errorHandler(error)).rejects.toBe(error)
    expect(instanceRequest).not.toHaveBeenCalled()
  })

  it('asks only once for a request already sent again', async () => {
    const error = refused({ url: '/ssh/list-dir', method: 'post', hostKeyPinned: true })

    await expect(errorHandler(error)).rejects.toBe(error)
    expect(confirmHostKey).not.toHaveBeenCalled()
  })

  it('leaves other conflicts and a refusal without a request alone', async () => {
    const busy = { response: { status: 409, data: { error: 'busy' } }, config: { url: '/x' } }
    await expect(errorHandler(busy)).rejects.toBe(busy)

    const noConfig = { response: { status: 409, data: { host_key: scan } } }
    await expect(errorHandler(noConfig)).rejects.toBe(noConfig)
    expect(confirmHostKey).not.toHaveBeenCalled()
  })
})
