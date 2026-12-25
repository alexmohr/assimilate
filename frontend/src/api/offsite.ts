// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { apiClient } from './client'
import type {
  OffsiteCopyResponse,
  RunOffsiteCopyRequest,
  UpdateOffsiteCopyRequest,
} from '../types/generated'

function base(repoId: number): string {
  return `/repos/${repoId}/offsite-copy`
}

/** The repository's offsite copy, or null if none is set up. */
export async function getOffsiteCopy(repoId: number): Promise<OffsiteCopyResponse | null> {
  const response = await apiClient.get<OffsiteCopyResponse | null>(base(repoId))
  return response.data
}

export async function updateOffsiteCopy(
  repoId: number,
  data: UpdateOffsiteCopyRequest,
): Promise<OffsiteCopyResponse | null> {
  const response = await apiClient.put<OffsiteCopyResponse | null>(base(repoId), data)
  return response.data
}

export async function deleteOffsiteCopy(repoId: number): Promise<void> {
  await apiClient.delete(base(repoId))
}

/** Starts a copy in the background (202, no body). */
export async function runOffsiteCopy(repoId: number, data: RunOffsiteCopyRequest): Promise<void> {
  await apiClient.post(`${base(repoId)}/run`, data)
}
