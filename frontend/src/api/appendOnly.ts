// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { apiClient } from './client'
import type {
  AppendOnlyStatusResponse,
  DeleteArchiveNowRequest,
  ReapplyAppendOnlyRequest,
  SetAppendOnlyRequest,
  SetCertificatesRequest,
  SetMaintenanceSnapshotRequest,
  SnapshotLogin,
  SnapshotTakenResponse,
  UndoDeletesRequest,
  UndoPlanResponse,
  UpdateMaintenanceRequest,
} from '../types/generated'

function base(repoId: number): string {
  return `/repos/${repoId}/append-only`
}

export async function getAppendOnlyStatus(repoId: number): Promise<AppendOnlyStatusResponse> {
  const response = await apiClient.get<AppendOnlyStatusResponse>(base(repoId))
  return response.data
}

/**
 * Always answers 200: a failed setup comes back in `setup_failure`, with
 * `needs_password` set when the host's SSH password is needed once.
 */
export async function setAppendOnly(
  repoId: number,
  data: SetAppendOnlyRequest,
): Promise<AppendOnlyStatusResponse> {
  const response = await apiClient.put<AppendOnlyStatusResponse>(base(repoId), data)
  return response.data
}

/** Turns certificates for each job on or off; answers as [`setAppendOnly`]. */
export async function setAppendOnlyCertificates(
  repoId: number,
  data: SetCertificatesRequest,
): Promise<AppendOnlyStatusResponse> {
  const response = await apiClient.put<AppendOnlyStatusResponse>(
    `${base(repoId)}/certificates`,
    data,
  )
  return response.data
}

export async function checkAppendOnly(repoId: number): Promise<AppendOnlyStatusResponse> {
  const response = await apiClient.post<AppendOnlyStatusResponse>(`${base(repoId)}/check`)
  return response.data
}

export async function reapplyAppendOnly(
  repoId: number,
  data: ReapplyAppendOnlyRequest,
): Promise<AppendOnlyStatusResponse> {
  const response = await apiClient.post<AppendOnlyStatusResponse>(`${base(repoId)}/reapply`, data)
  return response.data
}

export async function updateMaintenance(
  repoId: number,
  data: UpdateMaintenanceRequest,
): Promise<AppendOnlyStatusResponse> {
  const response = await apiClient.put<AppendOnlyStatusResponse>(
    `${base(repoId)}/maintenance`,
    data,
  )
  return response.data
}

/** Sets the login maintenance asks for a storage snapshot, or none. */
export async function setMaintenanceSnapshot(
  repoId: number,
  data: SetMaintenanceSnapshotRequest,
): Promise<AppendOnlyStatusResponse> {
  const response = await apiClient.put<AppendOnlyStatusResponse>(
    `${base(repoId)}/maintenance/snapshot`,
    data,
  )
  return response.data
}

/** Has the storage take a snapshot now, through a login that need not be saved. */
export async function takeSnapshotNow(
  repoId: number,
  login: SnapshotLogin,
): Promise<SnapshotTakenResponse> {
  const response = await apiClient.post<SnapshotTakenResponse>(
    `${base(repoId)}/maintenance/snapshot`,
    login,
  )
  return response.data
}

/** Starts a run in the background (202, no body). */
export async function runMaintenance(repoId: number): Promise<void> {
  await apiClient.post(`${base(repoId)}/maintenance/run`)
}

export async function resumeMaintenance(repoId: number): Promise<AppendOnlyStatusResponse> {
  const response = await apiClient.post<AppendOnlyStatusResponse>(
    `${base(repoId)}/maintenance/resume`,
  )
  return response.data
}

/**
 * Ends the waiting time of a queued deletion and starts it (202, no body). It
 * takes the signed-in admin's password, except in the desktop app.
 */
export async function deleteArchiveNow(
  repoId: number,
  archiveName: string,
  data: DeleteArchiveNowRequest,
): Promise<void> {
  await apiClient.post(
    `/repos/${repoId}/archives/${encodeURIComponent(archiveName)}/deletion/now`,
    data,
  )
}

/** What undoing the deletes would do. Changes nothing in the repository. */
export async function planUndoDeletes(repoId: number): Promise<UndoPlanResponse> {
  const response = await apiClient.post<UndoPlanResponse>(`${base(repoId)}/undo-deletes/plan`)
  return response.data
}

/** Starts undoing the deletes in the background, as planned (202, no body). */
export async function undoDeletes(repoId: number, plan: UndoDeletesRequest): Promise<void> {
  await apiClient.post(`${base(repoId)}/undo-deletes`, plan)
}

/** Starts reversing the latest undo in the background (202, no body). */
export async function putBackUndoneDeletes(repoId: number): Promise<void> {
  await apiClient.post(`${base(repoId)}/undo-deletes/put-back`)
}

/** Removes the files the latest undo set aside on the host. */
export async function removeUndoneDeletes(repoId: number): Promise<void> {
  await apiClient.delete(`${base(repoId)}/undo-deletes/files`)
}

/** Undoes a queued deletion (the Keep button). */
export async function keepArchive(repoId: number, archiveName: string): Promise<void> {
  await apiClient.delete(`/repos/${repoId}/archives/${encodeURIComponent(archiveName)}/deletion`)
}
