// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { readonly, ref, type DeepReadonly, type Ref } from 'vue'
import type { SshHostKeyScan } from '../types/generated/SshHostKeyScan'

/** The host key waiting for an admin to confirm it, shown by `HostKeyConfirmDialog`. */
const pending = ref<SshHostKeyScan | null>(null)
let waiting: ((pinned: boolean) => void)[] = []

function sameAddress(a: SshHostKeyScan, b: SshHostKeyScan): boolean {
  return a.ssh_host.toLowerCase() === b.ssh_host.toLowerCase() && a.ssh_port === b.ssh_port
}

/**
 * Asks the admin to confirm the key `scan` presents, and resolves to whether
 * it was pinned. Requests that are refused for the same host while the
 * dialog is open wait for the same answer; one for another host is answered
 * no at once, so its own error shows instead of a second dialog.
 */
export function confirmHostKey(scan: SshHostKeyScan): Promise<boolean> {
  const current = pending.value
  if (current !== null && !sameAddress(current, scan)) return Promise.resolve(false)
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
  answered.forEach((resolve) => resolve(pinned))
}

export function useHostKeyConfirm(): {
  pending: Readonly<Ref<DeepReadonly<SshHostKeyScan> | null>>
  settle: (pinned: boolean) => void
} {
  return { pending: readonly(pending), settle: settleHostKey }
}
