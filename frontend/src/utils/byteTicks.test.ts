// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { describe, expect, it } from 'vitest'
import { byteTicks } from './byteTicks'
import { formatBytes } from './format'

const GB = 1024 ** 3
const TB = 1024 ** 4

describe('byteTicks', () => {
  it.each([
    [9.6e12, ['0 B', '2.0 TB', '4.0 TB', '6.0 TB', '8.0 TB', '10.0 TB']],
    [1.8 * TB, ['0 B', '512.0 GB', '1.0 TB', '1.5 TB', '2.0 TB']],
    [200 * GB, ['0 B', '64.0 GB', '128.0 GB', '192.0 GB', '256.0 GB']],
    [1020 * GB, ['0 B', '256.0 GB', '512.0 GB', '768.0 GB', '1.0 TB']],
    [0, ['0 B', '1.0 B']],
  ])('labels an axis up to %d bytes with round sizes', (max, labels) => {
    expect(byteTicks(max).map(formatBytes)).toEqual(labels)
  })

  it('covers the maximum with a few ticks whose labels are exact', () => {
    for (let max = 1; max < 900 * TB; max *= 1.07) {
      const ticks = byteTicks(max)
      expect(ticks.at(-1)).toBeGreaterThanOrEqual(max)
      expect(ticks.length).toBeGreaterThanOrEqual(2)
      expect(ticks.length).toBeLessThanOrEqual(7)
      for (const tick of ticks.slice(1)) {
        const unit = 1024 ** Math.floor(Math.log2(tick) / 10)
        expect(Number.isInteger((tick / unit) * 2)).toBe(true)
      }
    }
  })
})
