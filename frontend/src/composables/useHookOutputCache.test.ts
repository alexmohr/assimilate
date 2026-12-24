// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { beforeEach, describe, expect, it, vi } from 'vitest'
import { pushWs, resetWsMock, setWsStatus } from '../test-utils/wsMock'
import { cachedHookOutput, collectHookOutput } from './useHookOutputCache'

vi.mock('./useWebSocket', () => import('../test-utils/wsMock'))

function print(line: string, repoId = 20): void {
  pushWs('BackupLog', {
    agent_id: 10,
    repo_id: repoId,
    schedule_id: 1,
    line: JSON.stringify({ type: 'hook_output', phase: 'pre_backup', stream: 'stdout', line }),
  })
}

const lines = (): string[] => cachedHookOutput((o) => o.scheduleId === 1).map((e) => e.line)

describe('useHookOutputCache', () => {
  beforeEach(() => {
    resetWsMock()
    collectHookOutput()
    setWsStatus('disconnected')
    setWsStatus('connected')
  })

  it('keeps what a running backup printed, ignoring other log lines', () => {
    print('one')
    print('two')
    pushWs('BackupLog', { agent_id: 10, repo_id: 20, schedule_id: 1, line: 'borg says hi' })

    expect(lines()).toEqual(['one', 'two'])
  })

  it('drops everything on reconnect, which replays it', () => {
    print('one')
    setWsStatus('reconnecting')
    expect(lines()).toEqual(['one'])

    setWsStatus('connected')
    expect(lines()).toEqual([])
  })

  it('forgets a run that completed or stopped', () => {
    print('one')
    print('other', 21)

    pushWs('BackupCompleted', { agent_id: 10, report: { repo_id: 20 } })
    expect(lines()).toEqual(['other'])

    pushWs('BackupStopped', { agent_id: 10, repo_id: 21 })
    expect(lines()).toEqual([])
  })

  it('starts a new run of the same schedule from nothing', () => {
    print('stale')

    pushWs('BackupStarted', { agent_id: 11, schedule_id: 1 })
    expect(lines()).toEqual(['stale'])

    pushWs('BackupStarted', { agent_id: 10, schedule_id: 1 })
    expect(lines()).toEqual([])
  })
})
