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

/** Whether two command lists hold the same commands in the same order. */
export function sameCommands(a: readonly HookCommand[], b: readonly HookCommand[]): boolean {
  return (
    a.length === b.length &&
    a.every(
      (command, index) =>
        command.command === b[index].command &&
        // An invalid timeout is NaN, which `===` never matches with itself.
        Object.is(command.timeout_seconds, b[index].timeout_seconds),
    )
  )
}

/**
 * The commands of `list` that `other` does not have too. The server matches a
 * schedule's commands with the host's the same way, by their trimmed text
 * alone, to run one that both have once (`merge_repeats` in `file_set.rs`).
 * Each copy in `other` matches one in `list`, so further copies are missing.
 */
export function commandsMissingFrom(
  other: readonly HookCommand[],
  list: readonly HookCommand[],
): HookCommand[] {
  const unmatched = other.map((command) => command.command.trim())
  return list.filter((command) => {
    const index = unmatched.indexOf(command.command.trim())
    if (index === -1) return true
    unmatched.splice(index, 1)
    return false
  })
}

/** The value of `?open=` that a failed command's link carries. */
export function opensCommands(value: unknown): value is 'commands' {
  return value === 'commands'
}

/** Shell options (`set -eu`) or a lone assignment (`STORAGE=nas`): how scripts begin, not what they do. */
const SETUP_LINE =
  /^(?:set\s+[-+][\w\s+-]*|(?:export\s+)?\w+=(?:"[^"`(]*"|'[^']*'|[^\s"'$`;]|\$\w+|\$\{\w+\})*);?$/

/**
 * A hook command in one line: its first line that does something, past blank
 * lines, comments, shell options and variables, without the directory of the program it starts with, which would take up
 * the whole line on a phone.
 */
export function commandPreview(command: string): string {
  const lines = command
    .split('\n')
    .map((line) => line.trim())
    .filter((line) => line.length > 0)
  const code = lines.filter((line) => !line.startsWith('#'))
  const line = code.find((l) => !SETUP_LINE.test(l)) ?? code[0] ?? lines[0] ?? ''
  return line.replace(/^\/\S*\//, '')
}
