// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { describe, expect, it, vi } from 'vitest'

vi.mock('./client', () => ({ apiClient: { get: vi.fn(), delete: vi.fn() } }))

import { apiClient } from './client'
import { getSchedulePause, resumeSchedules } from './schedulePause'

describe('schedule pause API', () => {
  it('reads and ends the pause', async () => {
    const paused = { paused_until: '2026-12-26T08:00:00Z' }
    vi.mocked(apiClient.get).mockResolvedValue({ data: paused })
    await expect(getSchedulePause()).resolves.toEqual(paused)
    expect(apiClient.get).toHaveBeenCalledWith('/schedules/pause')

    vi.mocked(apiClient.delete).mockResolvedValue({ data: { paused_until: null } })
    await expect(resumeSchedules()).resolves.toEqual({ paused_until: null })
    expect(apiClient.delete).toHaveBeenCalledWith('/schedules/pause')
  })
})
