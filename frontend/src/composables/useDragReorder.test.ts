// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { afterEach, describe, expect, it } from 'vitest'
import { defineComponent, h } from 'vue'
import { mount } from '@vue/test-utils'
import { useDragReorder } from './useDragReorder'

/** A row on screen from `top`, `height` tall. */
function rowAt(top: number, height: number): Element {
  const row = document.createElement('div')
  row.getBoundingClientRect = () => new DOMRect(0, top, 100, height)
  return row
}

function pointer(type: string, init: MouseEventInit = {}): PointerEvent {
  return new MouseEvent(type, { cancelable: true, ...init }) as PointerEvent
}

/** A list of ids whose heights are given, dragged through the composable. */
function setup(heights: Record<string, number>) {
  const ids = Object.keys(heights)
  let drag!: ReturnType<typeof useDragReorder<string>>
  const wrapper = mount(
    defineComponent(() => {
      drag = useDragReorder<string>({
        rows: () => {
          let top = 0
          return ids.map((id) => {
            top += heights[id]
            return rowAt(top - heights[id], heights[id])
          })
        },
        indexOf: (id) => ids.indexOf(id),
        move: (index, by) => ids.splice(index + by, 0, ...ids.splice(index, 1)),
      })
      return () => h('div')
    }),
  )
  return { ids, drag, wrapper }
}

function moveTo(clientY: number): void {
  window.dispatchEvent(pointer('pointermove', { clientY }))
}

describe('useDragReorder', () => {
  afterEach(() => window.dispatchEvent(pointer('pointerup')))

  it('swaps past the middle of the next row, and only there', () => {
    const { ids, drag } = setup({ a: 40, b: 40, c: 40 })
    const down = pointer('pointerdown')
    drag.startDrag(down, 'a')
    expect(down.defaultPrevented).toBe(true)
    expect(drag.dragging.value).toBe('a')
    moveTo(55)
    expect(ids).toEqual(['a', 'b', 'c'])
    moveTo(65)
    expect(ids).toEqual(['b', 'a', 'c'])
    moveTo(105)
    expect(ids).toEqual(['b', 'c', 'a'])
    moveTo(500)
    expect(ids).toEqual(['b', 'c', 'a'])
  })

  it('moves up past an opened row without flickering back', () => {
    const { ids, drag } = setup({ tall: 200, short: 40 })
    drag.startDrag(pointer('pointerdown'), 'short')
    moveTo(90)
    moveTo(89)
    moveTo(10)
    expect(ids).toEqual(['short', 'tall'])
  })

  it('stops on release', () => {
    const { ids, drag } = setup({ a: 40, b: 40 })
    drag.startDrag(pointer('pointerdown'), 'a')
    window.dispatchEvent(pointer('pointerup'))
    expect(drag.dragging.value).toBeNull()
    moveTo(100)
    expect(ids).toEqual(['a', 'b'])
  })

  it('leaves other mouse buttons alone', () => {
    const { drag } = setup({ a: 40, b: 40 })
    drag.startDrag(pointer('pointerdown', { button: 2 }), 'a')
    expect(drag.dragging.value).toBeNull()
  })

  it('stops listening when the list goes away mid-drag', () => {
    const { ids, drag, wrapper } = setup({ a: 40, b: 40 })
    drag.startDrag(pointer('pointerdown'), 'a')
    wrapper.unmount()
    moveTo(100)
    expect(ids).toEqual(['a', 'b'])
  })
})
