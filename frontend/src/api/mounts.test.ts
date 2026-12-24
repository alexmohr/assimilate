// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { describe, expect, it, vi } from 'vitest'
import { makeArchiveMount } from '../test-utils/archiveMount'

vi.mock('./client', () => ({
  apiClient: { get: vi.fn(), post: vi.fn(), delete: vi.fn() },
}))

import { apiClient } from './client'
import { listMounts, mountArchive, unmountArchive } from './mounts'

describe('mounts API', () => {
  it('lists, mounts and unmounts', async () => {
    const mount = makeArchiveMount()
    vi.mocked(apiClient.get).mockResolvedValue({ data: [mount] })
    await expect(listMounts()).resolves.toEqual([mount])
    expect(apiClient.get).toHaveBeenCalledWith('/mounts')

    vi.mocked(apiClient.post).mockResolvedValue({ data: mount })
    await expect(mountArchive(5, { agent_id: 3 })).resolves.toEqual(mount)
    expect(apiClient.post).toHaveBeenCalledWith('/repos/5/mounts', { agent_id: 3 })

    await unmountArchive('a/b')
    expect(apiClient.delete).toHaveBeenCalledWith('/mounts/a%2Fb')
  })
})
