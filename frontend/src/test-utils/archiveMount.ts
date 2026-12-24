// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import type { ArchiveMount } from '../types/generated'

/** An archive mounted on `web-01`, for tests to adjust. */
export function makeArchiveMount(overrides: Partial<ArchiveMount> = {}): ArchiveMount {
  return {
    id: '5f0c7e0e-0b5f-4f0e-9d0c-3c1f2a4b5c6d',
    repo_id: 5,
    repo_name: 'nas-daily',
    agent_id: 3,
    hostname: 'web-01',
    archive_name: 'web-01-2026-05-30',
    mount_point: '/run/assimilate/mounts/5/web-01-2026-05-30',
    status: 'mounted',
    error_message: null,
    idle_timeout_minutes: 30,
    requested_by: 'admin',
    requested_at: '2026-05-31T10:00:00Z',
    ...overrides,
  }
}
