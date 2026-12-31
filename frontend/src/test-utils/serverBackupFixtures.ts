// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import type { ServerBackupRepoResponse, ServerBackupResponse } from '../types/generated'

export function serverBackupRepoFixture(
  overrides: Partial<ServerBackupRepoResponse> = {},
): ServerBackupRepoResponse {
  return {
    repo_id: 1,
    name: 'server-vault',
    encryption: 'repokey-blake2',
    selected: true,
    refused: null,
    shared_with: [],
    append_only: false,
    last_success_at: '2026-12-26T03:16:00Z',
    over_quota: null,
    ...overrides,
  }
}

export function serverBackupFixture(
  overrides: Partial<ServerBackupResponse> = {},
): ServerBackupResponse {
  return {
    enabled: true,
    cron_expression: '15 3 * * *',
    keep_daily: 7,
    keep_weekly: 4,
    keep_monthly: 6,
    next_run_at: '2026-12-27T03:15:00Z',
    running: false,
    health: 'current',
    recovery_kit: { state: 'current', exported_at: '2026-12-20T10:00:00Z' },
    repos: [serverBackupRepoFixture()],
    runs: [],
    ...overrides,
  }
}
