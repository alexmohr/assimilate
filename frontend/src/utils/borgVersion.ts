// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import type { BorgEncryption, RepoBorgVersion } from '../types/generated'
import type { RepoWithStats } from '../types/repo'
import { formatBytes } from './format'

interface EncryptionModes {
  modes: readonly BorgEncryption[]
  /** What a new repository starts with. */
  initial: BorgEncryption
}

/** Each borg version has encryption modes of its own. */
export const ENCRYPTION_MODES: Record<RepoBorgVersion, EncryptionModes> = {
  '1': {
    modes: [
      'repokey',
      'repokey-blake2',
      'keyfile',
      'keyfile-blake2',
      'authenticated',
      'authenticated-blake2',
      'none',
    ],
    initial: 'repokey-blake2',
  },
  '2': {
    modes: ['aes256-ocb', 'chacha20-poly1305', 'authenticated-sha256', 'authenticated-blake3'],
    initial: 'aes256-ocb',
  },
}

export const BORG_VERSION_LABELS: Record<RepoBorgVersion, string> = {
  '1': 'Borg 1.x',
  '2': 'Borg 2 (experimental)',
}

export function isBorg2(repo: Pick<RepoWithStats, 'borg_version'>): boolean {
  return repo.borg_version === '2'
}

/** A size only borg 1.x reports: what compression or deduplication left. */
export function reducedSize(repo: Pick<RepoWithStats, 'borg_version'>, bytes: number): string {
  return isBorg2(repo) ? 'not reported' : formatBytes(bytes)
}
