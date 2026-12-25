// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { ref } from 'vue'

/** Which rows of a folding table are open, by a key of the row's own. */
export function useOpenRows(): {
  isOpen: (key: string) => boolean
  toggle: (key: string) => void
} {
  const open = ref<ReadonlySet<string>>(new Set())

  function toggle(key: string): void {
    const next = new Set(open.value)
    if (!next.delete(key)) next.add(key)
    open.value = next
  }

  return { isOpen: (key) => open.value.has(key), toggle }
}
