// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { describe, expect, it } from 'vitest'
import { renderWithPlugins } from '../test-utils'
import ServerBackupRuns from './ServerBackupRuns.vue'
import type { ServerBackupRunResponse } from '../types/generated'

const RUN: ServerBackupRunResponse = {
  id: 1,
  repo_id: 1,
  repo_name: 'server-vault',
  started_at: '2026-12-26T03:15:00Z',
  finished_at: '2026-12-26T03:16:00Z',
  outcome: 'ok',
  archive_name: 'assimilate-server:2026-12-26T03:15:00',
  size_bytes: 2048,
  error: null,
}

describe('ServerBackupRuns', () => {
  it('says so when nothing ran', () => {
    const wrapper = renderWithPlugins(ServerBackupRuns, { props: { runs: [] } })
    expect(wrapper.text()).toContain('The server has not been backed up yet.')
  })

  it('shows what each run wrote or why it failed', () => {
    const failed: ServerBackupRunResponse = {
      ...RUN,
      id: 2,
      outcome: 'failed',
      archive_name: null,
      size_bytes: null,
      error: 'pg_dump failed',
    }
    const rows = renderWithPlugins(ServerBackupRuns, { props: { runs: [RUN, failed] } }).findAll(
      'tbody tr',
    )
    expect(rows[0].text()).toContain('assimilate-server:2026-12-26T03:15:00')
    expect(rows[0].text()).toContain('2.0 KB')
    expect(rows[1].text()).toContain('pg_dump failed')
    expect(rows[1].text()).toContain('Unknown')
  })
})
