// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { describe, expect, it } from 'vitest'
import limits from '../../../testdata/parity/hooks.json'
import {
  MAX_HOOK_COMMAND_TIMEOUT_SECONDS,
  commandPreview,
  commandsMissingFrom,
  hookCommand,
  opensCommands,
  sameCommands,
} from './hookCommands'

describe('hookCommands', () => {
  it('caps the timeout at the limit the server enforces', () => {
    expect(MAX_HOOK_COMMAND_TIMEOUT_SECONDS).toBe(limits.max_hook_command_timeout_seconds)
  })

  it('builds a command that inherits the schedule timeout by default', () => {
    expect(hookCommand('echo hi')).toEqual({ command: 'echo hi', timeout_seconds: null })
    expect(hookCommand('sleep 5', 30)).toEqual({ command: 'sleep 5', timeout_seconds: 30 })
  })

  it.each([
    ['systemctl stop app', 'systemctl stop app'],
    ['/opt/app/bin/stop --now /srv/data', 'stop --now /srv/data'],
    ['# why\n\n  /usr/bin/sync\necho done', 'sync'],
    ['TMP=/var/tmp run-it', 'TMP=/var/tmp run-it'],
    ['# only a comment', '# only a comment'],
    ['', ''],
  ])('sums up %j as %j', (command, preview) => {
    expect(commandPreview(command)).toBe(preview)
  })

  // Scripts tend to start the same way, so those lines tell none of them apart.
  it.each([
    ['set -eu\nSTORAGE=nas\nMOUNT=/mnt/pve/$STORAGE\npvesm status', 'pvesm status'],
    ['set -o pipefail\nexport A="b c"\n/usr/bin/sync', 'sync'],
    ['OUT=$(date)\necho "$OUT"', 'OUT=$(date)'],
    ['set -eu\nSTORAGE=nas', 'set -eu'],
  ])('looks past shell options and variables in %j for %j', (command, preview) => {
    expect(commandPreview(command)).toBe(preview)
  })

  it('compares command lists by content and order', () => {
    const [a, b] = [hookCommand('a'), hookCommand('b', 30)]
    expect(sameCommands([a, b], [hookCommand('a'), hookCommand('b', 30)])).toBe(true)
    expect(sameCommands([a, b], [b, a])).toBe(false)
    expect(sameCommands([a], [a, b])).toBe(false)
    expect(sameCommands([hookCommand('a', NaN)], [hookCommand('a', NaN)])).toBe(true)
  })

  it('finds the commands another list does not have, by their text alone', () => {
    const other = [hookCommand('dump', 600)]
    const list = [hookCommand(' dump\n'), hookCommand('dump --all'), hookCommand('sync')]
    expect(commandsMissingFrom(other, list)).toEqual([list[1], list[2]])
    expect(commandsMissingFrom([], list)).toEqual(list)
  })

  it('matches each copy of a command with one copy only', () => {
    const [sync, dump] = [hookCommand('sync'), hookCommand('dump')]
    expect(commandsMissingFrom([sync], [sync, dump, sync])).toEqual([dump, sync])
    expect(commandsMissingFrom([sync, sync], [sync])).toEqual([])
  })

  it('knows the link that opens the commands', () => {
    expect(opensCommands('commands')).toBe(true)
    expect(opensCommands(undefined)).toBe(false)
  })
})
