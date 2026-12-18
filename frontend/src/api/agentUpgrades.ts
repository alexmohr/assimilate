// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import axios from 'axios'
import { apiClient } from './client'
import type {
  RetryUpgradeHostRequest,
  StartUpgradeRolloutRequest,
  UpgradeRolloutResponse,
} from '../types/generated'

const HTTP_NOT_FOUND = 404

/** Whether a body has the shape of a rollout; anything else reads as none at all. */
function isRollout(data: unknown): data is UpgradeRolloutResponse {
  return (
    typeof data === 'object' &&
    data !== null &&
    !Array.isArray(data) &&
    Array.isArray((data as { hosts?: unknown }).hosts)
  )
}

/**
 * Starts upgrading a set of agents. The rollout runs on the server and the
 * request answers at once; {@link getAgentUpgradeRollout} follows it.
 */
export async function startAgentUpgradeRollout(
  data: StartUpgradeRolloutRequest,
): Promise<UpgradeRolloutResponse> {
  const response = await apiClient.post<UpgradeRolloutResponse>('/agent-upgrades', data)
  return response.data
}

/** The rollout running on the server, or the last one that ran; `null` when there is none. */
export async function getAgentUpgradeRollout(): Promise<UpgradeRolloutResponse | null> {
  try {
    const response = await apiClient.get<unknown>('/agent-upgrades')
    return isRollout(response.data) ? response.data : null
  } catch (e: unknown) {
    if (axios.isAxiosError(e) && e.response?.status === HTTP_NOT_FOUND) return null
    throw e
  }
}

/** Lets the hosts under way finish and starts no more. */
export async function stopAgentUpgradeRollout(): Promise<UpgradeRolloutResponse> {
  const response = await apiClient.post<UpgradeRolloutResponse>('/agent-upgrades/stop')
  return response.data
}

/** Puts one failed host back in the rollout, with new SSH details where it goes over SSH. */
export async function retryAgentUpgradeHost(
  agentId: number,
  data: RetryUpgradeHostRequest,
): Promise<UpgradeRolloutResponse> {
  const response = await apiClient.post<UpgradeRolloutResponse>(
    `/agent-upgrades/hosts/${agentId}/retry`,
    data,
  )
  return response.data
}

/** Forgets a finished rollout, so the Agents page stops showing it. */
export async function dismissAgentUpgradeRollout(): Promise<void> {
  await apiClient.delete('/agent-upgrades')
}
