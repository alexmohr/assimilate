// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { onBeforeUnmount, ref, type Ref } from 'vue'

/** The vertical middle of a row on screen. */
function middle(row: Element): number {
  const box = row.getBoundingClientRect()
  return box.top + box.height / 2
}

interface DragReorder<Id> {
  /** The row being dragged, for its highlight. */
  dragging: Ref<Id | null>
  /** Starts dragging a row; for its handle's `pointerdown`. */
  startDrag: (event: PointerEvent, id: Id) => void
}

/**
 * Dragging the rows of a list into another order. A row swaps with its
 * neighbour once the pointer passes that neighbour's middle, so rows of any
 * height work and the list always shows the order it would save.
 */
export function useDragReorder<Id>(options: {
  /** The list's rows on screen, in order. */
  rows: () => readonly Element[]
  /** Where a row is now. */
  indexOf: (id: Id) => number
  /** Moves the row at `index` one place up (-1) or down (1). */
  move: (index: number, by: -1 | 1) => void
}): DragReorder<Id> {
  const dragging = ref<Id | null>(null) as Ref<Id | null>
  let stop: (() => void) | null = null

  function startDrag(event: PointerEvent, id: Id): void {
    if (event.button !== 0) return
    // Or the browser selects the text the pointer passes over.
    event.preventDefault()
    stop?.()
    dragging.value = id

    const onMove = (moved: PointerEvent): void => {
      const rows = options.rows()
      const index = options.indexOf(id)
      const next = rows[index + 1]
      const previous = rows[index - 1]
      if (next && moved.clientY > middle(next)) options.move(index, 1)
      else if (previous && moved.clientY < middle(previous)) options.move(index, -1)
    }
    // On the window: the handle itself moves in the page when rows swap.
    const endings = ['pointerup', 'pointercancel', 'blur'] as const
    stop = () => {
      window.removeEventListener('pointermove', onMove)
      for (const ending of endings) window.removeEventListener(ending, end)
      dragging.value = null
      stop = null
    }
    const end = (): void => stop?.()
    window.addEventListener('pointermove', onMove)
    for (const ending of endings) window.addEventListener(ending, end)
  }

  onBeforeUnmount(() => stop?.())

  return { dragging, startDrag }
}
