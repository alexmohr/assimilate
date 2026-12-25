// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { beforeEach, describe, expect, it, vi } from 'vitest'
import { apiClient } from './client'

vi.mock('./client')

import {
  cancelServerBackup,
  exportRecoveryKit,
  getServerBackup,
  runServerBackup,
  updateServerBackup,
} from './serverBackup'

describe('serverBackup api', () => {
  beforeEach(() => {
    vi.mocked(apiClient.get).mockReset().mockResolvedValue({ data: 'got' })
    vi.mocked(apiClient.put).mockReset().mockResolvedValue({ data: 'put' })
    vi.mocked(apiClient.post).mockReset().mockResolvedValue({ data: 'posted' })
  })

  it('reads and changes the settings', async () => {
    const settings = {
      enabled: true,
      cron_expression: '15 3 * * *',
      keep_daily: 7,
      keep_weekly: 4,
      keep_monthly: 6,
      repo_ids: [3],
    }
    await expect(getServerBackup()).resolves.toBe('got')
    await expect(updateServerBackup(settings)).resolves.toBe('put')
    expect(apiClient.get).toHaveBeenCalledWith('/server-backup')
    expect(apiClient.put).toHaveBeenCalledWith('/server-backup', settings)
  })

  it('starts and stops a backup', async () => {
    await runServerBackup()
    await cancelServerBackup()
    expect(apiClient.post).toHaveBeenNthCalledWith(1, '/server-backup/run')
    expect(apiClient.post).toHaveBeenNthCalledWith(2, '/server-backup/cancel')
  })

  it('exports a recovery kit', async () => {
    await expect(exportRecoveryKit({ passphrase: 'a long passphrase' })).resolves.toBe('posted')
    expect(apiClient.post).toHaveBeenCalledWith('/server-backup/recovery-kit', {
      passphrase: 'a long passphrase',
    })
  })
})
