// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import type { JobQueueResponse, QueuedJobResponse } from '../types/generated'

/** A scheduled backup of `web-01` waiting for its turn, for tests to adjust. */
export function makeQueuedJob(overrides: Partial<QueuedJobResponse> = {}): QueuedJobResponse {
  return {
    id: '0b0f3a52-6a53-4c43-9d0e-5f0f1f0d7a11',
    kind: 'agent_backup',
    origin: 'schedule',
    state: 'waiting',
    waiting_for: ['overall_limit'],
    repo_id: 5,
    repo_name: 'nas-daily',
    repo_host: 'nas.example.com',
    agent_id: 3,
    hostname: 'web-01',
    schedule_id: 7,
    schedule_name: 'Nightly',
    due_at: '2026-05-31T10:00:00Z',
    queued_at: '2026-05-31T10:00:00Z',
    started_at: null,
    can_cancel: true,
    ...overrides,
  }
}

/** A queue holding `jobs`, without any limit unless given. */
export function makeJobQueue(
  jobs: QueuedJobResponse[] = [],
  limits: Partial<JobQueueResponse['limits']> = {},
): JobQueueResponse {
  return { jobs, limits: { overall: 0, per_repo_host: 0, per_agent: 0, ...limits } }
}
