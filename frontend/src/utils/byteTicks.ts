// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

const MAX_INTERVALS = 6

/**
 * Axis ticks from 0 up to at least `max` bytes, in power-of-two steps.
 *
 * `formatBytes` divides by 1024, so decimal steps print as 1.8, 3.6, 5.5 TB.
 * Powers of two print as 2.0, 4.0, 6.0 TB. The step is at least half of the
 * unit `max` is shown in, because a finer one (1.25 TB) would be rounded to
 * the label's single decimal, and at least one whole byte.
 */
export function byteTicks(max: number): number[] {
  const top = Math.max(max, 1)
  const unit = Math.pow(1024, Math.floor(Math.log2(top) / 10))
  const step = Math.max(Math.pow(2, Math.ceil(Math.log2(top / MAX_INTERVALS))), unit / 2, 1)
  return Array.from({ length: Math.ceil(top / step) + 1 }, (_, i) => i * step)
}
