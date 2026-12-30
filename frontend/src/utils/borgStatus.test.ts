// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { describe, expect, it } from 'vitest'
import { borg2Label, borgProblem } from './borgStatus'

describe('borgProblem', () => {
  it('has nothing to say about a host that has not reported or has borg', () => {
    expect(borgProblem(null)).toBeNull()
    expect(borgProblem(undefined)).toBeNull()
    expect(borgProblem({ state: 'available', version: '1.4.1' })).toBeNull()
  })

  it('names a missing borg and what the agent looked for', () => {
    const problem = borgProblem({ state: 'missing', binary: '/opt/borg' })
    expect(problem?.chip).toBe('Borg not installed')
    expect(problem?.detail).toContain('/opt/borg')
  })

  it('says why a borg that does not run could not be used', () => {
    const problem = borgProblem({ state: 'broken', binary: 'borg', reason: 'permission denied' })
    expect(problem?.chip).toBe('Borg not working')
    expect(problem?.detail).toContain('permission denied')

    const reason = 'borg 2.0.0b25 is not supported'
    expect(borgProblem({ state: 'broken', binary: '/opt/borg', reason })?.detail).toContain(
      `The agent cannot use /opt/borg: ${reason}.`,
    )
  })
})

describe('borg2Label', () => {
  it('says what the host reported of its borg 2', () => {
    expect(borg2Label(undefined)).toBe('None reported')
    expect(borg2Label({ state: 'available', version: '2.0.0b25' })).toBe('2.0.0b25 (experimental)')
    expect(borg2Label({ state: 'missing', binary: '/opt/borg2' })).toBe('/opt/borg2 not found')
    expect(borg2Label({ state: 'broken', binary: 'borg2', reason: 'it is borg 1.4.1' })).toBe(
      'borg2 cannot be used: it is borg 1.4.1',
    )
  })
})
