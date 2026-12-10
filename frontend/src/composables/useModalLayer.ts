// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { readonly, ref, type Ref } from 'vue'

/** The layers of the modals open right now, oldest first and so ascending. */
const openLayers: number[] = []

interface UseModalLayerReturn {
  /** 0 while closed; otherwise this modal's place in the stack, from 1 up. */
  layer: Readonly<Ref<number>>
  /** Puts this modal above every modal already open. */
  raise: () => void
  /** Takes this modal out of the stack. */
  release: () => void
  /** Whether this modal is open and no modal opened after it is still open. */
  isTop: () => boolean
}

/**
 * Stacks open modals in the order they opened. Every `BaseModal` teleports to
 * `<body>`, but Vue places a teleport's content at the anchor it set down when
 * the component mounted, not when the modal opened - so a modal mounted early
 * (such as `HostKeyConfirmDialog` in `App.vue`) would open *under* one a view
 * mounted later, and that modal's backdrop would swallow every click meant for
 * it. The layer lifts the newest modal above the rest and lets only it answer
 * Escape.
 */
export function useModalLayer(): UseModalLayerReturn {
  const layer = ref(0)

  function release(): void {
    const at = openLayers.indexOf(layer.value)
    if (at !== -1) openLayers.splice(at, 1)
    layer.value = 0
  }

  function raise(): void {
    release()
    layer.value = (openLayers.at(-1) ?? 0) + 1
    openLayers.push(layer.value)
  }

  function isTop(): boolean {
    return layer.value !== 0 && openLayers.at(-1) === layer.value
  }

  return { layer: readonly(layer), raise, release, isTop }
}
