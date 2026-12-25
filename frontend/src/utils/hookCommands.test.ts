// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { describe, expect, it } from 'vitest'
import limits from '../../../testdata/parity/hooks.json'
import { MAX_HOOK_COMMAND_TIMEOUT_SECONDS, commandPreview, hookCommand } from './hookCommands'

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
})
