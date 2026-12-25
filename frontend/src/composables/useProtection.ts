// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { computed, toValue } from 'vue'
import type { ComputedRef, MaybeRefOrGetter } from 'vue'
import { listHostProtection } from '../api/protection'
import type { HostProtection } from '../types/generated'
import { sharedList } from './sharedList'

const protection = sharedList<HostProtection>('protection scores', () => listHostProtection())

/** Keeps the protection scores current for whatever shows them. Called once, by the app. */
export const collectProtection = protection.collect

/**
 * The protection of every host the user may see, by name; empty until loaded.
 * Must be called during a component's setup.
 */
export const useProtection = protection.use

/**
 * The protection of one host: undefined until loaded, and for a host that has
 * none, such as an imported one. Must be called during a component's setup.
 */
export function useHostProtection(
  agentId: MaybeRefOrGetter<number>,
): ComputedRef<HostProtection | undefined> {
  const all = protection.use()
  return computed(() => all.value.find((host) => host.agent_id === toValue(agentId)))
}
