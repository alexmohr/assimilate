// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { describe, expect, it, vi } from 'vitest'
import { makeRestoreTest } from '../test-utils/restoreTest'

vi.mock('./client', () => ({ apiClient: { get: vi.fn(), post: vi.fn() } }))

import { apiClient } from './client'
import { listRestoreTests, runRestoreTestNow } from './restoreTests'

describe('restore tests API', () => {
  it('lists the tested targets and starts a test', async () => {
    const target = makeRestoreTest()
    vi.mocked(apiClient.get).mockResolvedValue({ data: [target] })
    await expect(listRestoreTests()).resolves.toEqual([target])
    expect(apiClient.get).toHaveBeenCalledWith('/restore-tests')

    await runRestoreTestNow(7)
    expect(apiClient.post).toHaveBeenCalledWith('/schedules/7/restore-test')
  })
})
