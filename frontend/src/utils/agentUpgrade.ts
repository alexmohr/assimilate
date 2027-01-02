// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import type { AgentRow } from '../types/agent'
import type {
  UpgradeHostState,
  UpgradeHostStatus,
  UpgradeMethod,
  UpgradeRolloutResponse,
  UpgradeSshCredentials,
} from '../types/generated'
import { isWindowsHost, refusesSshInstall } from './hostPolicy'

/**
 * How one host can be brought to the server's agent version:
 *
 * * `self_update` - the agent fetches the signed build and its host's
 *   root-owned updater checks and installs it, or on Windows the agent
 *   itself; no credentials.
 * * `ssh` - the server logs in and installs it, which also installs the
 *   updater, so the next upgrade needs no credentials.
 * * `locked` - neither is allowed, and `reason` says why.
 */
export type UpgradePlan = { kind: UpgradeMethod } | { kind: 'locked'; reason: string }

/** A host that is behind, as the upgrade dialog lists it. */
export interface UpgradeCandidate {
  agent: AgentRow
  plan: UpgradePlan
  /** What will hold its upgrade up, if anything: see {@link upgradeNote}. */
  note: string
  /** Why it needs an SSH login, for a host that does: see {@link sshReason}. */
  sshReason: string | null
}

export interface UpgradeContext {
  /** Whether the server holds a signed build agents can update themselves to. */
  signedAgentAvailable: boolean
  /** Whether it holds the signed package Windows agents update themselves to. */
  signedWindowsAgentAvailable?: boolean
  /** Whether the user may upgrade agents over SSH. */
  canSsh: boolean
}

export const UPDATES_OFF_REASON =
  "Updates turned off in the host's policy.toml · update it on the host"
export const SSH_DEPLOY_OFF_REASON =
  "SSH deploys turned off in the host's policy.toml · update it on the host"
export const PRE_SIGNED_REASON = 'Installed before signed updates'
export const NO_UPDATER_REASON = 'No updater yet · this upgrade installs it'
export const NO_RELEASE_KEY_REASON = 'Needs SSH: the agent has no release key to check a build with'
export const WINDOWS_BY_HAND_REASON =
  'Cannot update itself yet · run the install command on the host again'
export const WINDOWS_NOT_CARRIED_REASON =
  'This server has no signed Windows agent · run the install command on the host again'
export const BY_HAND_REASON =
  'Upgrades from here need Linux with systemd · upgrade the agent on the host'
export const UNSIGNED_BUILD_REASON = "Needs SSH: this server's agent build is not signed"
export const NO_SSH_REASON = 'Needs an upgrade over SSH, which your role does not allow'

/**
 * How `agent` would be upgraded. A host whose policy turns updates off refuses
 * server-pushed updates of any kind, SSH included, so it is locked whatever
 * its SSH setting says. An SSH deploy installs on Linux with systemd only, so a
 * Windows host that cannot update itself, a Mac and a container are upgraded
 * by hand.
 */
export function upgradePlan(agent: AgentRow, context: UpgradeContext): UpgradePlan {
  const report = agent.host_policy
  if (report?.policy.updates === 'off') return { kind: 'locked', reason: UPDATES_OFF_REASON }
  if (isWindowsHost(report)) {
    if (report?.self_update !== 'ready') return { kind: 'locked', reason: WINDOWS_BY_HAND_REASON }
    return context.signedWindowsAgentAvailable
      ? { kind: 'self_update' }
      : { kind: 'locked', reason: WINDOWS_NOT_CARRIED_REASON }
  }
  if (refusesSshInstall(report)) return { kind: 'locked', reason: BY_HAND_REASON }
  if (report?.self_update === 'ready' && context.signedAgentAvailable) {
    return { kind: 'self_update' }
  }
  if (report?.policy.ssh_deploy === false) return { kind: 'locked', reason: SSH_DEPLOY_OFF_REASON }
  if (!context.canSsh) return { kind: 'locked', reason: NO_SSH_REASON }
  return { kind: 'ssh' }
}

/**
 * Whether `agent` runs another version than the one the server ships - the
 * same test that files it under a "Behind" group on the Agents page. Silent
 * without a server binary to compare against, and for an imported host,
 * which has no agent to upgrade.
 */
export function isBehind(agent: AgentRow, available: string | null): boolean {
  return (
    !agent.is_imported &&
    agent.agent_version !== null &&
    available !== null &&
    agent.agent_version !== available
  )
}

/** The line under a host's name in the review list: what will hold its upgrade up, if anything. */
export function upgradeNote(agent: AgentRow, plan: UpgradePlan, backingUp: boolean): string {
  if (plan.kind === 'locked') return plan.reason
  if (backingUp) return 'Backing up · updates after it finishes'
  if (!agent.is_connected) return 'Offline · updates as soon as it reconnects'
  if (!agent.host_policy) return PRE_SIGNED_REASON
  if (plan.kind === 'ssh' && agent.host_policy.self_update === 'no_updater') {
    return NO_UPDATER_REASON
  }
  return 'Online'
}

/**
 * Why a host that upgrades over SSH cannot update itself; null for one that
 * does not use SSH. What the host lacks comes before an unsigned build, which
 * is the server's to fix and would not be enough on its own.
 */
export function sshReason(agent: AgentRow, plan: UpgradePlan): string | null {
  if (plan.kind !== 'ssh') return null
  if (!agent.host_policy) return PRE_SIGNED_REASON
  switch (agent.host_policy.self_update) {
    case 'no_updater':
      return NO_UPDATER_REASON
    case 'no_release_key':
      return NO_RELEASE_KEY_REASON
    // Both lock the host rather than send it to SSH.
    case 'unsupported':
    case 'disabled_by_host':
      return null
    case 'ready':
      return UNSIGNED_BUILD_REASON
  }
}

/** The SSH login typed for one host. The password lives only as long as the dialog. */
export interface UpgradeSshForm {
  /** Where to connect; empty or absent uses the power settings' host, else the hostname. */
  host?: string
  user: string
  password: string
  port: number
}

export const DEFAULT_SSH_PORT = 22

/** The login a host starts with: the user it was last deployed with, else root. */
export function defaultSshForm(agent: Pick<AgentRow, 'last_ssh_user'>): UpgradeSshForm {
  return { user: agent.last_ssh_user || 'root', password: '', port: DEFAULT_SSH_PORT }
}

/** The form as the request carries it: blanks mean the server's defaults. */
export function sshCredentials(form: UpgradeSshForm): UpgradeSshCredentials {
  const host = form.host?.trim() ?? ''
  const user = form.user.trim()
  const port = Number.isInteger(form.port) && form.port > 0 ? form.port : null
  const credentials: UpgradeSshCredentials = {
    user: user === '' ? null : user,
    port,
    password: form.password === '' ? null : form.password,
  }
  // Only a host typed in is sent: an empty one leaves the server's default.
  if (host !== '') credentials.host = host
  return credentials
}

/** How many hosts the rollout upgrades at once. */
export type UpgradePace = 'one' | 'two' | 'all'

/** The most hosts "All at once" upgrades together, so a big fleet does not flood the server. */
export const MAX_CONCURRENCY = 16

export function concurrencyFor(pace: UpgradePace, selected: number): number {
  const hosts = Math.max(1, selected)
  switch (pace) {
    case 'one':
      return 1
    case 'two':
      return Math.min(2, hosts)
    case 'all':
      return Math.min(MAX_CONCURRENCY, hosts)
  }
}

/** What a host of a running rollout is doing, in words. */
export function hostStateLabel(host: UpgradeHostStatus): string {
  switch (host.state) {
    case 'queued':
      return 'Queued'
    case 'waiting_for_backup':
      return 'Waiting for a backup to finish'
    case 'waiting_for_connection':
      return 'Offline · upgrades when it reconnects'
    case 'fetching':
      return host.method === 'ssh' ? 'Uploading over SSH' : 'Fetching and checking the build'
    case 'installing':
      return 'Installing and restarting'
    case 'reconnecting':
      return 'Waiting for it to reconnect'
    case 'done':
      return 'Upgraded · reconnected'
    case 'failed':
      return host.error ?? 'Failed'
    case 'stopped':
      return 'Stopped'
  }
}

/** The states in which work is happening on the host right now. */
export function isHostBusy(state: UpgradeHostState): boolean {
  return state === 'fetching' || state === 'installing' || state === 'reconnecting'
}

/** The states a host does not leave without being retried. */
export function isHostSettled(state: UpgradeHostState): boolean {
  return state === 'done' || state === 'failed' || state === 'stopped'
}

export interface RolloutSummary {
  total: number
  done: number
  failed: number
  /** Hosts that have reached an end, for the progress bar. */
  settled: number
}

export function rolloutSummary(rollout: UpgradeRolloutResponse): RolloutSummary {
  const hosts = rollout.hosts
  return {
    total: hosts.length,
    done: hosts.filter((h) => h.state === 'done').length,
    failed: hosts.filter((h) => h.state === 'failed').length,
    settled: hosts.filter((h) => isHostSettled(h.state)).length,
  }
}

export function rolloutTitle(rollout: UpgradeRolloutResponse): string {
  if (rollout.state !== 'finished') return 'Upgrading agents'
  return rolloutSummary(rollout).failed > 0 ? 'Upgrade finished with errors' : 'Upgrade finished'
}
