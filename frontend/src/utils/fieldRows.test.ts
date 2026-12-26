// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { describe, expect, it } from 'vitest'
import { fieldRows } from './fieldRows'

describe('fieldRows', () => {
  it.each([
    ['', 2],
    ['a\nb\nc', 3],
    ['\n'.repeat(50), 20],
  ])('shows %j in %i rows', (text, rows) => {
    expect(fieldRows(text)).toBe(rows)
  })
})
