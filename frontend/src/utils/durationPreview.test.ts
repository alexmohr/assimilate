// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { describe, expect, it } from 'vitest'
import { durationsPreview } from './durationPreview'

const named = (...pairs: [string, string | null][]) =>
  durationsPreview(pairs.map(([label, text]) => ({ label, text })))

describe('durationsPreview', () => {
  it('lists durations that differ', () => {
    expect(named(['Borg queries', '5 minutes'], ['Idle session', '8 hours'])).toBe(
      'Borg queries 5 minutes, idle session 8 hours',
    )
    expect(named(['Stalled dump', '6 hours'])).toBe('Stalled dump 6 hours')
  })

  it('says a length most of them share once', () => {
    expect(
      named(['Reports', 'forever'], ['Failed reports', '90 days'], ['Run timelines', '90 days']),
    ).toBe('Reports forever, everything else 90 days')
    expect(named(['A', '1 day'], ['B', '1 day'], ['C', '1 day'])).toBe('Everything 1 day')
  })

  it('says only what cannot be saved, when something cannot', () => {
    expect(named(['Borg queries', '5 minutes'], ['Stalled backup', null])).toBe(
      'Stalled backup needs a valid value',
    )
  })
})
