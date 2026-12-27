// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import type { ContentsResponse } from '../types/generated'

/**
 * Whether `response`, asked for with `limit`, leaves out part of the
 * directory. A server that does not say may have cut any full answer short.
 */
export function isListingCut(response: ContentsResponse, limit: number): boolean {
  return response.truncated ?? response.entries.length >= limit
}
