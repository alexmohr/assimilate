// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { describe, expect, it } from 'vitest'
import { ENCRYPTION_MODES, isBorg2, reducedSize } from './borgVersion'

describe('borgVersion', () => {
  it('starts each version with a mode it has, and shares none between them', () => {
    const { '1': one, '2': two } = ENCRYPTION_MODES
    expect(one.modes).toContain(one.initial)
    expect(two.modes).toContain(two.initial)
    expect(one.modes.filter((mode) => two.modes.includes(mode))).toEqual([])
  })

  it('tells a borg 2 repository from a borg 1.x one', () => {
    expect(isBorg2({ borg_version: '1' })).toBe(false)
    expect(isBorg2({ borg_version: '2' })).toBe(true)
  })

  it('does not show a size borg 2 never reported as zero', () => {
    expect(reducedSize({ borg_version: '1' }, 1024)).toBe('1.0 KB')
    expect(reducedSize({ borg_version: '2' }, 0)).toBe('not reported')
  })
})
