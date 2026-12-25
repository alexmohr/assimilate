// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { describe, expect, it, vi } from 'vitest'
import { apiClient } from './client'

vi.mock('./client')

import { deleteOffsiteCopy, getOffsiteCopy, runOffsiteCopy, updateOffsiteCopy } from './offsite'

describe('offsite api', () => {
  it('gets the copy, or null when there is none', async () => {
    vi.mocked(apiClient.get).mockResolvedValue({ data: null })
    await expect(getOffsiteCopy(4)).resolves.toBeNull()
    expect(apiClient.get).toHaveBeenCalledWith('/repos/4/offsite-copy')
  })

  it('saves the settings', async () => {
    vi.mocked(apiClient.put).mockResolvedValue({ data: { enabled: true } })
    const request = {
      enabled: true,
      endpoint: 'https://s3.example.com',
      region: 'us-east-1',
      bucket: 'backups',
      prefix: 'web',
      access_key_id: 'AKID',
      secret_access_key: null,
      cron_expression: '0 5 * * *',
      after_maintenance: false,
      max_lag_hours: null,
    }
    await expect(updateOffsiteCopy(4, request)).resolves.toEqual({ enabled: true })
    expect(apiClient.put).toHaveBeenCalledWith('/repos/4/offsite-copy', request)
  })

  it('removes and runs the copy', async () => {
    await deleteOffsiteCopy(4)
    expect(apiClient.delete).toHaveBeenCalledWith('/repos/4/offsite-copy')
    await runOffsiteCopy(4, { accept_changes: true })
    expect(apiClient.post).toHaveBeenCalledWith('/repos/4/offsite-copy/run', {
      accept_changes: true,
    })
  })
})
