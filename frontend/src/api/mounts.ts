// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { apiClient } from './client'
import type { ArchiveMount, MountArchiveRequest } from '../types/generated'

/** The archives mounted on agents, and those that failed to in the last hour. */
export async function listMounts(): Promise<ArchiveMount[]> {
  const response = await apiClient.get<ArchiveMount[]>('/mounts')
  return response.data
}

/** Asks an agent to mount an archive; the answer follows as `MountsChanged`. */
export async function mountArchive(
  repoId: number,
  request: MountArchiveRequest,
): Promise<ArchiveMount> {
  const response = await apiClient.post<ArchiveMount>(`/repos/${repoId}/mounts`, request)
  return response.data
}

/** Unmounts an archive, or takes one that failed to mount off the list. */
export async function unmountArchive(id: string): Promise<void> {
  await apiClient.delete(`/mounts/${encodeURIComponent(id)}`)
}
