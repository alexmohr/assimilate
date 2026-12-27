// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { describe, expect, it } from 'vitest'
import { moveIncludeToPaths, unreachedIncludes } from './includePatterns'

function unreached(includes: string, paths = '/root\n/home'): string[] {
  return unreachedIncludes(includes, paths).map((include) => include.pattern)
}

describe('unreachedIncludes', () => {
  it('names an include that no backup path leads to', () => {
    expect(unreachedIncludes('/etc\n/home/keep', '/root\n/home/')).toEqual([
      { pattern: '/etc', path: '/etc' },
    ])
  })

  it('names a pattern typed twice once', () => {
    expect(unreached('/etc\n/srv\n /etc ')).toEqual(['/etc', '/srv'])
  })

  it('compares whole folder names', () => {
    expect(unreached('/homes/keep')).toEqual(['/homes/keep'])
  })

  it('accepts a pattern above a backup path', () => {
    expect(unreached('/home', '/home/alex')).toEqual([])
  })

  it('reads a path up to its first wildcard', () => {
    expect(unreachedIncludes('/etc/*/keep\n/home/*/keep\n/*/keep', '/home')).toEqual([
      { pattern: '/etc/*/keep', path: null },
    ])
  })

  it('looks past the borg styles that name a plain path', () => {
    expect(unreachedIncludes('pp:/var/keep', '/home')).toEqual([
      { pattern: 'pp:/var/keep', path: '/var/keep' },
    ])
  })

  it.each(['*.conf', 're:^/etc', 'etc/keep', '# /etc'])('does not judge %j', (pattern) => {
    expect(unreached(pattern)).toEqual([])
  })

  it.each(['', 'relative/folder', 'C:\\Users'])(
    'says nothing with the backup paths %j',
    (paths) => {
      expect(unreached('/etc', paths)).toEqual([])
    },
  )
})

describe('moveIncludeToPaths', () => {
  it('takes the line out of the includes and adds its path at the end', () => {
    expect(
      moveIncludeToPaths(
        { pattern: 'pp:/etc', path: '/etc' },
        '# keep\npp:/etc\n/home/keep',
        '/home\n',
      ),
    ).toEqual({ includes: '# keep\n/home/keep', paths: '/home\n/etc' })
  })

  it('leaves no copy of the line behind', () => {
    expect(
      moveIncludeToPaths({ pattern: '/etc', path: '/etc' }, '/etc\n/home/keep\n /etc ', '/home'),
    ).toEqual({ includes: '/home/keep', paths: '/home\n/etc' })
  })
})
