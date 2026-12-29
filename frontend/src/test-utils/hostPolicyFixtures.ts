// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import type { AgentRow } from '../types/agent'
import type { HostPolicy, HostPolicyReport } from '../types/generated'
import { DEFAULT_HOST_POLICY } from '../utils/hostPolicy'

/** A host policy report: the defaults, read from a policy file, ready to self-update. */
export function policyReport(
  overrides: Partial<Omit<HostPolicyReport, 'policy'>> = {},
  policy: Partial<HostPolicy> = {},
): HostPolicyReport {
  return {
    policy: { ...DEFAULT_HOST_POLICY, ...policy },
    source: 'file',
    hook_scripts: [],
    runs_as_root: true,
    user: 'root',
    self_update: 'ready',
    release_key: 'RWQ3f9a2',
    vm_helper: 'not_needed',
    ...overrides,
  }
}

/**
 * An agent row with only the fields the upgrade and policy code reads set to
 * something meaningful; the rest are filler a test never looks at.
 */
export function upgradeAgent(overrides: Partial<AgentRow> = {}): AgentRow {
  return {
    id: 1,
    hostname: 'web-01',
    domain: null,
    display_name: null,
    agent_version: '0.1.0',
    is_connected: true,
    is_imported: false,
    is_hidden: false,
    last_ssh_user: null,
    host_policy: policyReport(),
    ...overrides,
  } as AgentRow
}
