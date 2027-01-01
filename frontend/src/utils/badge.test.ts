// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { describe, expect, it } from 'vitest'
import {
  auditActionTone,
  agentPowerPhase,
  backupStatusBadgeClass,
  backupStatusTone,
  badgeClass,
  logLevelTone,
  systemEventTone,
  thresholdTone,
  tunnelStatusLabel,
  tunnelStatusTone,
  type BadgeTone,
} from './badge'
import type {
  AuditEvent,
  RunEventType,
  SystemEventSeverity,
  TunnelStatus,
} from '../types/generated'

const TONES: BadgeTone[] = ['success', 'warning', 'danger', 'info', 'accent', 'neutral']

describe('badgeClass', () => {
  it('maps every tone to its modifier class', () => {
    expect(TONES.map(badgeClass)).toEqual([
      'badge--success',
      'badge--warning',
      'badge--danger',
      'badge--info',
      'badge--accent',
      'badge--neutral',
    ])
  })
})

describe('backupStatusTone', () => {
  // One case per NormalizedBackupStatus arm, so a new status added to the
  // union without a tone shows up here rather than silently rendering as a
  // failure.
  it.each([
    ['success', 'success'],
    ['warning', 'warning'],
    ['started', 'info'],
    ['pending', 'neutral'],
    ['cancelled', 'neutral'],
    ['failed', 'danger'],
  ])('renders %s as the %s tone', (status, tone) => {
    expect(backupStatusTone(status)).toBe(tone)
  })

  it('reads the status case-insensitively, as the wire format is Display-derived', () => {
    expect(backupStatusTone('SUCCESS')).toBe('success')
    expect(backupStatusTone('Started')).toBe('info')
  })

  it('treats an unrecognized status as a failure rather than hiding it', () => {
    expect(backupStatusTone('exploded')).toBe('danger')
  })
})

describe('backupStatusBadgeClass', () => {
  it('composes the tone into the badge modifier', () => {
    expect(backupStatusBadgeClass('success')).toBe('badge--success')
    expect(backupStatusBadgeClass('failed')).toBe('badge--danger')
  })
})

describe('thresholdTone', () => {
  it.each([
    ['ok', 'success'],
    ['warning', 'warning'],
    ['critical', 'danger'],
  ] as const)('renders %s as the %s tone', (level, tone) => {
    expect(thresholdTone(level)).toBe(tone)
  })
})

describe('logLevelTone', () => {
  it.each([
    ['error', 'danger'],
    ['warn', 'warning'],
    ['warning', 'warning'],
    ['info', 'info'],
  ])('renders %s as the %s tone', (level, tone) => {
    expect(logLevelTone(level)).toBe(tone)
  })

  it('accepts the upper-case spellings the agent log emits', () => {
    expect(logLevelTone('ERROR')).toBe('danger')
    expect(logLevelTone('WARN')).toBe('warning')
  })

  it('falls back to neutral for levels it does not style', () => {
    expect(logLevelTone('debug')).toBe('neutral')
    expect(logLevelTone('trace')).toBe('neutral')
    expect(logLevelTone('')).toBe('neutral')
  })
})

describe('agentPowerPhase', () => {
  // One case per RunEventType arm, so a new event type added to the union
  // without a phase mapping shows up here rather than silently falling
  // through to the type checker only.
  it.each([
    ['reachability_check', { label: 'Checking...', tone: 'neutral' }],
    ['wake_sent', { label: 'Waking host...', tone: 'info' }],
    ['host_online', { label: 'Waking host...', tone: 'info' }],
    ['agent_start_sent', { label: 'Starting agent...', tone: 'info' }],
    ['shutdown_sent', { label: 'Shutting down...', tone: 'neutral' }],
    ['agent_stop_sent', { label: 'Shutting down...', tone: 'neutral' }],
  ] as [RunEventType, { label: string; tone: BadgeTone }][])(
    'maps %s to %o',
    (eventType, phase) => {
      expect(agentPowerPhase(eventType)).toEqual(phase)
    },
  )

  // `wake_unavailable` ends the phase for a different reason than the rest:
  // nothing was done to the host at all, because the schedule asked for a
  // wake it has no MAC address for.
  it.each([
    'agent_connected',
    'host_offline',
    'agent_stopped',
    'wake_unavailable',
  ] as RunEventType[])('maps %s to null, ending the transient phase', (eventType) => {
    expect(agentPowerPhase(eventType)).toBeNull()
  })
})

describe('tunnelStatusTone', () => {
  it.each([
    ['connected', 'success'],
    ['reconnecting', 'warning'],
    ['disconnected', 'neutral'],
  ] as [TunnelStatus, BadgeTone][])('renders %s as the %s tone', (status, tone) => {
    expect(tunnelStatusTone(status)).toBe(tone)
  })

  // The error variant carries a message rather than a literal, so it can
  // never be matched by value - anything that isn't one of the three known
  // strings reads as a failure instead of silently falling through.
  it('treats the error variant as a failure', () => {
    expect(tunnelStatusTone({ error: { message: 'handshake failed' } })).toBe('danger')
  })
})

describe('tunnelStatusLabel', () => {
  it.each([
    ['connected', 'Connected'],
    ['disconnected', 'Disconnected'],
    ['reconnecting', 'Reconnecting'],
  ] as [TunnelStatus, string][])('renders %s as %s', (status, label) => {
    expect(tunnelStatusLabel(status)).toBe(label)
  })

  it('labels the error variant as Error', () => {
    expect(tunnelStatusLabel({ error: { message: 'handshake failed' } })).toBe('Error')
  })
})

describe('systemEventTone', () => {
  it('maps every severity the server can report', () => {
    expect(systemEventTone('success')).toBe('success')
    expect(systemEventTone('warning')).toBe('warning')
    expect(systemEventTone('failed')).toBe('danger')
    expect(systemEventTone('info')).toBe('info')
  })

  // A tab left open across a deploy that adds a severity variant would
  // otherwise get `undefined` back and render a broken tone class.
  it('falls back to a neutral tone for a severity it does not know', () => {
    expect(systemEventTone('nonsense' as SystemEventSeverity)).toBe('neutral')
  })
})

describe('auditActionTone', () => {
  it.each<[AuditEvent['action'], string]>([
    ['delete_archive', 'danger'],
    ['delete_archive_now', 'danger'],
    ['set_deletion_delay', 'warning'],
    ['restore_files', 'warning'],
    ['restore_database', 'warning'],
    ['key_import', 'warning'],
    ['key_change_passphrase', 'warning'],
    ['set_repo_passphrase', 'warning'],
    ['migrate_encryption', 'warning'],
    ['exec_borg', 'warning'],
    ['download_files', 'info'],
    ['mount_archive', 'info'],
    ['unmount_archive', 'info'],
    ['read_live_file', 'info'],
    ['key_export', 'info'],
    ['login', 'info'],
    ['logout', 'info'],
    ['create_user', 'accent'],
    ['provision_sso_user', 'accent'],
    ['update_sso_settings', 'warning'],
    ['link_sso_identity', 'warning'],
    ['unlink_sso_identity', 'warning'],
    ['sync_sso_access', 'warning'],
    ['create_group', 'accent'],
    ['create_role', 'accent'],
    ['create_api_token', 'accent'],
    ['create_enrollment_token', 'accent'],
    ['use_enrollment_token', 'accent'],
    ['create_notification_channel', 'accent'],
    ['create_notification_rule', 'accent'],
    ['reset_password', 'warning'],
    ['set_user_roles', 'warning'],
    ['update_group', 'warning'],
    ['set_group_members', 'warning'],
    ['update_role', 'warning'],
    ['set_repo_permission', 'warning'],
    ['set_group_repo_permission', 'warning'],
    ['regenerate_agent_token', 'warning'],
    ['start_agent_deploy', 'warning'],
    ['finish_agent_deploy', 'warning'],
    ['start_agent_upgrade_rollout', 'warning'],
    ['finish_agent_self_update', 'warning'],
    ['revoke_enrollment_token', 'warning'],
    ['update_notification_channel', 'warning'],
    ['set_vapid_keys', 'warning'],
    ['set_borgbase_token', 'warning'],
    ['set_global_excludes', 'warning'],
    ['set_server_backup', 'warning'],
    ['cancel_server_backup', 'warning'],
    ['export_recovery_kit', 'warning'],
    ['run_server_backup', 'info'],
    ['set_repo_quota', 'warning'],
    ['set_server_quota', 'warning'],
    ['delete_server_quota', 'danger'],
    ['pin_ssh_host_key', 'warning'],
    ['scan_ssh_host_key', 'info'],
    ['create_borgbase_repo', 'accent'],
    ['delete_borgbase_token', 'danger'],
    ['delete_user', 'danger'],
    ['delete_group', 'danger'],
    ['delete_role', 'danger'],
    ['delete_api_token', 'danger'],
    ['delete_notification_channel', 'danger'],
    ['delete_notification_rule', 'danger'],
    ['delete_repo', 'danger'],
    ['destroy_repo', 'danger'],
    ['delete_tag', 'danger'],
    ['reveal_repo_passphrase', 'warning'],
    ['update_repo', 'warning'],
    ['break_lock', 'warning'],
    ['reset_import', 'warning'],
    ['import_config', 'warning'],
    ['set_repo_tags', 'warning'],
    ['set_agent_tags', 'warning'],
    ['remove_archive_tag', 'warning'],
    ['create_repo', 'accent'],
    ['init_repo', 'accent'],
    ['create_tag', 'accent'],
    ['add_archive_tag', 'accent'],
    ['export_archive', 'info'],
  ])('maps %s to %s', (action, tone) => {
    expect(auditActionTone(action)).toBe(tone)
  })

  it('falls back to a neutral tone for an action it does not know', () => {
    expect(auditActionTone('nonsense' as AuditEvent['action'])).toBe('neutral')
  })
})

describe('agentPowerPhase for a filesystem snapshot step', () => {
  // A snapshot is taken while the backup runs; it says nothing about the
  // host's power, so the badge keeps reporting the connection.
  it.each(['snapshot_created', 'snapshot_removed', 'snapshot_failed'] as RunEventType[])(
    'maps %s to null',
    (eventType) => {
      expect(agentPowerPhase(eventType)).toBeNull()
    },
  )
})
