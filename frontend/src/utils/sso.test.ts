// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { describe, expect, it } from 'vitest'
import { ssoErrorMessage } from './sso'

describe('ssoErrorMessage', () => {
  it('explains a code of the server', () => {
    expect(ssoErrorMessage('denied')).toContain('cancelled or refused')
  })

  it.each([undefined, null, ['denied'], 'nonsense', 'toString'])('says nothing for %s', (code) => {
    expect(ssoErrorMessage(code)).toBe('')
  })
})
