// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { describe, expect, it, vi, beforeEach, afterEach } from 'vitest'
import { flushPromises, type DOMWrapper } from '@vue/test-utils'
import { apiClient } from '../api/client'
import { renderWithPlugins } from '../test-utils'
import { hookCache } from '../test-utils/hookOutputCacheMock'
import { parseHookOutput } from '../utils/hookOutput'
import DashboardView from './DashboardView.vue'

function mockOverviewData(running_operations: Array<Record<string, unknown>> = []): {
  data: Record<string, unknown>
} {
  return {
    data: {
      summary: {
        protected_hosts: 0,
        eligible_hosts: 0,
        needs_attention: 0,
        running_operations: running_operations.length,
        total_storage_bytes: 0,
      },
      findings: [],
      protection: {
        protected_hosts: 0,
        eligible_hosts: 0,
        protected_agent_links: [],
        unassigned_agents: [],
        never_succeeded_targets: 0,
        never_succeeded_agents: [],
        disabled_only_agents: [],
      },
      running_operations,
      upcoming_schedules: [],
      repository_capacity: [],
    },
  }
}

function defaultApiHandler(url: string): Promise<{ data: unknown }> {
  if (url.startsWith('/stats/summary')) {
    return Promise.resolve({
      data: {
        total_hosts: 0,
        online_hosts: 0,
        total_repos: 0,
        total_size_bytes: 0,
        total_backups: 0,
        recent_failures: 0,
        storage_by_repo: [],
      },
    })
  }
  if (url === '/stats/dashboard-overview') {
    return Promise.resolve(mockOverviewData())
  }
  return Promise.resolve({ data: [] })
}

const { wsHandlers } = vi.hoisted(() => ({
  wsHandlers: {} as Record<string, (payload: unknown) => void>,
}))

// jscpd:ignore-start -- test setup boilerplate (vi.mock factories cannot reference module-scoped helpers)
vi.mock('vue-chartjs', () => ({
  Line: { template: '<canvas />' },
}))

vi.mock('chart.js', () => {
  const Chart = { register: vi.fn() }
  const CategoryScale = {}
  const LinearScale = {}
  const PointElement = {}
  const LineElement = {}
  const Title = {}
  const Tooltip = {}
  const Legend = {}
  const Filler = {}
  return {
    Chart,
    CategoryScale,
    LinearScale,
    PointElement,
    LineElement,
    Title,
    Tooltip,
    Legend,
    Filler,
  }
})

vi.mock('../api/client', () => ({
  apiClient: { get: vi.fn() },
}))

vi.mock('../composables/useWebSocket', () => ({
  useWebSocket: (): {
    onMessage: (event: string, handler: (payload: unknown) => void) => void
    status: { value: string }
  } => ({
    onMessage: (event: string, handler: (payload: unknown) => void): void => {
      wsHandlers[event] = handler
    },
    status: { value: 'disconnected' },
  }),
}))

vi.mock('../composables/useHookOutputCache', () => import('../test-utils/hookOutputCacheMock'))

vi.mock('../composables/useTimezone', () => ({
  useTimezone: (): { timezone: { value: 'UTC' }; allTimezones: [] } => ({
    timezone: { value: 'UTC' },
    allTimezones: [],
  }),
}))

vi.mock('../utils/logger', () => ({
  logger: { error: vi.fn(), warn: vi.fn(), info: vi.fn() },
}))

vi.mock('../utils/format', () => ({
  formatBytes: (n: number): string => `${n}B`,
  relativeTime: (s: string): string => `rel:${s}`,
  formatDuration: (n: number): string => `${n}s`,
}))

vi.mock('../utils/cron', () => ({
  cronToHuman: (s: string): string => `cron:${s}`,
}))
// jscpd:ignore-end

/** Overview response with a single finding for tests that verify findings rendering. */
function overviewWithFindings() {
  return {
    summary: {
      protected_hosts: 0,
      eligible_hosts: 0,
      needs_attention: 1,
      running_operations: 0,
      total_storage_bytes: 0,
    },
    findings: [
      {
        id: 'f1',
        kind: 'backup_failed',
        severity: 'critical',
        reason: 'Backup failed',
        destination: { kind: 'host', hostname: 'web-01' },
      },
    ],
    protection: {
      protected_hosts: 0,
      eligible_hosts: 0,
      protected_agent_links: [],
      unassigned_agents: [],
      never_succeeded_targets: 0,
      never_succeeded_agents: [],
      disabled_only_agents: [],
    },
    running_operations: [],
    upcoming_schedules: [],
    repository_capacity: [],
  }
}

/** apiClient.get mock that returns a finding-bearing overview, defaulting everything else. */
function overviewWithFindingsHandler(): (url: string) => ReturnType<typeof defaultApiHandler> {
  return (url: string) => {
    if (url === '/stats/dashboard-overview') {
      return Promise.resolve({ data: overviewWithFindings() })
    }
    return defaultApiHandler(url)
  }
}

vi.mocked(apiClient.get).mockImplementation(defaultApiHandler)
describe('DashboardView', () => {
  beforeEach(() => {
    vi.clearAllMocks()
  })

  it('renders without throwing', () => {
    const wrapper = renderWithPlugins(DashboardView)
    expect(wrapper.exists()).toBe(true)
  })

  it('shows loading skeleton state initially', () => {
    const wrapper = renderWithPlugins(DashboardView)
    expect(wrapper.find('.dashboard').exists()).toBe(true)
  })

  it('renders the dashboard container element', () => {
    const wrapper = renderWithPlugins(DashboardView)
    expect(wrapper.find('.dashboard').exists()).toBe(true)
  })
})

describe('DashboardView attention panel', () => {
  beforeEach(() => {
    vi.clearAllMocks()
  })

  afterEach(() => {
    vi.mocked(apiClient.get).mockImplementation(defaultApiHandler)
  })

  it('hides NeedsAttention when findings are empty', async () => {
    const wrapper = renderWithPlugins(DashboardView)
    await flushPromises()

    expect(wrapper.find('#needs-attention').exists()).toBe(false)
  })

  it('shows NeedsAttention when findings exist', async () => {
    vi.mocked(apiClient.get).mockImplementation(overviewWithFindingsHandler())

    const wrapper = renderWithPlugins(DashboardView)
    await flushPromises()

    expect(wrapper.find('#needs-attention').exists()).toBe(true)
  })

  it('keeps both dashboard columns whether or not there are findings', async () => {
    // The two columns are independent stacks, so a missing NeedsAttention just
    // shortens the left one - it no longer reshapes the grid around it, which
    // is what left a panel-sized hole beside the taller column.
    const empty = renderWithPlugins(DashboardView)
    await flushPromises()
    expect(empty.findAll('.dashboard-column')).toHaveLength(2)

    vi.mocked(apiClient.get).mockImplementation(overviewWithFindingsHandler())
    const withFindings = renderWithPlugins(DashboardView)
    await flushPromises()
    expect(withFindings.findAll('.dashboard-column')).toHaveLength(2)
  })

  it('gives the calendar a half-width column rather than a third of the row', async () => {
    // Three panels across left the calendar too narrow for seven day columns,
    // and the last of them was clipped away entirely.
    const wrapper = renderWithPlugins(DashboardView)
    await flushPromises()

    expect(wrapper.find('.summary-row').exists()).toBe(true)
    const column = wrapper.findComponent({ name: 'BackupCalendar' }).element.parentElement
    expect(column?.classList.contains('dashboard-column')).toBe(true)
  })

  it('re-fetches overview when findings are dismissed', async () => {
    const getSpy = vi.mocked(apiClient.get)
    getSpy.mockImplementation(overviewWithFindingsHandler())

    const wrapper = renderWithPlugins(DashboardView)
    await flushPromises()

    // NeedsAttention should be visible when findings exist
    expect(wrapper.find('#needs-attention').exists()).toBe(true)

    // Emit dismissed from the parent component's scope via the NeedsAttention component
    // We find it by component name and emit on its wrapper
    const needsAttWrapper = wrapper.findComponent({ name: 'NeedsAttention' })
    if (needsAttWrapper.exists()) {
      needsAttWrapper.vm.$emit('dismissed')
      await flushPromises()
    }

    // The fetchOverview call should have been made again (overview endpoint called at least twice)
    const overviewCalls = getSpy.mock.calls.filter(([url]) => url === '/stats/dashboard-overview')
    expect(overviewCalls.length).toBeGreaterThanOrEqual(2)
  })

  it('renders fallback em-dash when summary lacks next_backup_at', async () => {
    const wrapper = renderWithPlugins(DashboardView)
    await flushPromises()

    // The default overview response has no next_backup_at, so the fallback should appear
    const dashPlaceholder = wrapper.text()
    expect(dashPlaceholder).toContain('\u2014')
  })

  it('stacks the calendar under NeedsAttention in the same column', async () => {
    vi.mocked(apiClient.get).mockImplementation(overviewWithFindingsHandler())

    const wrapper = renderWithPlugins(DashboardView)
    await flushPromises()

    const [left, right] = wrapper.findAll('.dashboard-column')
    expect(left.find('#needs-attention').exists()).toBe(true)
    expect(left.findComponent({ name: 'BackupCalendar' }).exists()).toBe(true)
    // Capacity sits under Recent activity, so the two columns end at about the same height.
    expect(left.findComponent({ name: 'RepositoryCapacity' }).exists()).toBe(false)
    expect(right.findComponent({ name: 'RecentActivityWidget' }).exists()).toBe(true)
    expect(right.findComponent({ name: 'RepositoryCapacity' }).exists()).toBe(true)
  })

  it('hides NeedsAttention after dismiss when fetchOverview returns empty findings', async () => {
    const getSpy = vi.mocked(apiClient.get)
    getSpy.mockImplementation(overviewWithFindingsHandler())

    const wrapper = renderWithPlugins(DashboardView)
    await flushPromises()

    expect(wrapper.find('#needs-attention').exists()).toBe(true)

    // On next fetchOverview, return findings with no results
    getSpy.mockImplementation((url: string) => {
      if (url === '/stats/dashboard-overview') {
        return Promise.resolve({
          data: { ...overviewWithFindings(), findings: [] },
        })
      }
      return defaultApiHandler(url)
    })

    const needsAttWrapper = wrapper.findComponent({ name: 'NeedsAttention' })
    expect(needsAttWrapper.exists()).toBe(true)
    needsAttWrapper.vm.$emit('dismissed')
    await flushPromises()

    // After dismiss and fetchOverview with empty findings, NeedsAttention should hide
    expect(wrapper.find('#needs-attention').exists()).toBe(false)

    // The column it lived in stays, now led by the calendar.
    const column = wrapper.findAll('.dashboard-column')[0]
    expect(column.findComponent({ name: 'BackupCalendar' }).exists()).toBe(true)
  })
})

describe('DashboardView success ring', () => {
  beforeEach(() => {
    vi.clearAllMocks()
  })

  afterEach(() => {
    vi.mocked(apiClient.get).mockImplementation(defaultApiHandler)
  })

  function activityEntry(id: number, status: string): Record<string, unknown> {
    return {
      id,
      hostname: 'web-server-01',
      target_name: 'server-daily',
      started_at: '2026-06-01T10:00:00Z',
      finished_at: '2026-06-01T10:05:00Z',
      status,
      duration_secs: 300,
    }
  }

  function runningOperation(overrides: Record<string, unknown> = {}): Record<string, unknown> {
    return {
      report_id: 11,
      status: 'running',
      hostname: 'web-server-01',
      agent_id: 5,
      schedule_id: 7,
      schedule_name: 'daily-web',
      repo_id: 3,
      repo_name: 'server-daily',
      started_at: '2026-06-01T10:00:00Z',
      destination: { kind: 'schedule', schedule_id: 7 },
      ...overrides,
    }
  }

  function dashboardWithBackups(): (url: string) => ReturnType<typeof defaultApiHandler> {
    return (url: string) => {
      if (url === '/stats/dashboard-overview') {
        return Promise.resolve(mockOverviewData([runningOperation()]))
      }
      return defaultApiHandler(url)
    }
  }

  // Mocks a single running operation (schedule 7 / repo 3) plus its
  // /stats/activity fetch, letting the caller vary the response (or reject)
  // per call so retry behavior can be exercised without repeating the
  // dashboard-overview/URL-matching boilerplate in every test.
  function mockActivityRetry(
    activityResponse: (
      callCount: number,
    ) => Promise<Array<{ status: string; duration_secs: number }>>,
  ): () => number {
    let activityCallCount = 0
    vi.mocked(apiClient.get).mockImplementation((url: string) => {
      if (url === '/stats/dashboard-overview') {
        return Promise.resolve(
          mockOverviewData([runningOperation({ started_at: new Date().toISOString() })]),
        )
      }
      if (url.startsWith('/stats/activity') && url.includes('schedule_id=7')) {
        activityCallCount++
        return activityResponse(activityCallCount).then((data) => ({ data }))
      }
      return defaultApiHandler(url)
    })
    return () => activityCallCount
  }

  async function renderDashboard(): Promise<ReturnType<typeof renderWithPlugins>> {
    const wrapper = renderWithPlugins(DashboardView)
    await flushPromises()
    return wrapper
  }

  it('counts passed, warned, and failed separately instead of folding warnings into failed', async () => {
    vi.mocked(apiClient.get).mockImplementation((url: string) => {
      if (url.startsWith('/stats/activity')) {
        return Promise.resolve({
          data: [
            activityEntry(1, 'success'),
            activityEntry(2, 'success'),
            activityEntry(3, 'warning'),
            activityEntry(4, 'failed'),
          ],
        })
      }
      return defaultApiHandler(url)
    })

    const wrapper = renderWithPlugins(DashboardView)
    await flushPromises()

    expect(wrapper.text()).toContain('Passed: 2')
    expect(wrapper.text()).toContain('Warned: 1')
    expect(wrapper.text()).toContain('Failed: 1')
  })

  it('does not count a warning as a failure in the success rate', async () => {
    vi.mocked(apiClient.get).mockImplementation((url: string) => {
      if (url.startsWith('/stats/activity')) {
        return Promise.resolve({
          data: [
            activityEntry(1, 'success'),
            activityEntry(2, 'success'),
            activityEntry(3, 'warning'),
          ],
        })
      }
      return defaultApiHandler(url)
    })

    const wrapper = renderWithPlugins(DashboardView)
    await flushPromises()

    // 2 of 3 are strict successes; if the warning were folded into "failed"
    // this would read 33% instead.
    expect(wrapper.text()).toContain('67%')
  })

  // The range buttons drive the query, so a click has to reach the fetch - a
  // control that only repaints itself looks like it worked and does not. The
  // control is addressed by its group label: BackupStatsWidget sits on the
  // same page with its own 7d button over the same endpoint, so an unscoped
  // selector passes this test without the success ring changing at all.
  it('refetches the success rate over the chosen range', async () => {
    const wrapper = await renderDashboard()
    const rangeCalls = (): string[] =>
      vi
        .mocked(apiClient.get)
        .mock.calls.map((c) => String(c[0]))
        .filter((u) => u.startsWith('/stats/activity?days='))
    const before = rangeCalls().length

    await wrapper
      .findAll('[aria-label="Success rate range"] .segmented-option')
      .find((b) => b.text() === '7d')!
      .trigger('click')
    await flushPromises()

    expect(rangeCalls().length).toBe(before + 1)
    expect(rangeCalls().at(-1)).toContain('days=7')
  })

  it('refetches the success rate for the chosen repo', async () => {
    vi.mocked(apiClient.get).mockImplementation((url: string) => {
      if (url === '/repos') {
        return Promise.resolve({ data: [{ id: 5, name: 'repo-alpha' }] })
      }
      return defaultApiHandler(url)
    })
    const wrapper = await renderDashboard()
    const repoCalls = (): string[] =>
      vi
        .mocked(apiClient.get)
        .mock.calls.map((c) => String(c[0]))
        .filter((u) => u.startsWith('/stats/activity?days='))
    const before = repoCalls().length

    const successControls = wrapper
      .findAll('.chart-range-controls')
      .find((c) => c.find('[aria-label="Success rate range"]').exists())!
    await successControls.find('select').setValue('5')
    await flushPromises()

    expect(repoCalls().length).toBe(before + 1)
    expect(repoCalls().at(-1)).toContain('repo_id=5')
  })

  // jscpd:ignore-start -- test boilerplate: repeated mock setup patterns
  it('hydrates active backups from running operations after reload', async () => {
    vi.mocked(apiClient.get).mockImplementation(dashboardWithBackups())
    const wrapper = await renderDashboard()

    expect(wrapper.text()).toContain('Backups in progress')
    expect(wrapper.text()).toContain('web-server-01')
    expect(wrapper.text()).toContain('server-daily')
    // The Next backup tile keeps its time and says how many are running on a line of its own.
    expect(wrapper.text()).not.toContain('Active')
    expect(wrapper.text()).toContain('1 running now')
  })

  it('renders live progress from a BackupLog stream for the matching backup', async () => {
    vi.mocked(apiClient.get).mockImplementation(dashboardWithBackups())
    const wrapper = await renderDashboard()

    wsHandlers['BackupLog']({
      hostname: 'web-server-01',
      agent_id: 5,
      repo_id: 3,
      schedule_id: 7,
      line: JSON.stringify({
        type: 'archive_progress',
        nfiles: 29_098,
        original_size: 370_800_000,
        path: 'usr/share/locale/en_GB/LC_MESSAGES/plasma_applet_org.kde.plasma.digitalclock.mo',
      }),
    })
    await flushPromises()

    expect(wrapper.text()).toContain('29,098 files')
    expect(wrapper.text()).toContain('370800000B')
    expect(wrapper.find('.active-backup-progress-path').text()).toBe(
      'usr/share/locale/en_GB/LC_MESSAGES/plasma_applet_org.kde.plasma.digitalclock.mo',
    )
  })

  it('keeps the file name whole and puts only the directory up for truncation', async () => {
    vi.mocked(apiClient.get).mockImplementation(dashboardWithBackups())
    const wrapper = await renderDashboard()

    wsHandlers['BackupLog']({
      hostname: 'web-server-01',
      agent_id: 5,
      repo_id: 3,
      schedule_id: 7,
      line: JSON.stringify({
        type: 'archive_progress',
        nfiles: 2,
        original_size: 2,
        path: 'mnt/pool/video/clip.mp4',
      }),
    })
    await flushPromises()

    const path = wrapper.find('.active-backup-progress-path')
    expect(path.attributes('title')).toBe('mnt/pool/video/clip.mp4')
    expect(path.find('.active-backup-progress-dir').text()).toBe('mnt/pool/video/')
    expect(path.find('.active-backup-progress-file').text()).toBe('clip.mp4')
  })

  // A hostname is unique only per domain: progress from another agent that
  // reports the same hostname into the same repo is not this backup's.
  it('ignores progress from another agent that shares the backup host name', async () => {
    vi.mocked(apiClient.get).mockImplementation(dashboardWithBackups())
    const wrapper = await renderDashboard()

    wsHandlers['BackupLog']({
      hostname: 'web-server-01',
      agent_id: 6,
      repo_id: 3,
      schedule_id: 7,
      line: JSON.stringify({ type: 'archive_progress', nfiles: 1, original_size: 1, path: 'a' }),
    })
    wsHandlers['BackupStopped']({
      hostname: 'web-server-01',
      agent_id: 6,
      target_name: 'server-daily',
      repo_id: 3,
      schedule_id: null,
    })
    await flushPromises()

    expect(wrapper.find('.active-backup-item').exists()).toBe(true)
    expect(wrapper.find('.active-backup-progress-pending').exists()).toBe(true)
  })

  // The same agent starting the same target again is the running backup;
  // another agent with the same hostname starting it is a second backup.
  it('adds a started backup only once per agent, even when hostnames match', async () => {
    vi.mocked(apiClient.get).mockImplementation(dashboardWithBackups())
    const wrapper = await renderDashboard()
    // Each start also refetches the overview; hold that refetch so the list
    // shows what the event itself did.
    vi.mocked(apiClient.get).mockImplementation((url: string) =>
      url === '/stats/dashboard-overview' ? new Promise(() => {}) : defaultApiHandler(url),
    )
    const started = (agentId: number): Record<string, unknown> => ({
      hostname: 'web-server-01',
      agent_id: agentId,
      target_name: 'server-daily',
      started_at: '2026-06-01T10:01:00Z',
    })

    wsHandlers['BackupStarted'](started(5))
    await flushPromises()
    expect(wrapper.findAll('.active-backup-item')).toHaveLength(1)

    wsHandlers['BackupStarted'](started(6))
    await flushPromises()
    expect(wrapper.findAll('.active-backup-item')).toHaveLength(2)
  })

  it('reserves the progress line with a waiting note until the first report arrives', async () => {
    vi.mocked(apiClient.get).mockImplementation(dashboardWithBackups())
    const wrapper = await renderDashboard()

    expect(wrapper.find('.active-backup-progress-pending').exists()).toBe(true)

    wsHandlers['BackupLog']({
      hostname: 'web-server-01',
      agent_id: 5,
      repo_id: 3,
      schedule_id: 7,
      line: JSON.stringify({ type: 'archive_progress', nfiles: 1, original_size: 1, path: 'a' }),
    })
    await flushPromises()

    expect(wrapper.find('.active-backup-progress-pending').exists()).toBe(false)
    expect(wrapper.find('.active-backup-progress').exists()).toBe(true)
  })

  function hookLine(line: string): string {
    return JSON.stringify({ type: 'hook_output', phase: 'pre_backup', stream: 'stdout', line })
  }

  function pushLog(line: string): void {
    wsHandlers['BackupLog']({
      hostname: 'web-server-01',
      agent_id: 5,
      repo_id: 3,
      schedule_id: 7,
      line,
    })
  }

  it('shows the newest script line until borg reports progress, and again after it', async () => {
    vi.mocked(apiClient.get).mockImplementation(dashboardWithBackups())
    const wrapper = await renderDashboard()
    const script = '.active-backup-progress-script'

    pushLog(hookLine('INFO:  73% (97.1 GiB of 133.0 GiB)'))
    pushLog(hookLine('INFO:  74% (98.4 GiB of 133.0 GiB)'))
    pushLog(hookLine(''))
    pushLog('borg says hi')
    await flushPromises()
    expect(wrapper.find(script).text()).toBe('INFO:  74% (98.4 GiB of 133.0 GiB)')
    expect(wrapper.find('.active-backup-progress-pending').exists()).toBe(false)

    pushLog(JSON.stringify({ type: 'archive_progress', nfiles: 1, original_size: 1, path: 'a' }))
    await flushPromises()
    expect(wrapper.find(script).exists()).toBe(false)
    expect(wrapper.find('.active-backup-progress-path').exists()).toBe(true)

    pushLog(hookLine('cleaning up'))
    await flushPromises()
    expect(wrapper.find(script).text()).toBe('cleaning up')
  })

  it('shows a running database dump until it ends, ahead of an older script line', async () => {
    vi.mocked(apiClient.get).mockImplementation(dashboardWithBackups())
    const wrapper = await renderDashboard()
    const line = (): string => wrapper.find('.active-backup-progress').text()
    const report = async (agentId: number, phase: string, bytes = 0): Promise<void> => {
      wsHandlers['DatabaseDump']({
        hostname: 'web-server-01',
        agent_id: agentId,
        schedule_id: 7,
        repo_id: 3,
        dump: {
          source: { runtime: 'docker', namespace: '', name: 'influxdb' },
          database: 'instance',
          phase,
          elapsed_secs: 2170,
          bytes,
        },
      })
      await flushPromises()
    }

    pushLog(hookLine('quiesced'))
    await report(6, 'preparing')
    expect(line()).toBe('Script outputquiesced')

    await report(5, 'preparing')
    expect(line()).toMatch(/^Dumpinginfluxdb \/ instance, preparing for 21\d\ds$/)

    // A refetch keeps the dump that is shown.
    wsHandlers['AgentConnected']({})
    await flushPromises()
    await report(5, 'sending', 4096)
    expect(line()).toMatch(/^Dumpinginfluxdb \/ instance, 4096B in 21\d\ds$/)

    await report(5, 'finished', 4096)
    expect(line()).toBe('Script outputquiesced')

    // The end of a dump can be missed while the page is disconnected.
    await report(5, 'preparing')
    wsHandlers['BackupStarted']({
      hostname: 'web-server-01',
      agent_id: 5,
      target_name: 'server-daily',
      started_at: '2026-06-01T10:01:00Z',
    })
    await flushPromises()
    expect(line()).toBe('Script outputquiesced')
  })

  it('shows what a script printed before the page was opened', async () => {
    vi.mocked(apiClient.get).mockImplementation(dashboardWithBackups())
    hookCache.push(
      { agentId: 5, repoId: 3, scheduleId: 7, lines: [parseHookOutput(hookLine('dumping'))!] },
      { agentId: 6, repoId: 3, scheduleId: 7, lines: [parseHookOutput(hookLine('other'))!] },
    )
    try {
      const wrapper = await renderDashboard()
      expect(wrapper.find('.active-backup-progress-script').text()).toBe('dumping')
    } finally {
      hookCache.length = 0
    }
  })

  it('catches up on script lines missed before a refetch, but not once borg runs', async () => {
    vi.mocked(apiClient.get).mockImplementation(dashboardWithBackups())
    const wrapper = await renderDashboard()
    const script = '.active-backup-progress-script'
    hookCache.push({
      agentId: 5,
      repoId: 3,
      scheduleId: 7,
      lines: [parseHookOutput(hookLine('dumping'))!],
    })
    try {
      wsHandlers['AgentConnected']({})
      await flushPromises()
      expect(wrapper.find(script).text()).toBe('dumping')

      pushLog(JSON.stringify({ type: 'archive_progress', nfiles: 1, original_size: 1, path: 'a' }))
      wsHandlers['AgentConnected']({})
      await flushPromises()
      expect(wrapper.find(script).exists()).toBe(false)
    } finally {
      hookCache.length = 0
    }
  })

  it('lists running backups oldest first whatever order the server returns them in', async () => {
    vi.mocked(apiClient.get).mockImplementation((url: string) => {
      if (url === '/stats/dashboard-overview') {
        return Promise.resolve(
          mockOverviewData([
            runningOperation({
              hostname: 'late-host',
              agent_id: 6,
              schedule_name: 'late',
              started_at: '2026-06-01T10:05:00Z',
            }),
            runningOperation({
              hostname: 'early-host',
              agent_id: 7,
              schedule_name: 'early',
              started_at: '2026-06-01T10:00:00Z',
            }),
          ]),
        )
      }
      return defaultApiHandler(url)
    })
    const wrapper = await renderDashboard()

    const names = wrapper.findAll('.active-backup-schedule').map((n) => n.text())
    expect(names).toEqual(['early', 'late'])
  })

  it('sweeps an indeterminate bar while no duration estimate exists', async () => {
    vi.mocked(apiClient.get).mockImplementation(dashboardWithBackups())
    const wrapper = await renderDashboard()

    const track = wrapper.find('.active-backup-track')
    expect(track.find('.progress-bar--indeterminate').exists()).toBe(true)
    expect(track.attributes('aria-valuenow')).toBeUndefined()
  })

  it('treats an average duration of zero as no estimate for the bar and the ETA alike', async () => {
    vi.mocked(apiClient.get).mockImplementation((url: string) => {
      if (url === '/stats/dashboard-overview') {
        return Promise.resolve(mockOverviewData([runningOperation()]))
      }
      if (url.startsWith('/stats/activity') && url.includes('schedule_id=7')) {
        return Promise.resolve({ data: [{ status: 'success', duration_secs: 0 }] })
      }
      return defaultApiHandler(url)
    })
    const wrapper = await renderDashboard()
    await flushPromises()

    expect(wrapper.find('.active-backup-track .progress-bar--indeterminate').exists()).toBe(true)
    expect(wrapper.text()).not.toMatch(/left/)
  })

  it('heads a row only with a schedule name, not by repeating the repository', async () => {
    vi.mocked(apiClient.get).mockImplementation((url: string) => {
      if (url === '/stats/dashboard-overview') {
        return Promise.resolve(mockOverviewData([runningOperation({ schedule_name: null })]))
      }
      return defaultApiHandler(url)
    })
    const wrapper = await renderDashboard()

    const item = wrapper.find('.active-backup-item')
    expect(item.find('.active-backup-schedule').exists()).toBe(false)
    expect(item.text().match(/server-daily/g)).toHaveLength(1)
    expect(item.find('.active-backup-track').attributes('aria-label')).toBe(
      'Backup server-daily on web-server-01',
    )
  })

  it('fills the bar with the share of the average run already elapsed, capped below full', async () => {
    vi.mocked(apiClient.get).mockImplementation((url: string) => {
      if (url === '/stats/dashboard-overview') {
        // Started long ago, so the run has overshot its 300s average.
        return Promise.resolve(mockOverviewData([runningOperation()]))
      }
      if (url.startsWith('/stats/activity') && url.includes('schedule_id=7')) {
        return Promise.resolve({ data: [{ status: 'success', duration_secs: 300 }] })
      }
      return defaultApiHandler(url)
    })
    const wrapper = await renderDashboard()
    await flushPromises()

    const track = wrapper.find('.active-backup-track')
    expect(track.find('.progress-bar--indeterminate').exists()).toBe(false)
    expect(track.attributes('aria-valuenow')).toBe('99')
    expect(track.find('.progress-bar').attributes('style')).toContain('width: 99%')
  })

  it('drops an active backup that was stopped instead of completing', async () => {
    vi.mocked(apiClient.get).mockImplementation(dashboardWithBackups())
    const wrapper = await renderDashboard()
    expect(wrapper.find('.active-backup-item').exists()).toBe(true)

    wsHandlers['BackupStopped']({
      hostname: 'web-server-01',
      agent_id: 5,
      target_name: 'server-daily',
      repo_id: 1,
      schedule_id: null,
    })
    await flushPromises()

    expect(wrapper.find('.active-backup-item').exists()).toBe(false)
  })

  it('ignores a BackupLog line for a repo with no matching active backup', async () => {
    vi.mocked(apiClient.get).mockImplementation(dashboardWithBackups())
    const wrapper = await renderDashboard()

    wsHandlers['BackupLog']({
      hostname: 'web-server-01',
      agent_id: 5,
      repo_id: 999,
      schedule_id: 7,
      line: JSON.stringify({
        type: 'archive_progress',
        nfiles: 1,
        original_size: 1,
        path: 'unrelated',
      }),
    })
    await flushPromises()

    expect(wrapper.find('.active-backup-progress').exists()).toBe(false)
  })

  it('shows the schedule name and links the host and repo to their detail pages', async () => {
    vi.mocked(apiClient.get).mockImplementation(dashboardWithBackups())
    const wrapper = await renderDashboard()

    expect(wrapper.text()).toContain('daily-web')
    expect(wrapper.text()).toMatch(/Running for/)

    const links = wrapper.findAllComponents({ name: 'RouterLinkStub' })
    const hostLink = links.find(
      (l) =>
        (l.props('to') as { name?: string; params?: { hostname?: string } }).name ===
        'agent-detail',
    )
    const repoLink = links.find(
      (l) => (l.props('to') as { name?: string; params?: { id?: string } }).name === 'repo-detail',
    )
    expect(hostLink?.props('to')).toEqual({
      name: 'agent-detail',
      params: { hostname: 'web-server-01' },
    })
    expect(repoLink?.props('to')).toEqual({ name: 'repo-detail', params: { id: '3' } })
  })
  // jscpd:ignore-end

  it('shows an estimated time remaining once historical duration data is available', async () => {
    vi.mocked(apiClient.get).mockImplementation((url: string) => {
      if (url === '/stats/dashboard-overview') {
        return Promise.resolve(
          mockOverviewData([runningOperation({ started_at: new Date().toISOString() })]),
        )
      }
      if (url.startsWith('/stats/activity') && url.includes('schedule_id=7')) {
        return Promise.resolve({
          data: [
            { status: 'success', duration_secs: 300 },
            { status: 'success', duration_secs: 300 },
          ],
        })
      }
      return defaultApiHandler(url)
    })

    const wrapper = await renderDashboard()
    await flushPromises()

    expect(wrapper.text()).toMatch(/left/)
  })

  // jscpd:ignore-start -- test boilerplate: repeated mock setup patterns
  it('does not show an estimated time when no historical duration data is available', async () => {
    vi.mocked(apiClient.get).mockImplementation(dashboardWithBackups())
    const wrapper = await renderDashboard()

    expect(wrapper.text()).toContain('Running for')
    expect(wrapper.text()).not.toMatch(/left/)
  })
  // jscpd:ignore-end

  it('cleans up the elapsed timer on unmount', async () => {
    const clearIntervalSpy = vi.spyOn(globalThis, 'clearInterval')

    vi.mocked(apiClient.get).mockImplementation(dashboardWithBackups())
    const wrapper = await renderDashboard()

    wrapper.unmount()
    expect(clearIntervalSpy).toHaveBeenCalled()
    clearIntervalSpy.mockRestore()
  })

  it('triggers the elapsed timer interval callback', async () => {
    const setIntervalSpy = vi.spyOn(globalThis, 'setInterval')

    vi.mocked(apiClient.get).mockImplementation(dashboardWithBackups())
    renderWithPlugins(DashboardView)
    await flushPromises()

    expect(setIntervalSpy).toHaveBeenCalled()
    setIntervalSpy.mockRestore()
  })

  it('handles fetchAvgDuration API error gracefully', async () => {
    vi.mocked(apiClient.get).mockImplementation((url: string) => {
      if (url === '/stats/dashboard-overview') {
        return Promise.resolve(mockOverviewData([runningOperation()]))
      }
      if (url.startsWith('/stats/activity') && url.includes('schedule_id=7')) {
        return Promise.reject(new Error('API error'))
      }
      return defaultApiHandler(url)
    })

    renderWithPlugins(DashboardView)
    // Should not throw - error is caught and logged
    await flushPromises()
    await flushPromises()
  })

  const twoSuccessfulRuns = [
    { status: 'success', duration_secs: 300 },
    { status: 'success', duration_secs: 300 },
  ]

  it('retries the average-duration fetch after a previous request failed', async () => {
    const getCallCount = mockActivityRetry((callCount) =>
      callCount === 1 ? Promise.reject(new Error('API error')) : Promise.resolve(twoSuccessfulRuns),
    )

    const wrapper = await renderDashboard()
    expect(wrapper.text()).not.toMatch(/left/)

    // AgentConnected re-runs fetchAll -> mergeActiveBackups -> fetchAvgDuration
    // for the same schedule/repo pair; a prior failure must not have
    // permanently disabled that retry.
    wsHandlers['AgentConnected']({})
    await flushPromises()

    expect(getCallCount()).toBeGreaterThan(1)
    expect(wrapper.text()).toMatch(/left/)
  })

  it('retries the average-duration fetch after a previous request had too little history', async () => {
    const getCallCount = mockActivityRetry((callCount) =>
      Promise.resolve(
        // First call: no successful/warned runs yet - not enough history for an estimate.
        callCount === 1 ? [{ status: 'failed', duration_secs: 300 }] : twoSuccessfulRuns,
      ),
    )

    const wrapper = await renderDashboard()
    expect(wrapper.text()).not.toMatch(/left/)

    wsHandlers['AgentConnected']({})
    await flushPromises()

    expect(getCallCount()).toBeGreaterThan(1)
    expect(wrapper.text()).toMatch(/left/)
  })

  it('does not refetch the average duration once a result for that pair is already cached', async () => {
    const getCallCount = mockActivityRetry(() => Promise.resolve(twoSuccessfulRuns))

    await renderDashboard()
    expect(getCallCount()).toBe(1)

    wsHandlers['AgentConnected']({})
    await flushPromises()

    expect(getCallCount()).toBe(1)
  })

  it('averages the first five successful/warned runs from a wider window, skipping interleaved failures', async () => {
    vi.mocked(apiClient.get).mockImplementation((url: string) => {
      if (url === '/stats/dashboard-overview') {
        return Promise.resolve(
          mockOverviewData([runningOperation({ started_at: new Date().toISOString() })]),
        )
      }
      if (url.startsWith('/stats/activity') && url.includes('schedule_id=7')) {
        // Fewer than 5 of the most recent runs are success/warning, but the
        // wider window (beyond the first 5 raw entries) contains enough.
        expect(url).toContain('limit=20')
        return Promise.resolve({
          data: [
            { status: 'failed', duration_secs: 9999 },
            { status: 'failed', duration_secs: 9999 },
            { status: 'failed', duration_secs: 9999 },
            { status: 'success', duration_secs: 300 },
            { status: 'success', duration_secs: 300 },
            { status: 'warning', duration_secs: 300 },
            { status: 'success', duration_secs: 300 },
            { status: 'success', duration_secs: 300 },
            // Would drag the average up if included - must be excluded once
            // 5 matching samples have already been taken.
            { status: 'success', duration_secs: 999_999 },
          ],
        })
      }
      return defaultApiHandler(url)
    })

    const wrapper = await renderDashboard()

    // Average of the first 5 matching entries (300 each) is 300s.
    expect(wrapper.text()).toMatch(/~300s left/)
  })

  it('fires the interval callback and stops the timer when backups complete', async () => {
    vi.useFakeTimers()
    const clearIntervalSpy = vi.spyOn(globalThis, 'clearInterval')

    vi.mocked(apiClient.get).mockImplementation(dashboardWithBackups())
    renderWithPlugins(DashboardView)
    await flushPromises()

    // Advance timer to trigger setInterval callback (covers line 110)
    vi.advanceTimersByTime(1000)

    // Trigger BackupCompleted to clear activeBackups (covers lines 116-117)
    wsHandlers['BackupCompleted']({
      hostname: 'web-server-01',
      agent_id: 5,
      target_name: 'server-daily',
    })
    await flushPromises()

    expect(clearIntervalSpy).toHaveBeenCalled()
    clearIntervalSpy.mockRestore()
    vi.useRealTimers()
  })
})

describe('DashboardView chart legends', () => {
  beforeEach(() => {
    vi.clearAllMocks()
  })

  afterEach(() => {
    vi.mocked(apiClient.get).mockImplementation(defaultApiHandler)
  })

  const STORAGE_BY_REPO = [
    {
      name: 'server-daily',
      compressed_size: 700,
      deduplicated_size: 600,
      percentage: 60,
    },
    {
      name: 'db-nightly',
      compressed_size: 300,
      deduplicated_size: 250,
      percentage: 40,
    },
  ]

  /** Circles in the storage donut, excluding the success ring's own two. */
  function donutCircles(wrapper: ReturnType<typeof renderWithPlugins>): DOMWrapper<Element>[] {
    return wrapper.findAll('.rings-row .panel')[1].findAll('circle')
  }

  function legendHandler(): (url: string) => Promise<{ data: unknown }> {
    return (url: string) => {
      if (url.startsWith('/stats/summary')) {
        return Promise.resolve({
          data: {
            total_hosts: 0,
            online_hosts: 0,
            total_repos: 2,
            total_size_bytes: 850,
            total_backups: 0,
            recent_failures: 0,
            total_storage_bytes: 850,
            storage_by_repo: STORAGE_BY_REPO,
          },
        })
      }
      if (url.startsWith('/stats/activity')) {
        return Promise.resolve({
          data: [
            { id: 1, hostname: 'a', target_name: 't', status: 'success', duration_secs: 1 },
            { id: 2, hostname: 'a', target_name: 't', status: 'warning', duration_secs: 1 },
            { id: 3, hostname: 'a', target_name: 't', status: 'failed', duration_secs: 1 },
          ],
        })
      }
      return defaultApiHandler(url)
    }
  }

  it('routes to the passed schedules filter from the success ring legend', async () => {
    vi.mocked(apiClient.get).mockImplementation(legendHandler())

    const wrapper = renderWithPlugins(DashboardView)
    await flushPromises()

    await wrapper.find('.legend-pass').trigger('click')
    await flushPromises()

    const route = wrapper.vm.$router.currentRoute.value
    expect(route.path).toBe('/schedules')
    expect(route.query.filter).toBe('success')
  })

  // A failed or warned run is read where its output is: the Activity log.
  it.each([
    ['legend-warn', 'warning'],
    ['legend-fail', 'failed'],
  ])(
    'routes to the %s runs in the Activity log from the success ring legend',
    async (cls, status) => {
      vi.mocked(apiClient.get).mockImplementation(legendHandler())

      const wrapper = renderWithPlugins(DashboardView)
      await flushPromises()

      await wrapper.find(`.${cls}`).trigger('click')
      await flushPromises()

      const route = wrapper.vm.$router.currentRoute.value
      expect(route.path).toBe('/activity')
      expect(route.query).toEqual({ category: 'backup', status })
    },
  )

  it('counts each run status once in the success ring legend', async () => {
    vi.mocked(apiClient.get).mockImplementation(legendHandler())

    const wrapper = renderWithPlugins(DashboardView)
    await flushPromises()

    expect(wrapper.find('.legend-pass').text()).toContain('Passed: 1')
    expect(wrapper.find('.legend-warn').text()).toContain('Warned: 1')
    expect(wrapper.find('.legend-fail').text()).toContain('Failed: 1')
  })

  it('toggles a storage segment out of the donut and back', async () => {
    vi.mocked(apiClient.get).mockImplementation(legendHandler())

    const wrapper = renderWithPlugins(DashboardView)
    await flushPromises()

    const items = wrapper.findAll('.chart-legend-item--toggle')
    expect(items).toHaveLength(2)
    // The donut is one track circle plus one arc per visible segment.
    expect(donutCircles(wrapper)).toHaveLength(3)

    await items[0].trigger('click')
    expect(wrapper.findAll('.chart-legend-item--toggle')[0].classes()).toContain(
      'chart-legend-item--off',
    )
    expect(donutCircles(wrapper)).toHaveLength(2)

    await wrapper.findAll('.chart-legend-item--toggle')[0].trigger('click')
    expect(wrapper.findAll('.chart-legend-item--toggle')[0].classes()).not.toContain(
      'chart-legend-item--off',
    )
    expect(donutCircles(wrapper)).toHaveLength(3)
  })

  it('empties the donut when every segment is hidden', async () => {
    vi.mocked(apiClient.get).mockImplementation(legendHandler())

    const wrapper = renderWithPlugins(DashboardView)
    await flushPromises()

    for (const name of STORAGE_BY_REPO.map((entry) => entry.name)) {
      const item = wrapper
        .findAll('.chart-legend-item--toggle')
        .find((candidate) => candidate.text().includes(name))
      await item?.trigger('click')
    }

    // The track circle remains; no donut arcs are drawn.
    expect(donutCircles(wrapper)).toHaveLength(1)
  })
})
