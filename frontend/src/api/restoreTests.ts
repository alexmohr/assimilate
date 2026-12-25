// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { apiClient } from './client'
import type { RestoreTestTarget } from '../types/generated'

/** Where restore tests stand, per host and repository of every schedule that runs them. */
export async function listRestoreTests(): Promise<RestoreTestTarget[]> {
  const response = await apiClient.get<RestoreTestTarget[]>('/restore-tests')
  return response.data
}

/** Tests the newest archives of a schedule now, whenever its next test is due. */
export async function runRestoreTestNow(scheduleId: number): Promise<void> {
  await apiClient.post(`/schedules/${scheduleId}/restore-test`)
}
