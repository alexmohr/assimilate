// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import type { OffsiteCopyResponse } from '../types/generated'

/** A healthy offsite copy, scheduled daily and synced once. */
export function offsiteCopyFixture(
  overrides: Partial<OffsiteCopyResponse> = {},
): OffsiteCopyResponse {
  return {
    enabled: true,
    endpoint: 'https://s3.example.com',
    region: 'eu-central-1',
    bucket: 'backups',
    prefix: 'borg/web',
    access_key_id: 'AKID',
    cron_expression: '0 5 * * *',
    after_maintenance: true,
    max_lag_hours: 48,
    next_run_at: '2026-12-26T05:00:00Z',
    last_run_at: '2026-12-25T05:10:00Z',
    last_outcome: 'ok',
    last_error: null,
    last_synced_at: '2026-12-25T05:00:00Z',
    lag_secs: 3600,
    behind: false,
    synced_bytes: 1024 * 1024,
    synced_files: 12,
    uploaded_bytes: 2048,
    ...overrides,
  }
}
