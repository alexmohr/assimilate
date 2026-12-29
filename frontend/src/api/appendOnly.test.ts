// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { beforeEach, describe, expect, it, vi } from 'vitest'
import { apiClient } from './client'

vi.mock('./client')

import {
  checkAppendOnly,
  deleteArchiveNow,
  getAppendOnlyStatus,
  keepArchive,
  planUndoDeletes,
  putBackUndoneDeletes,
  reapplyAppendOnly,
  removeUndoneDeletes,
  resumeMaintenance,
  runMaintenance,
  setAppendOnly,
  setMaintenanceSnapshot,
  takeSnapshotNow,
  undoDeletes,
  updateMaintenance,
} from './appendOnly'

describe('appendOnly api', () => {
  beforeEach(() => {
    vi.mocked(apiClient.get).mockReset()
    vi.mocked(apiClient.post).mockReset()
    vi.mocked(apiClient.put).mockReset()
    vi.mocked(apiClient.delete).mockReset()
  })

  it('gets the status', async () => {
    vi.mocked(apiClient.get).mockResolvedValue({ data: { enabled: true } })
    await expect(getAppendOnlyStatus(4)).resolves.toEqual({ enabled: true })
    expect(apiClient.get).toHaveBeenCalledWith('/repos/4/append-only')
  })

  it('sets append-only with an optional password', async () => {
    vi.mocked(apiClient.put).mockResolvedValue({ data: { enabled: true } })
    await setAppendOnly(4, { enabled: true, password: 'pw' })
    expect(apiClient.put).toHaveBeenCalledWith('/repos/4/append-only', {
      enabled: true,
      password: 'pw',
    })
  })

  it('checks the connection', async () => {
    vi.mocked(apiClient.post).mockResolvedValue({ data: { enabled: true } })
    await checkAppendOnly(4)
    expect(apiClient.post).toHaveBeenCalledWith('/repos/4/append-only/check')
  })

  it('reapplies the keys', async () => {
    vi.mocked(apiClient.post).mockResolvedValue({ data: { enabled: true } })
    await reapplyAppendOnly(4, { password: null })
    expect(apiClient.post).toHaveBeenCalledWith('/repos/4/append-only/reapply', { password: null })
  })

  it('updates the maintenance schedule', async () => {
    vi.mocked(apiClient.put).mockResolvedValue({ data: { enabled: true } })
    await updateMaintenance(4, {
      cron_expression: '0 4 * * 0',
      check_before_prune: true,
      deletion_delay_days: 7,
      current_password: null,
    })
    expect(apiClient.put).toHaveBeenCalledWith('/repos/4/append-only/maintenance', {
      cron_expression: '0 4 * * 0',
      check_before_prune: true,
      deletion_delay_days: 7,
      current_password: null,
    })
  })

  it('deletes a waiting archive now', async () => {
    await deleteArchiveNow(4, 'a/b', { current_password: 'pw' })
    expect(apiClient.post).toHaveBeenCalledWith('/repos/4/archives/a%2Fb/deletion/now', {
      current_password: 'pw',
    })
  })

  it('sets the login for storage snapshots, and takes one', async () => {
    const login = { ssh_host: 'nas', ssh_port: 22, ssh_user: 'snap' }
    vi.mocked(apiClient.put).mockResolvedValue({ data: { enabled: true } })
    await expect(setMaintenanceSnapshot(4, { login })).resolves.toEqual({ enabled: true })
    const path = '/repos/4/append-only/maintenance/snapshot'
    expect(apiClient.put).toHaveBeenCalledWith(path, { login })

    vi.mocked(apiClient.post).mockResolvedValue({ data: { output: 'tank@one' } })
    await expect(takeSnapshotNow(4, login)).resolves.toEqual({ output: 'tank@one' })
    expect(apiClient.post).toHaveBeenCalledWith(path, login)
  })

  it('starts a maintenance run', async () => {
    vi.mocked(apiClient.post).mockResolvedValue({ data: undefined })
    await expect(runMaintenance(4)).resolves.toBeUndefined()
    expect(apiClient.post).toHaveBeenCalledWith('/repos/4/append-only/maintenance/run')
  })

  it('resumes maintenance', async () => {
    vi.mocked(apiClient.post).mockResolvedValue({ data: { enabled: true } })
    await resumeMaintenance(4)
    expect(apiClient.post).toHaveBeenCalledWith('/repos/4/append-only/maintenance/resume')
  })

  it('plans undoing deletes, and undoes them as planned', async () => {
    const plan = { target_transaction: 9, last_transaction: 13 }
    vi.mocked(apiClient.post).mockResolvedValue({ data: plan })
    await expect(planUndoDeletes(4)).resolves.toEqual(plan)
    expect(apiClient.post).toHaveBeenCalledWith('/repos/4/append-only/undo-deletes/plan')

    await undoDeletes(4, plan)
    expect(apiClient.post).toHaveBeenCalledWith('/repos/4/append-only/undo-deletes', plan)
  })

  it('puts an undo back, and removes the files it set aside', async () => {
    vi.mocked(apiClient.post).mockResolvedValue({ data: undefined })
    await putBackUndoneDeletes(4)
    expect(apiClient.post).toHaveBeenCalledWith('/repos/4/append-only/undo-deletes/put-back')

    vi.mocked(apiClient.delete).mockResolvedValue({ data: undefined })
    await removeUndoneDeletes(4)
    expect(apiClient.delete).toHaveBeenCalledWith('/repos/4/append-only/undo-deletes/files')
  })

  it('keeps a queued archive, encoding its name', async () => {
    vi.mocked(apiClient.delete).mockResolvedValue({ data: undefined })
    await keepArchive(4, 'nas 2026/10')
    expect(apiClient.delete).toHaveBeenCalledWith('/repos/4/archives/nas%202026%2F10/deletion')
  })
})
