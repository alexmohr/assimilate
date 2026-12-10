// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { describe, expect, it } from 'vitest'
import type { SshHostKeyScan } from '../types/generated/SshHostKeyScan'
import { hostKeyRefusalOf, hostKeyStanding } from './hostKeyRefusal'

const scan: SshHostKeyScan = {
  ssh_host: 'nas.lan',
  ssh_port: 22,
  host_key: 'ssh-ed25519 AAAA',
  fingerprint: 'SHA256:now',
  pinned_fingerprint: null,
}

describe('hostKeyStanding', () => {
  it('tells an unpinned, a pinned and a changed key apart', () => {
    expect(hostKeyStanding(scan)).toBe('unpinned')
    expect(hostKeyStanding({ ...scan, pinned_fingerprint: 'SHA256:now' })).toBe('pinned')
    expect(hostKeyStanding({ ...scan, pinned_fingerprint: 'SHA256:before' })).toBe('changed')
  })
})

describe('hostKeyRefusalOf', () => {
  it('finds the presented key in a 409 refusal', () => {
    const error = { response: { status: 409, data: { error: 'not pinned', host_key: scan } } }
    expect(hostKeyRefusalOf(error)).toEqual(scan)
  })

  it('ignores other errors, other conflicts and malformed bodies', () => {
    expect(hostKeyRefusalOf(new Error('boom'))).toBeNull()
    expect(hostKeyRefusalOf(null)).toBeNull()
    expect(hostKeyRefusalOf({ response: { status: 502, data: { host_key: scan } } })).toBeNull()
    expect(hostKeyRefusalOf({ response: { status: 409, data: { error: 'busy' } } })).toBeNull()
    expect(hostKeyRefusalOf({ response: { status: 409, data: 'conflict' } })).toBeNull()
    expect(
      hostKeyRefusalOf({
        response: { status: 409, data: { host_key: { ...scan, ssh_port: '22' } } },
      }),
    ).toBeNull()
    expect(
      hostKeyRefusalOf({
        response: { status: 409, data: { host_key: { ...scan, pinned_fingerprint: 3 } } },
      }),
    ).toBeNull()
  })
})
