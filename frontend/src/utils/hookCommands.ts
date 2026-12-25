// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import type { HookCommand } from '../types/generated'

/**
 * `shared::hooks::MAX_HOOK_COMMAND_TIMEOUT_SECONDS` (24 hours). The server
 * rejects anything above it, so the form caps the field at the same value
 * rather than letting a save fail on a number the input accepted. Both sides
 * assert against testdata/parity/hooks.json.
 */
export const MAX_HOOK_COMMAND_TIMEOUT_SECONDS = 86_400

/** The server's bound on a schedule's own hook timeout (`MAX_HOOK_TIMEOUT_SECONDS`), one hour. */
export const MAX_HOOK_TIMEOUT_SECONDS = 3_600

/** Builds a hook command that inherits the schedule's hook timeout. */
export function hookCommand(command: string, timeoutSeconds: number | null = null): HookCommand {
  return { command, timeout_seconds: timeoutSeconds }
}

/**
 * A hook command in one line: its first line that is not blank or a comment,
 * without the directory of the program it starts with, which would take up
 * the whole line on a phone.
 */
export function commandPreview(command: string): string {
  const lines = command
    .split('\n')
    .map((line) => line.trim())
    .filter((line) => line.length > 0)
  const line = lines.find((l) => !l.startsWith('#')) ?? lines[0] ?? ''
  return line.replace(/^\/\S*\//, '')
}
