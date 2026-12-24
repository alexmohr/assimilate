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
