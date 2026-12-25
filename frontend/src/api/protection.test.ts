// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { describe, expect, it, vi } from 'vitest'
import { makeProtection } from '../test-utils/protection'

vi.mock('./client', () => ({ apiClient: { get: vi.fn() } }))

import { apiClient } from './client'
import { listHostProtection } from './protection'

describe('protection API', () => {
  it('lists the protection of every host', async () => {
    const host = makeProtection()
    vi.mocked(apiClient.get).mockResolvedValue({ data: [host] })
    await expect(listHostProtection()).resolves.toEqual([host])
    expect(apiClient.get).toHaveBeenCalledWith('/protection')
  })
})
