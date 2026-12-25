// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import type { DumpProgress } from '../types/generated/DumpProgress'
import { sourceName } from './databaseRuntimes'
import { formatBytes, formatDuration } from './format'

/** The database dump a backup is running, as last reported. */
export interface RunningDump {
  dump: DumpProgress
  /** When the dump started by this browser's clock, in milliseconds. */
  startedAt: number
}

function dumpName(dump: DumpProgress): string {
  return `${sourceName(dump.source)} / ${dump.database}`
}

/**
 * The dump a report leaves running, or null once it has finished or failed.
 * Reports round the time down to whole seconds, so the earliest start any of
 * them gave for the dump on `shown` stands: its time never steps back.
 */
export function runningDump(dump: DumpProgress, shown: RunningDump | null): RunningDump | null {
  switch (dump.phase) {
    case 'preparing':
    case 'sending': {
      const startedAt = Date.now() - dump.elapsed_secs * 1000
      const same = shown !== null && dumpName(shown.dump) === dumpName(dump)
      return { dump, startedAt: same ? Math.min(shown.startedAt, startedAt) : startedAt }
    }
    case 'finished':
    case 'failed':
      return null
  }
}

/** What the progress card says about a running dump at `now`. */
export function describeDump({ dump, startedAt }: RunningDump, now: number): string {
  const name = dumpName(dump)
  // The clock of the page may tick just before the report came in.
  const elapsed = formatDuration(Math.max(0, Math.floor((now - startedAt) / 1000)))
  return dump.bytes === 0
    ? `${name}, preparing for ${elapsed}`
    : `${name}, ${formatBytes(dump.bytes)} in ${elapsed}`
}
