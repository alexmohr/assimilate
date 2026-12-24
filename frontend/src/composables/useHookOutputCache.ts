// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { watch } from 'vue'
import { useWebSocket } from './useWebSocket'
import { appendHookOutput, parseHookOutput, type HookOutputEntry } from '../utils/hookOutput'

/** What the scripts of one running backup have printed so far. */
export interface CachedHookOutput {
  agentId: number
  repoId: number
  scheduleId: number | null
  lines: HookOutputEntry[]
}

const cache = new Map<string, CachedHookOutput>()

/**
 * Keeps the script output of running backups for as long as the app is open.
 * The socket outlives the pages, so a page opened after a script printed
 * something would otherwise never see it. Called once, by the app root.
 */
export function collectHookOutput(): void {
  const { onMessage, status } = useWebSocket()

  // The server replays what running backups have printed on every connection.
  watch(
    status,
    (next) => {
      if (next === 'connected') cache.clear()
    },
    { flush: 'sync' },
  )

  onMessage('BackupLog', (payload) => {
    const entry = parseHookOutput(payload.line)
    if (entry === null) return
    const key = `${payload.agent_id}:${payload.repo_id}`
    cache.set(key, {
      agentId: payload.agent_id,
      repoId: payload.repo_id,
      scheduleId: payload.schedule_id,
      lines: appendHookOutput(cache.get(key)?.lines ?? [], entry),
    })
  })

  // A new run starts from nothing, even if the end of the last one was missed.
  onMessage('BackupStarted', (payload) => {
    for (const [key, output] of cache) {
      if (output.agentId === payload.agent_id && output.scheduleId === payload.schedule_id) {
        cache.delete(key)
      }
    }
  })
  onMessage('BackupCompleted', (payload) => {
    cache.delete(`${payload.agent_id}:${payload.report.repo_id}`)
  })
  onMessage('BackupStopped', (payload) => {
    cache.delete(`${payload.agent_id}:${payload.repo_id}`)
  })
}

/** The lines collected for the running backups that `matches` picks. */
export function cachedHookOutput(
  matches: (output: CachedHookOutput) => boolean,
): HookOutputEntry[] {
  return [...cache.values()].filter(matches).flatMap((output) => output.lines)
}
