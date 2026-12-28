// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { describe, expect, it } from 'vitest'
import { makeJobQueue, makeQueuedJob } from '../test-utils/jobQueue'
import type { JobOrigin, RepoOpKind } from '../types/generated'
import {
  elapsedSince,
  jobKindLabel,
  jobLimitsPreview,
  jobOriginLabel,
  limitsText,
  waitText,
} from './jobQueue'

describe('job queue labels', () => {
  it('names every kind of job', () => {
    const labels: Record<RepoOpKind, string> = {
      agent_backup: 'Backup',
      agent_check: 'Integrity check',
      agent_verify: 'Verify',
      server_sync: 'Repository sync',
      break_lock: 'Break lock',
      delete_archive: 'Archive deletion',
      undo_deletes: 'Undo deletes',
      compact_repo: 'Compaction',
      maintenance: 'Maintenance',
      mount: 'Mounted archive',
      offsite_copy: 'Offsite copy',
      repo_copy: 'Repository copy',
      server_backup: 'Server backup',
      restore_test: 'Restore test',
    }
    const kinds = Object.keys(labels) as RepoOpKind[]
    expect(Object.fromEntries(kinds.map((kind) => [kind, jobKindLabel(kind)]))).toEqual(labels)
  })

  it('names what asked for a job', () => {
    const origins: JobOrigin[] = ['schedule', 'manual', 'catch_up']
    expect(origins.map(jobOriginLabel)).toEqual(['Scheduled', 'Started by hand', 'Catch-up'])
  })
})

describe('waitText', () => {
  it('names each limit a job waits for', () => {
    const job = makeQueuedJob({
      waiting_for: ['overall_limit', 'repository_host_limit', 'agent_limit'],
    })
    expect(waitText(job)).toBe(
      'Waits for the limit of jobs on this server and the limit of jobs on nas.example.com and the limit of jobs on agent web-01',
    )
  })

  it('names the repository in use', () => {
    expect(waitText(makeQueuedJob({ waiting_for: ['repository'] }))).toBe(
      'Waits for repository nas-daily, which is in use',
    )
  })

  it('says so when nothing holds the job back any more', () => {
    expect(waitText(makeQueuedJob({ waiting_for: [] }))).toBe('Next in line')
  })

  it('copes with a host or an agent without a name', () => {
    const job = makeQueuedJob({
      waiting_for: ['repository_host_limit', 'agent_limit'],
      repo_host: null,
      hostname: null,
    })
    expect(waitText(job)).toBe(
      'Waits for the limit of jobs on the repository host and the limit of jobs on agent 3',
    )
  })
})

describe('elapsedSince', () => {
  it('counts from then to now, and never below zero', () => {
    const now = Date.parse('2026-05-31T10:02:05Z')
    expect(elapsedSince('2026-05-31T10:00:00Z', now)).toBe('2m 5s')
    expect(elapsedSince('2026-05-31T10:03:00Z', now)).toBe('0s')
  })
})

describe('limitsText', () => {
  it('lists the limits that are set', () => {
    const { limits } = makeJobQueue([], { overall: 4, per_repo_host: 2, per_agent: 1 })
    expect(limitsText(limits)).toBe(
      'Jobs at the same time: at most 4 on this server, 2 per repository host, 1 per agent.',
    )
  })

  it('says when there is none', () => {
    expect(limitsText(makeJobQueue().limits)).toContain('No limit is set')
  })
})

describe('jobLimitsPreview', () => {
  const none = {
    max_concurrent_jobs: 0,
    max_concurrent_jobs_per_repo_host: 0,
    max_concurrent_jobs_per_agent: 0,
  }

  it('names the limits that are set, or that there is none', () => {
    expect(jobLimitsPreview(none)).toBe('No limit')
    expect(
      jobLimitsPreview({ ...none, max_concurrent_jobs: 8, max_concurrent_jobs_per_agent: 1 }),
    ).toBe('At most 8 on this server, 1 per agent')
  })

  it('says when one cannot be saved', () => {
    expect(
      jobLimitsPreview({ ...none, max_concurrent_jobs: 8, max_concurrent_jobs_per_agent: NaN }),
    ).toBe('A limit needs a valid value')
  })
})
