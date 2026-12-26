// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { apiClient } from './client'
import type { JobQueueResponse } from '../types/generated'

/** The jobs that run or wait, and the limits they are held to. */
export async function getJobQueue(): Promise<JobQueueResponse> {
  const response = await apiClient.get<JobQueueResponse>('/jobs')
  return response.data
}

/** Takes a waiting job out of the queue, or stops a running backup. */
export async function cancelJob(id: string): Promise<void> {
  await apiClient.post(`/jobs/${encodeURIComponent(id)}/cancel`)
}
