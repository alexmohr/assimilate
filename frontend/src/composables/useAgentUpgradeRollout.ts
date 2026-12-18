// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { getCurrentScope, onScopeDispose, ref } from 'vue'
import type { Ref } from 'vue'
import {
  dismissAgentUpgradeRollout,
  getAgentUpgradeRollout,
  retryAgentUpgradeHost,
  startAgentUpgradeRollout,
  stopAgentUpgradeRollout,
} from '../api/agentUpgrades'
import type {
  StartUpgradeRolloutRequest,
  UpgradeRolloutResponse,
  UpgradeSshCredentials,
} from '../types/generated'
import { extractError } from '../utils/error'
import { useTimeout } from './useTimeout'

/** How often a running rollout is asked how far it has got. */
const POLL_INTERVAL_MS = 1000
/** Polls in a row that may fail before the page stops asking. */
const MAX_POLL_FAILURES = 5

export interface UseAgentUpgradeRolloutReturn {
  /** The rollout as the server last reported it; `null` when there is none. */
  status: Ref<UpgradeRolloutResponse | null>
  /** True from the request that starts a rollout until the server has answered. */
  starting: Ref<boolean>
  /** True while a stop, retry or dismiss is in flight. */
  busy: Ref<boolean>
  /** Why a request failed, as opposed to why a host did. */
  error: Ref<string | null>
  /** Starts a rollout and follows it; says whether the server took it. */
  start: (request: StartUpgradeRolloutRequest) => Promise<boolean>
  /** Picks up a rollout already running or recent, as when the Agents page opens. */
  resume: () => Promise<void>
  /** Lets the hosts under way finish and starts no more. */
  stop: () => Promise<void>
  /** Puts a failed host back in the rollout. */
  retry: (agentId: number, ssh: UpgradeSshCredentials | null) => Promise<void>
  /** Forgets a finished rollout. */
  dismiss: () => Promise<void>
}

/**
 * Follows the agent upgrade rollout, which runs on the server. Every request
 * answers at once; this asks for the rollout's state every second while it
 * runs, the way `useAgentDeploy` follows one host's deploy.
 */
export function useAgentUpgradeRollout(): UseAgentUpgradeRolloutReturn {
  const status = ref<UpgradeRolloutResponse | null>(null)
  const starting = ref(false)
  const busy = ref(false)
  const error = ref<string | null>(null)
  const timer = useTimeout()
  let failedPolls = 0
  let disposed = false
  if (getCurrentScope()) onScopeDispose(() => (disposed = true))

  function isActive(): boolean {
    return status.value !== null && status.value.state !== 'finished'
  }

  function schedulePoll(): void {
    if (!disposed && isActive()) timer.start(() => void poll(), POLL_INTERVAL_MS)
  }

  function apply(next: UpgradeRolloutResponse | null): void {
    status.value = next
    schedulePoll()
  }

  async function poll(): Promise<void> {
    try {
      const next = await getAgentUpgradeRollout()
      failedPolls = 0
      apply(next)
    } catch (e: unknown) {
      failedPolls++
      if (failedPolls >= MAX_POLL_FAILURES) {
        error.value = extractError(
          e,
          'Lost contact with the server; the upgrade carries on without it',
        )
        return
      }
      schedulePoll()
    }
  }

  async function start(request: StartUpgradeRolloutRequest): Promise<boolean> {
    starting.value = true
    error.value = null
    failedPolls = 0
    try {
      apply(await startAgentUpgradeRollout(request))
      return true
    } catch (e: unknown) {
      error.value = extractError(e)
      return false
    } finally {
      starting.value = false
    }
  }

  async function resume(): Promise<void> {
    try {
      apply(await getAgentUpgradeRollout())
    } catch {
      // Nothing to pick up reads the same as no rollout; the page works as usual.
    }
  }

  /** Runs one request that answers with the rollout, keeping its failure for the dialog. */
  async function act(request: () => Promise<UpgradeRolloutResponse>): Promise<void> {
    busy.value = true
    error.value = null
    try {
      apply(await request())
    } catch (e: unknown) {
      error.value = extractError(e)
    } finally {
      busy.value = false
    }
  }

  async function stop(): Promise<void> {
    await act(stopAgentUpgradeRollout)
  }

  async function retry(agentId: number, ssh: UpgradeSshCredentials | null): Promise<void> {
    await act(() => retryAgentUpgradeHost(agentId, { ssh }))
  }

  async function dismiss(): Promise<void> {
    timer.clear()
    const finished = status.value !== null && !isActive()
    status.value = null
    error.value = null
    if (!finished) return
    try {
      await dismissAgentUpgradeRollout()
    } catch {
      // The server keeps only the last rollout; failing to forget it early is harmless.
    }
  }

  return { status, starting, busy, error, start, resume, stop, retry, dismiss }
}
