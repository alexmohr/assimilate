// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { computed, onMounted, onUnmounted, ref, watch } from 'vue'
import type { ComputedRef, Ref } from 'vue'
import { logger } from '../utils/logger'
import { useWebSocket } from './useWebSocket'

/** A list the server keeps, shared by everything on screen that shows it. */
export interface SharedList<T> {
  /** Keeps the list current while something shows it. Called once, by the app. */
  collect: () => void
  /** The list, empty until loaded. Must be called during a component's setup. */
  use: () => ComputedRef<readonly T[]>
}

/**
 * One read of a list for all the badges and panels of a page together.
 *
 * A failed read keeps what was shown before: such a list is an extra on its
 * page, never a reason for the page to show an error.
 */
export function sharedList<T>(name: string, read: () => Promise<T[]>): SharedList<T> {
  /** Everything the user may see; read only while something shows it. */
  const all = ref([]) as Ref<T[]>
  /** How many mounted components show the list. */
  const viewers = ref(0)

  async function refresh(): Promise<void> {
    if (viewers.value === 0) return
    try {
      all.value = await read()
    } catch (e: unknown) {
      logger.warn(`could not load the ${name}`, e)
    }
  }

  function collect(): void {
    const { onMessage, status } = useWebSocket()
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

  function use(): ComputedRef<readonly T[]> {
    onMounted(() => (viewers.value += 1))
    onUnmounted(() => (viewers.value -= 1))
    return computed(() => all.value)
  }

  return { collect, use }
}
