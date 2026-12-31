// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import type { BorgStatus } from '../types/generated'

/** What is wrong with a host's borg, in the words the UI shows. */
export interface BorgProblem {
  /** The chip on the hosts list. */
  chip: string
  /** The banner's heading on the host's page. */
  heading: string
  /** The sentence under it. */
  detail: string
}

/**
 * What stops backups on a host, or `null` when borg is usable or the host has
 * said nothing (offline, or an agent older than the check).
 */
export function borgProblem(status: BorgStatus | null | undefined): BorgProblem | null {
  if (!status) return null
  switch (status.state) {
    case 'available':
      return null
    case 'missing':
      return {
        chip: 'Borg not installed',
        heading: 'Borg is not installed on this host',
        detail: `The agent looked for ${status.binary} and did not find it. Backups for this host will fail until it is installed.`,
      }
    case 'broken':
      return {
        chip: 'Borg not working',
        heading: 'Borg cannot be used on this host',
        detail: `The agent cannot use ${status.binary}: ${status.reason}. Backups for this host will fail until that is fixed.`,
      }
  }
}

/** The host's borg 2, which it needs only for borg 2 repositories. */
export function borg2Label(status: BorgStatus | null | undefined): string {
  if (!status) return 'None reported'
  switch (status.state) {
    case 'available':
      return `${status.version} (experimental)`
    case 'missing':
      return `${status.binary} not found`
    case 'broken':
      return `${status.binary} cannot be used: ${status.reason}`
  }
}
