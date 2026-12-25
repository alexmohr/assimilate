// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { describe, expect, it, vi } from 'vitest'
import { makeJobQueue } from '../test-utils/jobQueue'

vi.mock('./client', () => ({ apiClient: { get: vi.fn(), post: vi.fn() } }))

import { apiClient } from './client'
import { cancelJob, getJobQueue } from './jobs'

describe('jobs API', () => {
  it('reads the queue and cancels a job', async () => {
    const queue = makeJobQueue()
    vi.mocked(apiClient.get).mockResolvedValue({ data: queue })
    await expect(getJobQueue()).resolves.toEqual(queue)
    expect(apiClient.get).toHaveBeenCalledWith('/jobs')

    await cancelJob('a/b')
    expect(apiClient.post).toHaveBeenCalledWith('/jobs/a%2Fb/cancel')
  })
})
