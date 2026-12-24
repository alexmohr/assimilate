// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import type { CachedHookOutput } from '../composables/useHookOutputCache'
import type { HookOutputEntry } from '../utils/hookOutput'

/**
 * A stand-in for `useHookOutputCache` holding what a test puts in `hookCache`.
 * Use it as
 *
 *   vi.mock('../composables/useHookOutputCache', () => import('../test-utils/hookOutputCacheMock'))
 */
export const hookCache: CachedHookOutput[] = []

export function cachedHookOutput(
  matches: (output: CachedHookOutput) => boolean,
): HookOutputEntry[] {
  return hookCache.filter(matches).flatMap((output) => output.lines)
}
