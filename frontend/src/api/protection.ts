// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { apiClient } from './client'
import type { HostProtection } from '../types/generated'

/** The protection score of every host the user may see, with the rules behind it. */
export async function listHostProtection(): Promise<HostProtection[]> {
  const response = await apiClient.get<HostProtection[]>('/protection')
  return response.data
}
