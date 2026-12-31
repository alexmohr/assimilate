// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import type { BadgeTone } from './badge'
import type {
  ServerBackupOutcome,
  ServerBackupQuotaBlock,
  ServerBackupRefusal,
  ServerBackupRepoResponse,
} from '../types/generated'

/** The server refuses a shorter recovery passphrase. */
export const MIN_RECOVERY_PASSPHRASE = 16

export interface OutcomeBadge {
  label: string
  tone: BadgeTone
}

/** The badge for how a server backup ended, `null` while it runs. */
export function serverBackupBadge(outcome: ServerBackupOutcome | null): OutcomeBadge {
  switch (outcome) {
    case 'ok':
      return { label: 'OK', tone: 'success' }
    case 'warning':
      return { label: 'Warning', tone: 'warning' }
    case 'failed':
      return { label: 'Failed', tone: 'danger' }
    case 'cancelled':
      return { label: 'Cancelled', tone: 'neutral' }
    case null:
      return { label: 'Running', tone: 'accent' }
  }
}

function refusalText(refused: ServerBackupRefusal): string {
  switch (refused) {
    case 'not_encrypted':
      return 'Not encrypted'
    case 'keyfile_on_server':
      return 'Its key file is kept on this server'
    case 'borg2':
      return 'A borg 2 repository'
  }
}

function quotaText(block: ServerBackupQuotaBlock): string {
  switch (block) {
    case 'repository':
      return 'Over its storage quota: server backups skip it'
    case 'host':
      return "Its host is over the host's storage quota: server backups skip it"
  }
}

/** What an admin should know before choosing a repository, if anything. */
export function serverBackupRepoNote(repo: ServerBackupRepoResponse): string | null {
  if (repo.refused !== null) return refusalText(repo.refused)
  const notes: string[] = []
  if (repo.over_quota !== null) notes.push(quotaText(repo.over_quota))
  if (repo.shared_with.length > 0) {
    notes.push(`Also used by ${repo.shared_with.join(', ')}, which can read the database dump`)
  }
  if (repo.append_only) notes.push('Append-only: old server backups are never pruned')
  return notes.length > 0 ? notes.join('. ') : null
}
