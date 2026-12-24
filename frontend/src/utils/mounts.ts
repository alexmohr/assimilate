// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import type { ArchiveMount, MountStatus } from '../types/generated'
import type { BadgeTone } from './badge'
import { folderError } from './restoreDestination'

/** How long a mount may go unread, in minutes; the same bounds the server checks. */
export const MIN_IDLE_MINUTES = 5
export const MAX_IDLE_MINUTES = 240
export const DEFAULT_IDLE_MINUTES = 30

export function mountStatusLabel(status: MountStatus): string {
  switch (status) {
    case 'mounting':
      return 'Mounting'
    case 'mounted':
      return 'Mounted'
    case 'unmounting':
      return 'Unmounting'
    case 'failed':
      return 'Failed'
  }
}

export function mountStatusTone(status: MountStatus): BadgeTone {
  switch (status) {
    case 'mounting':
    case 'unmounting':
      return 'info'
    case 'mounted':
      return 'success'
    case 'failed':
      return 'danger'
  }
}

/** What is mounted: one archive, or every archive of the repository. */
export function mountedWhat(mount: ArchiveMount): string {
  return mount.archive_name ?? 'All archives'
}

/** Why `minutes` is no usable idle timeout, or null when it is. */
export function idleTimeoutError(minutes: number | string): string | null {
  const usable =
    typeof minutes === 'number' &&
    Number.isInteger(minutes) &&
    minutes >= MIN_IDLE_MINUTES &&
    minutes <= MAX_IDLE_MINUTES
  return usable ? null : `Use ${MIN_IDLE_MINUTES} to ${MAX_IDLE_MINUTES} whole minutes.`
}

/** Why `input` is no usable mount point, or null when it is or the agent picks one. */
export function mountPointError(input: string): string | null {
  const path = input.trim()
  if (path === '') return null
  return /^\/+$/.test(path) ? 'Nothing can be mounted on /.' : folderError(path)
}
