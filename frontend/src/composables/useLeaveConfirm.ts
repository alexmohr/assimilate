// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { onBeforeUnmount, onMounted, ref, watch, type Ref } from 'vue'
import { useRouter } from 'vue-router'

interface UseLeaveConfirmReturn {
  /** True while the question is on screen. */
  asking: Ref<boolean>
  /** Resolves with whether to leave: at once when `active` is off, else as answered. */
  mayLeave: () => Promise<boolean>
  /** Answers the open question. */
  answer: (leave: boolean) => void
}

/**
 * Asks before the user leaves work that only runs while this page is open.
 *
 * While `active` is on, every navigation inside the app waits for `answer`,
 * and closing or reloading the tab brings up the browser's own prompt. A
 * dialog holding the work calls `mayLeave` before it closes itself. The
 * question goes away unanswered, staying on the page, once the work is over.
 *
 * Must be called during a component's setup.
 */
export function useLeaveConfirm(active: Readonly<Ref<boolean>>): UseLeaveConfirmReturn {
  const asking = ref(false)
  let resolve: ((leave: boolean) => void) | null = null

  function answer(leave: boolean): void {
    asking.value = false
    resolve?.(leave)
    resolve = null
  }

  function mayLeave(): Promise<boolean> {
    if (!active.value) return Promise.resolve(true)
    // A second attempt replaces the first, which then stays where it is.
    answer(false)
    asking.value = true
    return new Promise((r) => {
      resolve = r
    })
  }

  watch(active, (now) => {
    if (!now) answer(false)
  })

  function onBeforeUnload(event: BeforeUnloadEvent): void {
    if (active.value) event.preventDefault()
  }

  const removeGuard = useRouter().beforeEach(mayLeave)
  onMounted(() => {
    window.addEventListener('beforeunload', onBeforeUnload)
  })
  onBeforeUnmount(() => {
    removeGuard()
    window.removeEventListener('beforeunload', onBeforeUnload)
    answer(true)
  })

  return { asking, mayLeave, answer }
}
