// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { apiClient } from './client'
import type { LocationRef, LocationResponse } from '../types/generated'

/** A place machines stand in, and the short names of the machines in it. */
export type Location = LocationResponse

export async function listLocations(): Promise<Location[]> {
  const response = await apiClient.get<Location[]>('/locations')
  return response.data
}

export async function createLocation(name: string): Promise<LocationRef> {
  const response = await apiClient.post<LocationRef>('/locations', { name })
  return response.data
}

export async function renameLocation(id: number, name: string): Promise<void> {
  await apiClient.put(`/locations/${id}`, { name })
}

export async function deleteLocation(id: number): Promise<void> {
  await apiClient.delete(`/locations/${id}`)
}
