// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import type { RepoCopyResponse } from '../types/generated'

/** A healthy copy in repository 20, made once. */
export function repoCopyFixture(overrides: Partial<RepoCopyResponse> = {}): RepoCopyResponse {
  return {
    target_repo_id: 20,
    target_repo_name: 'second-site',
    enabled: true,
    after_backup: true,
    cron_expression: '0 5 * * *',
    max_lag_hours: 48,
    activity: 'idle',
    next_run_at: '2026-12-26T05:00:00Z',
    last_run_at: '2026-12-25T05:10:00Z',
    last_outcome: 'ok',
    last_error: null,
    last_synced_at: '2026-12-25T05:00:00Z',
    lag_secs: 3600,
    behind: false,
    copied_archives: 12,
    target_bytes: 1024 * 1024,
    ...overrides,
  }
}
