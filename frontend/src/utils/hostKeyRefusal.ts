// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import type { SshHostKeyScan } from '../types/generated/SshHostKeyScan'

/** How the key a host presents stands against the one pinned for it. */
export type HostKeyStanding = 'unpinned' | 'pinned' | 'changed'

export function hostKeyStanding(scan: SshHostKeyScan): HostKeyStanding {
  if (scan.pinned_fingerprint === null) return 'unpinned'
  return scan.pinned_fingerprint === scan.fingerprint ? 'pinned' : 'changed'
}

function field(value: unknown, name: string): unknown {
  return typeof value === 'object' && value !== null
    ? (value as Record<string, unknown>)[name]
    : undefined
}

function isScan(value: unknown): value is SshHostKeyScan {
  const pinned = field(value, 'pinned_fingerprint')
  return (
    typeof field(value, 'ssh_host') === 'string' &&
    typeof field(value, 'ssh_port') === 'number' &&
    typeof field(value, 'host_key') === 'string' &&
    typeof field(value, 'fingerprint') === 'string' &&
    (pinned === null || typeof pinned === 'string')
  )
}

/**
 * The key a host presents, when `error` is the server refusing to log in to
 * it because its key is not pinned or changed: a 409 whose body carries the
 * key as `host_key`. Null for every other error.
 */
export function hostKeyRefusalOf(error: unknown): SshHostKeyScan | null {
  const response = field(error, 'response')
  if (field(response, 'status') !== 409) return null
  const hostKey = field(field(response, 'data'), 'host_key')
  return isScan(hostKey) ? hostKey : null
}
