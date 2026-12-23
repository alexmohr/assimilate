// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { readonly, ref, shallowRef, type DeepReadonly, type Ref, type ShallowRef } from 'vue'
import type { SshHostKeyScan } from '../types/generated/SshHostKeyScan'

/** Where a confirmed key is pinned, for one that is not the server's own pin of the host. */
export interface HostKeyTarget {
  pin: (scan: SshHostKeyScan) => Promise<unknown>
  /** What it means that no key is pinned there yet. */
  unpinnedNote: string
}

/** The host key waiting for an admin to confirm it, shown by `HostKeyConfirmDialog`. */
const pending = ref<SshHostKeyScan | null>(null)
/** Where `pending` is pinned; `null` for the server's own pin of the host. */
const pendingTarget = shallowRef<HostKeyTarget | null>(null)
let waiting: ((pinned: boolean) => void)[] = []

function sameAddress(a: SshHostKeyScan, b: SshHostKeyScan): boolean {
  return a.ssh_host.toLowerCase() === b.ssh_host.toLowerCase() && a.ssh_port === b.ssh_port
}

/**
 * Asks the admin to confirm the key `scan` presents, and resolves to whether
 * it was pinned. Requests that are refused for the same host while the
 * dialog is open wait for the same answer; one for another host, or that
 * pins the key elsewhere, is answered no at once, so its own error shows
 * instead of a second dialog.
 */
export function confirmHostKey(
  scan: SshHostKeyScan,
  target: HostKeyTarget | null = null,
): Promise<boolean> {
  const current = pending.value
  if (current !== null && (target !== pendingTarget.value || !sameAddress(current, scan))) {
    return Promise.resolve(false)
  }
  pendingTarget.value = target
  if (current === null) pending.value = scan
  return new Promise((resolve) => {
    waiting.push(resolve)
  })
}

/** Answers every request waiting on the open dialog, and closes it. */
export function settleHostKey(pinned: boolean): void {
  const answered = waiting
  waiting = []
  pending.value = null
  pendingTarget.value = null
  answered.forEach((resolve) => resolve(pinned))
}

export function useHostKeyConfirm(): {
  pending: Readonly<Ref<DeepReadonly<SshHostKeyScan> | null>>
  target: Readonly<ShallowRef<HostKeyTarget | null>>
  settle: (pinned: boolean) => void
} {
  return { pending: readonly(pending), target: pendingTarget, settle: settleHostKey }
}
