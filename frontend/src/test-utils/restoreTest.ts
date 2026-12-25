// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import type { RestoreTestTarget } from '../types/generated'

/** A host whose archives in `nas-daily` passed their latest restore test. */
export function makeRestoreTest(overrides: Partial<RestoreTestTarget> = {}): RestoreTestTarget {
  return {
    schedule_id: 1,
    schedule_name: 'nightly',
    agent_id: 3,
    hostname: 'web-01',
    repo_id: 5,
    repo_name: 'nas-daily',
    state: 'verified',
    running: false,
    verified_at: '2026-05-31T10:00:00Z',
    last_status: 'passed',
    last_finished_at: '2026-05-31T10:00:00Z',
    last_archive_name: 'web-01-2026-05-30',
    last_files: 50,
    last_bytes: 1048576,
    last_error: null,
    ...overrides,
  }
}
