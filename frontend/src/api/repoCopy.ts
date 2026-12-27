// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { apiClient } from './client'
import type { RepoCopyResponse, UpdateRepoCopyRequest } from '../types/generated'

const base = (repoId: number): string => `/repos/${repoId}/repository-copy`

/** The repository's copy in another repository, or null if none is set up. */
export async function getRepoCopy(repoId: number): Promise<RepoCopyResponse | null> {
  return (await apiClient.get<RepoCopyResponse | null>(base(repoId))).data
}

export async function updateRepoCopy(
  repoId: number,
  data: UpdateRepoCopyRequest,
): Promise<RepoCopyResponse | null> {
  return (await apiClient.put<RepoCopyResponse | null>(base(repoId), data)).data
}

export async function deleteRepoCopy(repoId: number): Promise<void> {
  await apiClient.delete(base(repoId))
}

/** Starts copying in the background (202, no body). */
export async function runRepoCopy(repoId: number): Promise<void> {
  await apiClient.post(`${base(repoId)}/run`)
}
