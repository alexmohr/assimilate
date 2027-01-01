// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { describe, expect, it } from 'vitest'
import {
  BY_HAND_REASON,
  NO_SSH_REASON,
  SSH_DEPLOY_OFF_REASON,
  UPDATES_OFF_REASON,
  WINDOWS_BY_HAND_REASON,
  WINDOWS_NOT_CARRIED_REASON,
  concurrencyFor,
  defaultSshForm,
  hostStateLabel,
  isBehind,
  rolloutSummary,
  rolloutTitle,
  sshCredentials,
  sshReason,
  upgradeNote,
  upgradePlan,
  type UpgradeContext,
} from './agentUpgrade'
import { policyReport, upgradeAgent } from '../test-utils/hostPolicyFixtures'
import type { AgentRow } from '../types/agent'
import type {
  SelfUpdateStatus,
  UpgradeHostState,
  UpgradeHostStatus,
  UpgradeRolloutResponse,
} from '../types/generated'

const SIGNED: UpgradeContext = { signedAgentAvailable: true, canSsh: true }

function host(
  state: UpgradeHostState,
  overrides: Partial<UpgradeHostStatus> = {},
): UpgradeHostStatus {
  return {
    agent_id: 1,
    hostname: 'web-01',
    domain: null,
    method: 'self_update',
    state,
    from_version: '0.1.0',
    error: null,
    ...overrides,
  }
}

function rollout(
  states: UpgradeHostState[],
  state: UpgradeRolloutResponse['state'] = 'running',
): UpgradeRolloutResponse {
  return {
    state,
    target_version: '0.2.0',
    concurrency: 2,
    hosts: states.map((s, i) => host(s, { agent_id: i + 1 })),
    started_at: '2026-12-17T10:00:00Z',
  }
}

describe('upgradePlan for a Windows host', () => {
  const windows = (overrides: Parameters<typeof policyReport>[0] = {}): AgentRow =>
    upgradeAgent({ host_policy: policyReport({ source: 'unsupported', ...overrides }) })

  it('lets it update itself when the server has the Windows package', () => {
    const context = { ...SIGNED, signedAgentAvailable: false, signedWindowsAgentAvailable: true }
    expect(upgradePlan(windows(), context)).toEqual({ kind: 'self_update' })
  })

  it('never falls back to SSH, which installs on Linux only', () => {
    expect(upgradePlan(windows(), SIGNED)).toEqual({
      kind: 'locked',
      reason: WINDOWS_NOT_CARRIED_REASON,
    })
    const old = windows({ self_update: 'unsupported' })
    expect(upgradePlan(old, { ...SIGNED, signedWindowsAgentAvailable: true })).toEqual({
      kind: 'locked',
      reason: WINDOWS_BY_HAND_REASON,
    })
  })
})

describe('upgradePlan', () => {
  it('lets a ready host update itself when the server has a signed build', () => {
    expect(upgradePlan(upgradeAgent(), SIGNED)).toEqual({ kind: 'self_update' })
  })

  it('falls back to SSH without a signed build on the server', () => {
    expect(upgradePlan(upgradeAgent(), { ...SIGNED, signedAgentAvailable: false })).toEqual({
      kind: 'ssh',
    })
  })

  it.each(['no_updater', 'no_release_key'] as const)(
    'falls back to SSH when self-update is %s',
    (selfUpdate) => {
      const agent = upgradeAgent({ host_policy: policyReport({ self_update: selfUpdate }) })
      expect(upgradePlan(agent, SIGNED)).toEqual({ kind: 'ssh' })
    },
  )

  // A Mac or a container: an SSH deploy needs Linux with systemd.
  it('has a host without systemd upgraded by hand, never over SSH', () => {
    const agent = upgradeAgent({ host_policy: policyReport({ self_update: 'unsupported' }) })
    const plan = { kind: 'locked', reason: BY_HAND_REASON }
    expect(upgradePlan(agent, SIGNED)).toEqual(plan)
    expect(upgradePlan(agent, { signedAgentAvailable: false, canSsh: false })).toEqual(plan)
  })

  it('upgrades an agent from before host policies over SSH', () => {
    expect(upgradePlan(upgradeAgent({ host_policy: null }), SIGNED)).toEqual({ kind: 'ssh' })
  })

  it('locks a host whose policy turns updates off, SSH included', () => {
    const agent = upgradeAgent({
      host_policy: policyReport({ self_update: 'disabled_by_host' }, { updates: 'off' }),
    })
    expect(upgradePlan(agent, SIGNED)).toEqual({ kind: 'locked', reason: UPDATES_OFF_REASON })
  })

  it('locks a host that needs SSH but refuses SSH deploys', () => {
    const agent = upgradeAgent({
      host_policy: policyReport({ self_update: 'no_updater' }, { ssh_deploy: false }),
    })
    expect(upgradePlan(agent, SIGNED)).toEqual({ kind: 'locked', reason: SSH_DEPLOY_OFF_REASON })
  })

  it('still self-updates a host that refuses SSH deploys', () => {
    const agent = upgradeAgent({ host_policy: policyReport({}, { ssh_deploy: false }) })
    expect(upgradePlan(agent, SIGNED)).toEqual({ kind: 'self_update' })
  })

  it('locks an SSH host for a user who may not use SSH', () => {
    expect(upgradePlan(upgradeAgent({ host_policy: null }), { ...SIGNED, canSsh: false })).toEqual({
      kind: 'locked',
      reason: NO_SSH_REASON,
    })
  })
})

describe('isBehind', () => {
  it('compares the agent version with the one the server ships', () => {
    expect(isBehind(upgradeAgent({ agent_version: '0.1.0' }), '0.2.0')).toBe(true)
    expect(isBehind(upgradeAgent({ agent_version: '0.2.0' }), '0.2.0')).toBe(false)
  })

  it('makes no claim without a server binary, a reported version, or an agent', () => {
    expect(isBehind(upgradeAgent(), null)).toBe(false)
    expect(isBehind(upgradeAgent({ agent_version: null }), '0.2.0')).toBe(false)
    expect(isBehind(upgradeAgent({ is_imported: true }), '0.2.0')).toBe(false)
  })
})

describe('upgradeNote', () => {
  it('says what holds the upgrade up, worst first', () => {
    const agent = upgradeAgent()
    const plan = upgradePlan(agent, SIGNED)
    expect(upgradeNote(agent, plan, false)).toBe('Online')
    expect(upgradeNote(agent, plan, true)).toBe('Backing up · updates after it finishes')
    expect(upgradeNote(upgradeAgent({ is_connected: false }), plan, false)).toBe(
      'Offline · updates as soon as it reconnects',
    )
  })

  it('names agents from before signed updates and hosts without an updater', () => {
    const old = upgradeAgent({ host_policy: null })
    expect(upgradeNote(old, upgradePlan(old, SIGNED), false)).toBe(
      'Installed before signed updates',
    )
    const bare = upgradeAgent({ host_policy: policyReport({ self_update: 'no_updater' }) })
    expect(upgradeNote(bare, upgradePlan(bare, SIGNED), false)).toBe(
      'No updater yet · this upgrade installs it',
    )
  })

  it('gives a locked host its reason', () => {
    const agent = upgradeAgent({ host_policy: policyReport({}, { updates: 'off' }) })
    expect(upgradeNote(agent, upgradePlan(agent, SIGNED), true)).toBe(UPDATES_OFF_REASON)
  })
})

describe('sshReason', () => {
  const UNSIGNED: UpgradeContext = { signedAgentAvailable: false, canSsh: true }

  it('says what a host lacks to update itself', () => {
    const reasonFor = (agent: AgentRow, context = SIGNED): string | null =>
      sshReason(agent, upgradePlan(agent, context))
    const reporting = (self_update: SelfUpdateStatus): AgentRow =>
      upgradeAgent({ host_policy: policyReport({ self_update }) })

    expect(reasonFor(upgradeAgent({ host_policy: null }))).toBe('Installed before signed updates')
    expect(reasonFor(reporting('no_updater'))).toBe('No updater yet · this upgrade installs it')
    expect(reasonFor(reporting('no_release_key'))).toContain('no release key')
    expect(reasonFor(reporting('unsupported'))).toBeNull()
    expect(reasonFor(reporting('ready'), UNSIGNED)).toContain('agent build is not signed')
  })

  it('has none for a host that does not upgrade over SSH', () => {
    expect(sshReason(upgradeAgent(), { kind: 'self_update' })).toBeNull()
    expect(sshReason(upgradeAgent(), { kind: 'locked', reason: UPDATES_OFF_REASON })).toBeNull()
    const off = upgradeAgent({ host_policy: policyReport({ self_update: 'disabled_by_host' }) })
    expect(sshReason(off, { kind: 'ssh' })).toBeNull()
    const mac = upgradeAgent({ host_policy: policyReport({ self_update: 'unsupported' }) })
    expect(sshReason(mac, { kind: 'ssh' })).toBeNull()
  })
})

describe('concurrencyFor', () => {
  it('never runs more at once than were picked, nor more than the cap', () => {
    expect(concurrencyFor('one', 10)).toBe(1)
    expect(concurrencyFor('two', 10)).toBe(2)
    expect(concurrencyFor('two', 1)).toBe(1)
    expect(concurrencyFor('all', 5)).toBe(5)
    expect(concurrencyFor('all', 40)).toBe(16)
    expect(concurrencyFor('all', 0)).toBe(1)
  })
})

describe('SSH login', () => {
  it('starts with the user the agent was last deployed with, else root', () => {
    expect(defaultSshForm({ last_ssh_user: 'deploy' })).toEqual({
      user: 'deploy',
      password: '',
      port: 22,
    })
    expect(defaultSshForm({ last_ssh_user: null }).user).toBe('root')
  })

  it('sends blanks as the server defaults', () => {
    expect(sshCredentials({ user: '  ', password: '', port: Number.NaN })).toEqual({
      user: null,
      port: null,
      password: null,
    })
    expect(sshCredentials({ user: ' admin ', password: 's3cret', port: 2222 })).toEqual({
      user: 'admin',
      port: 2222,
      password: 's3cret',
    })
  })
})

describe('SSH host', () => {
  it('sends a host typed in, trimmed, and leaves a blank one to the server', () => {
    expect(
      sshCredentials({ host: ' web-01.example.com ', user: 'root', password: '', port: 22 }),
    ).toEqual({ host: 'web-01.example.com', user: 'root', port: 22, password: null })
    expect(
      sshCredentials({ host: '   ', user: 'root', password: '', port: 22 }),
    ).not.toHaveProperty('host')
  })
})

describe('rollout progress', () => {
  it('labels every host state, by method where it differs', () => {
    expect(hostStateLabel(host('queued'))).toBe('Queued')
    expect(hostStateLabel(host('waiting_for_backup'))).toBe('Waiting for a backup to finish')
    expect(hostStateLabel(host('waiting_for_connection'))).toBe(
      'Offline · upgrades when it reconnects',
    )
    expect(hostStateLabel(host('fetching'))).toBe('Fetching and checking the build')
    expect(hostStateLabel(host('fetching', { method: 'ssh' }))).toBe('Uploading over SSH')
    expect(hostStateLabel(host('installing'))).toBe('Installing and restarting')
    expect(hostStateLabel(host('reconnecting'))).toBe('Waiting for it to reconnect')
    expect(hostStateLabel(host('done'))).toBe('Upgraded · reconnected')
    expect(hostStateLabel(host('failed', { error: 'Signature check failed' }))).toBe(
      'Signature check failed',
    )
    expect(hostStateLabel(host('failed'))).toBe('Failed')
    expect(hostStateLabel(host('stopped'))).toBe('Stopped')
  })

  it('counts the hosts and titles the rollout by how it ended', () => {
    expect(rolloutSummary(rollout(['done', 'failed', 'fetching', 'stopped']))).toEqual({
      total: 4,
      done: 1,
      failed: 1,
      settled: 3,
    })
    expect(rolloutTitle(rollout(['done', 'fetching']))).toBe('Upgrading agents')
    expect(rolloutTitle(rollout(['done', 'done'], 'finished'))).toBe('Upgrade finished')
    expect(rolloutTitle(rollout(['done', 'failed'], 'finished'))).toBe(
      'Upgrade finished with errors',
    )
  })
})
