// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { apiClient } from './client'
import type { SchedulePauseResponse } from '../types/generated'

/** Whether every schedule is paused, and until when. */
export async function getSchedulePause(): Promise<SchedulePauseResponse> {
  const response = await apiClient.get<SchedulePauseResponse>('/schedules/pause')
  return response.data
}

/** Ends the pause over every schedule. */
export async function resumeSchedules(): Promise<SchedulePauseResponse> {
  const response = await apiClient.delete<SchedulePauseResponse>('/schedules/pause')
  return response.data
}
