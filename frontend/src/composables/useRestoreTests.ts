// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { computed, onMounted, onUnmounted, ref, toValue, watch } from 'vue'
import type { ComputedRef, MaybeRefOrGetter } from 'vue'
import { listRestoreTests } from '../api/restoreTests'
import type { RestoreTestTarget } from '../types/generated'
import { logger } from '../utils/logger'
import { inScope, type RestoreTestScope } from '../utils/restoreTest'
import { useWebSocket } from './useWebSocket'

/** Every target the user may see; read only while something shows them. */
const all = ref<RestoreTestTarget[]>([])

/** How many mounted components show restore tests. */
const viewers = ref(0)

/**
 * Keeps the restore tests current for whatever shows them, with one read for
 * a page's badge and panel together. Called once, by the app.
 *
 * A failed read keeps what was shown before: the badge is an extra on its
 * page, never a reason for the page to show an error.
 */
export function collectRestoreTests(): void {
  const { onMessage, status } = useWebSocket()

  async function refresh(): Promise<void> {
    if (viewers.value === 0) return
    try {
      all.value = await listRestoreTests()
    } catch (e: unknown) {
      logger.warn('could not load the restore tests', e)
    }
  }

  watch(
    () => viewers.value > 0,
    (shown) => {
      // Not kept for later: the next viewer may be another user.
      all.value = []
      if (shown) refresh().catch(logger.error)
    },
  )
  onMessage('DataChanged', () => {
    refresh().catch(logger.error)
  })
  // Whatever changed while the connection was down was not announced.
  watch(status, (now) => {
    if (now === 'connected') refresh().catch(logger.error)
  })
}

/**
 * The restore tests of a schedule, host or repository: empty until loaded, and
 * where nothing is tested. Must be called during a component's setup.
 */
export function useRestoreTests(
  scope: MaybeRefOrGetter<RestoreTestScope>,
): ComputedRef<RestoreTestTarget[]> {
  onMounted(() => (viewers.value += 1))
  onUnmounted(() => (viewers.value -= 1))
  return computed(() => all.value.filter((target) => inScope(target, toValue(scope))))
}
