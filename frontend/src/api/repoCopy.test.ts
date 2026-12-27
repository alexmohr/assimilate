// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { describe, expect, it, vi } from 'vitest'
import { apiClient } from './client'

vi.mock('./client')

import { deleteRepoCopy, getRepoCopy, runRepoCopy, updateRepoCopy } from './repoCopy'

const URL = '/repos/4/repository-copy'

describe('repository copy api', () => {
  it('gets, saves, runs and removes the copy', async () => {
    vi.mocked(apiClient.get).mockResolvedValue({ data: null })
    await expect(getRepoCopy(4)).resolves.toBeNull()
    expect(apiClient.get).toHaveBeenCalledWith(URL)

    vi.mocked(apiClient.put).mockResolvedValue({ data: { enabled: true } })
    const request = {
      target_repo_id: 5,
      enabled: true,
      after_backup: false,
      cron_expression: '0 5 * * *',
      max_lag_hours: null,
    }
    await expect(updateRepoCopy(4, request)).resolves.toEqual({ enabled: true })
    expect(apiClient.put).toHaveBeenCalledWith(URL, request)

    await runRepoCopy(4)
    expect(apiClient.post).toHaveBeenCalledWith(`${URL}/run`)
    await deleteRepoCopy(4)
    expect(apiClient.delete).toHaveBeenCalledWith(URL)
  })
})
