// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { apiClient } from './client'
import type {
  ExportRecoveryKitRequest,
  RecoveryKitResponse,
  ServerBackupResponse,
  UpdateServerBackupRequest,
} from '../types/generated'

const BASE = '/server-backup'

export async function getServerBackup(): Promise<ServerBackupResponse> {
  const response = await apiClient.get<ServerBackupResponse>(BASE)
  return response.data
}

export async function updateServerBackup(
  data: UpdateServerBackupRequest,
): Promise<ServerBackupResponse> {
  const response = await apiClient.put<ServerBackupResponse>(BASE, data)
  return response.data
}

/** Starts a backup in the background (202, no body). */
export async function runServerBackup(): Promise<void> {
  await apiClient.post(`${BASE}/run`)
}

/** Asks the running backup to stop (202, no body). */
export async function cancelServerBackup(): Promise<void> {
  await apiClient.post(`${BASE}/cancel`)
}

export async function exportRecoveryKit(
  data: ExportRecoveryKitRequest,
): Promise<RecoveryKitResponse> {
  const response = await apiClient.post<RecoveryKitResponse>(`${BASE}/recovery-kit`, data)
  return response.data
}
