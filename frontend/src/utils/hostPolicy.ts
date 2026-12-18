// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import type {
  HookPolicy,
  HostPolicy,
  HostPolicyReport,
  RestorePolicy,
  SelfUpdateStatus,
  UpdatePolicy,
} from '../types/generated'

/** Where a host keeps its policy. The server can read it, never write it. */
export const POLICY_FILE = '/etc/assimilate/policy.toml'

/** The scripts a host whose hooks are `local` runs, by name. */
export const HOOKS_DIR = '/etc/assimilate/hooks.d'

/** Where a host whose restores are `staging` puts restored files. */
export const RESTORE_STAGING_DIR = '/var/lib/assimilate/restore'

/** What a host without a policy file allows: everything agents always did. */
export const DEFAULT_HOST_POLICY: Readonly<HostPolicy> = {
  updates: 'signed',
  hooks: 'any',
  restore: 'anywhere',
  database_dumps: true,
  vms: true,
  ssh_deploy: true,
}

/** Whether the host allows less than the defaults in any way. */
export function isRestrictedPolicy(policy: HostPolicy): boolean {
  return (
    policy.updates !== DEFAULT_HOST_POLICY.updates ||
    policy.hooks !== DEFAULT_HOST_POLICY.hooks ||
    policy.restore !== DEFAULT_HOST_POLICY.restore ||
    policy.database_dumps !== DEFAULT_HOST_POLICY.database_dumps ||
    policy.vms !== DEFAULT_HOST_POLICY.vms ||
    policy.ssh_deploy !== DEFAULT_HOST_POLICY.ssh_deploy
  )
}

/** Whether an agent reported a policy that narrows what the server may do. */
export function isLockedDown(report: HostPolicyReport | null): boolean {
  // Falsy rather than `null`: a payload from a server before host policies has no field at all.
  return report ? isRestrictedPolicy(report.policy) : false
}

export const UPDATE_POLICY_LABELS: Record<UpdatePolicy, string> = {
  signed: 'Signed',
  off: 'Off',
}

export const SELF_UPDATE_LABELS: Record<SelfUpdateStatus, string> = {
  ready: 'Ready',
  disabled_by_host: 'Off on this host',
  no_updater: 'No updater · one upgrade over SSH installs it',
  no_release_key: 'No release key',
  unsupported: 'Not supported on this platform',
}

export const RESTORE_POLICY_LABELS: Record<RestorePolicy, string> = {
  anywhere: 'Anywhere',
  staging: `Staging only, to ${RESTORE_STAGING_DIR}/`,
  off: 'Off',
}

/** What the host's hook setting allows, with the scripts it would run when that is the limit. */
export function hooksLabel(hooks: HookPolicy, scripts: readonly string[]): string {
  switch (hooks) {
    case 'any':
      return 'Any command'
    case 'off':
      return 'Off'
    case 'local':
      return scripts.length === 0
        ? `Only scripts in ${HOOKS_DIR} (none there)`
        : `Only scripts in ${HOOKS_DIR}: ${scripts.join(', ')}`
  }
}

export function onOff(value: boolean): string {
  return value ? 'On' : 'Off'
}

/** Who the agent runs as: its user where it could tell, else only whether that is root. */
export function runsAsLabel(report: HostPolicyReport): string {
  if (report.user) return report.user
  return report.runs_as_root ? 'root' : 'not root'
}

/**
 * Why a hook command will not run on a host whose hooks are `local`, or null
 * when it names one of the host's scripts. Not a reason to refuse saving: a
 * script may be added on the host later, and the backup says why it failed.
 */
export function hookScriptProblem(command: string, scripts: readonly string[]): string | null {
  const name = command.trim()
  if (name === '') return null
  if (scripts.includes(name)) return null
  return `"${name}" is not a script in ${HOOKS_DIR}`
}

/** Whether a restore folder lies inside the staging directory a `staging` host insists on. */
export function isInStagingDir(folder: string): boolean {
  const path = folder.trim().replace(/\/+$/, '')
  return path === RESTORE_STAGING_DIR || path.startsWith(`${RESTORE_STAGING_DIR}/`)
}

/** One host a hook command would run on, with the policy it reported. */
export interface HostHookTarget {
  /** How the host is named to the user. */
  host: string
  report: HostPolicyReport | null
}

/** What the hosts a set of hook commands runs on refuse or limit. */
export interface HookRestrictions {
  /** Hosts whose policy turns hooks off: any command fails their backups. */
  off: string[]
  /** Hosts that run only their own scripts, named by the command. */
  local: { host: string; scripts: string[] }[]
  /** Whether every host refuses hooks, so adding one can only break backups. */
  allOff: boolean
}

export function hookRestrictions(targets: readonly HostHookTarget[]): HookRestrictions {
  const off: string[] = []
  const local: { host: string; scripts: string[] }[] = []
  for (const target of targets) {
    const hooks = target.report?.policy.hooks
    if (hooks === 'off') off.push(target.host)
    else if (hooks === 'local')
      local.push({ host: target.host, scripts: target.report?.hook_scripts ?? [] })
  }
  return { off, local, allOff: targets.length > 0 && off.length === targets.length }
}

/**
 * Why each command will not run on one of the hosts that run only their own
 * scripts, one line per command and host; empty when every command names a
 * script every such host has.
 */
export function hookCommandWarnings(
  commands: readonly string[],
  local: HookRestrictions['local'],
): string[] {
  const warnings: string[] = []
  for (const command of commands) {
    for (const target of local) {
      const problem = hookScriptProblem(command, target.scripts)
      if (problem !== null) warnings.push(`${problem} on ${target.host}.`)
    }
  }
  return warnings
}
