// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { describe, expect, it } from 'vitest'
import { makeArchiveMount } from '../test-utils/archiveMount'
import type { MountStatus } from '../types/generated'
import {
  idleTimeoutError,
  mountedWhat,
  mountPointError,
  mountStatusLabel,
  mountStatusTone,
} from './mounts'

describe('mounts', () => {
  it.each<[MountStatus, string, string]>([
    ['mounting', 'Mounting', 'info'],
    ['mounted', 'Mounted', 'success'],
    ['unmounting', 'Unmounting', 'info'],
    ['failed', 'Failed', 'danger'],
  ])('labels and colours %s', (status, label, tone) => {
    expect(mountStatusLabel(status)).toBe(label)
    expect(mountStatusTone(status)).toBe(tone)
  })

  it('names one archive, or all of them', () => {
    expect(mountedWhat(makeArchiveMount({ archive_name: 'monday' }))).toBe('monday')
    expect(mountedWhat(makeArchiveMount({ archive_name: null }))).toBe('All archives')
  })

  it.each([4, 241, 7.5, ''])('refuses an idle timeout of %s', (minutes) => {
    expect(idleTimeoutError(minutes)).toContain('5 to 240')
  })

  it.each([5, 30, 240])('takes an idle timeout of %s', (minutes) => {
    expect(idleTimeoutError(minutes)).toBeNull()
  })

  it('takes no mount point or an absolute one, but not the root', () => {
    expect(mountPointError('')).toBeNull()
    expect(mountPointError('/srv/mnt')).toBeNull()
    expect(mountPointError('//')).toContain('Nothing can be mounted on /')
    expect(mountPointError('/srv/../etc')).toContain('must not contain')
  })
})
