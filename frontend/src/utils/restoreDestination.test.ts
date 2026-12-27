// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { describe, expect, it } from 'vitest'
import {
  destinationOf,
  folderError,
  pathWithoutDrive,
  stagingFolder,
  targetPath,
} from './restoreDestination'

describe('restoreDestination', () => {
  it('sends / for the original locations and the folder otherwise', () => {
    expect(targetPath({ kind: 'original' })).toBe('/')
    expect(targetPath({ kind: 'folder', path: '/srv/restore' })).toBe('/srv/restore')
  })

  it('accepts an absolute folder', () => {
    expect(folderError('/srv/restore')).toBeNull()
    expect(folderError('  /srv/restore/  ')).toBeNull()
  })

  it.each([
    ['', 'Enter the folder'],
    ['srv/restore', 'absolute path'],
    ['/srv/../etc', '. or ..'],
    ['/srv/./restore', '. or ..'],
    ['/srv/re\nstore', 'control character'],
    ['/', 'Original paths'],
    ['///', 'Original paths'],
  ])('refuses %j', (input, reason) => {
    expect(folderError(input)).toContain(reason)
  })

  it('keeps the full archive path under the folder', () => {
    expect(destinationOf('etc/nginx/nginx.conf', { kind: 'original' })).toBe(
      '/etc/nginx/nginx.conf',
    )
    expect(destinationOf('/etc/hosts', { kind: 'folder', path: '/srv/restore/' })).toBe(
      '/srv/restore/etc/hosts',
    )
  })
})

describe('restoreDestination on Windows', () => {
  it('names the drive a path goes back to', () => {
    const original = { kind: 'original' } as const
    expect(destinationOf('C/Users/alex/f', original, true)).toBe('C:\\Users\\alex\\f')
    expect(destinationOf('/d/shares', original, true)).toBe('D:\\shares')
    expect(destinationOf('D', original, true)).toBe('D:\\')
  })

  it('keeps the drive letter as a folder under the folder', () => {
    expect(destinationOf('C/Users', { kind: 'folder', path: 'D:\\restore\\' }, true)).toBe(
      'D:\\restore\\C\\Users',
    )
  })

  it('finds the path that was on no drive', () => {
    expect(pathWithoutDrive(['C/Users', 'd', '/E/x'])).toBeNull()
    expect(pathWithoutDrive(['C/Users', 'nas/share/x'])).toBe('nas/share/x')
    expect(pathWithoutDrive(['etc'])).toBe('etc')
  })

  it('accepts a folder on a drive', () => {
    expect(folderError('C:\\restore', true)).toBeNull()
    expect(folderError(' d:/restore/files/ ', true)).toBeNull()
  })

  it.each([
    ['', 'Enter the folder'],
    ['/srv/restore', 'drive'],
    ['C:restore', 'drive'],
    ['\\\\nas\\share', 'drive'],
    ['C:\\restore\\..\\x', '. or ..'],
    ['C:\\', 'Name a folder'],
  ])('refuses %j', (input, reason) => {
    expect(folderError(input, true)).toContain(reason)
  })
})

describe('stagingFolder', () => {
  const NOW = new Date('2026-12-17T10:20:30.000Z')

  it('puts each archive in its own folder under the staging directory', () => {
    expect(stagingFolder('/var/lib/assimilate/restore', 'web-2026-12-17', NOW)).toBe(
      '/var/lib/assimilate/restore/web-2026-12-17',
    )
  })

  it('keeps a slash or a dot-only name from leaving its folder', () => {
    expect(stagingFolder('/s', 'a/b', NOW)).toBe('/s/a-b')
    expect(stagingFolder('/s', '..', NOW)).toBe('/s/2026-12-17T10-20-30-000Z')
    expect(stagingFolder('/s', '', NOW)).toBe('/s/2026-12-17T10-20-30-000Z')
  })
})
