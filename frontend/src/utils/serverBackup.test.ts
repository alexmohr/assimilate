// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { describe, expect, it } from 'vitest'
import { serverBackupRepoFixture } from '../test-utils/serverBackupFixtures'
import { serverBackupBadge, serverBackupRepoNote } from './serverBackup'

describe('serverBackupBadge', () => {
  it.each([
    ['ok', 'OK', 'success'],
    ['warning', 'Warning', 'warning'],
    ['failed', 'Failed', 'danger'],
    ['cancelled', 'Cancelled', 'neutral'],
    [null, 'Running', 'accent'],
  ] as const)('shows %s as %s', (outcome, label, tone) => {
    expect(serverBackupBadge(outcome)).toEqual({ label, tone })
  })
})

describe('serverBackupRepoNote', () => {
  it('has nothing to say about a repository of its own', () => {
    expect(serverBackupRepoNote(serverBackupRepoFixture())).toBeNull()
  })

  it.each([
    ['not_encrypted', 'Not encrypted'],
    ['keyfile_on_server', 'Its key file is kept on this server'],
    ['borg2', 'A borg 2 repository'],
  ] as const)('says why a repository is refused: %s', (refused, note) => {
    expect(serverBackupRepoNote(serverBackupRepoFixture({ refused }))).toBe(note)
  })

  it.each([
    ['repository', 'Over its storage quota: server backups skip it'],
    ['host', "Its host is over the host's storage quota: server backups skip it"],
  ] as const)('says which quota keeps backups out: %s', (over_quota, note) => {
    expect(serverBackupRepoNote(serverBackupRepoFixture({ over_quota }))).toBe(note)
  })

  it('names the hosts that share it and that it is never pruned', () => {
    const repo = serverBackupRepoFixture({ shared_with: ['web-1', 'web-2'], append_only: true })
    expect(serverBackupRepoNote(repo)).toBe(
      'Also used by web-1, web-2, which can read the database dump. ' +
        'Append-only: old server backups are never pruned',
    )
  })
})
