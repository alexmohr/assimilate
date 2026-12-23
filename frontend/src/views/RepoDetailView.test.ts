// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { describe, it, expect, vi, beforeEach } from 'vitest'
import { flushPromises } from '@vue/test-utils'
import { ref } from 'vue'

const mockBrowserArchives = ref<
  Array<{
    name: string
    start: string
    hostname: string
    comment: string
    original_size: number
    deduplicated_size: number
    matched: boolean | null
    agent_hostname: string | null
  }>
>([])
const mockSortedArchives = ref<typeof mockBrowserArchives.value>([])

vi.mock('../composables/useTimezone', () => ({
  getConfiguredTimezone: (): string | undefined => undefined,
}))

import { renderWithPlugins } from '../test-utils'
import RepoDetailView from './RepoDetailView.vue'
import RepoOverviewCard from '../components/RepoOverviewCard.vue'

vi.mock('../api/client', () => ({
  apiClient: {
    get: vi.fn(),
    post: vi.fn(),
    put: vi.fn(),
    delete: vi.fn(),
  },
}))

vi.mock('../composables/useEscapeKey', () => ({
  useEscapeKey: vi.fn(),
}))

vi.mock('../composables/useClipboard', () => ({
  useClipboard: () => ({ copied: ref(false), copy: vi.fn() }),
}))

// Captured WebSocket message handlers - populated during component setup().
const wsHandlers: Record<string, (payload: unknown) => void> = {}

vi.mock('../composables/useWebSocket', () => ({
  useWebSocket: () => ({
    status: ref('connected'),
    // Chained, not overwritten: the view subscribes to some types more than
    // once (its own state, plus the shared archive-deletion subscription), and
    // the real `useWebSocket` keeps a set of listeners per type.
    onMessage: (type: string, cb: (p: unknown) => void) => {
      const previous = wsHandlers[type]
      wsHandlers[type] = previous
        ? (payload: unknown): void => {
            previous(payload)
            cb(payload)
          }
        : cb
    },
  }),
}))

const mockDeleteArchiveByName = vi.fn()
const mockLoadArchives = vi.fn()
// ArchiveExplorer deletes through the standalone helper rather than through a
// browser instance it would otherwise have to spin up just for one request.
const mockRequestArchiveDelete = vi.fn()

vi.mock('../composables/useArchiveBrowser', () => ({
  requestArchiveDelete: (repoId: number, name: string) => mockRequestArchiveDelete(repoId, name),
  useArchiveBrowser: () => ({
    archives: mockBrowserArchives,
    sortedArchives: mockSortedArchives,
    archivesLoading: ref(false),
    archivesError: ref(null),
    selectedArchive: ref(null),
    currentPath: ref('/'),
    contents: ref([]),
    contentsLoading: ref(false),
    contentsError: ref(null),
    indexing: ref(false),
    breadcrumbs: ref([]),
    dirs: ref([]),
    files: ref([]),
    loadArchives: mockLoadArchives,
    selectArchive: vi.fn(),
    loadContents: vi.fn(),
    navigateTo: vi.fn(),
    browserEntries: ref([]),
    entryName: vi.fn((e: { path: string }) => e.path.split('/').pop() ?? ''),
    downloadEntry: vi.fn(),
    deleteArchive: vi.fn(),
    deleteArchiveByName: mockDeleteArchiveByName,
    stopPolling: vi.fn(),
  }),
}))

vi.mock('../components/QuotaPanel.vue', () => ({
  default: {
    name: 'QuotaPanel',
    template: '<div data-testid="quota-panel">QuotaPanel stub</div>',
    props: ['repoId', 'isAdmin'],
  },
}))

import { apiClient } from '../api/client'
import RepoArchivesTab from '../components/RepoArchivesTab.vue'
import RepoDangerZone from '../components/RepoDangerZone.vue'

interface RepoWithStats {
  id: number
  name: string
  repo_path: string
  ssh_user: string
  ssh_host: string
  ssh_port: number
  ssh_host_key: string | null
  compression: string
  encryption: string
  enabled: boolean
  archive_count: number
  last_backup_at: string | null
  total_original_size: number
  total_compressed_size: number
  total_deduplicated_size: number
  agent_count: number
  current_op?: {
    kind: string
    actor: string
    started_at: string
    queued?: number
  } | null
  last_op_kind?: string | null
  last_op_by?: string | null
  last_op_at?: string | null
}

const mockRepo: RepoWithStats = {
  id: 1,
  name: 'server-daily',
  repo_path: '/backup/repos/server-daily',
  ssh_user: 'borg',
  ssh_host: 'backup.example.com',
  ssh_port: 22,
  ssh_host_key: 'ssh-ed25519 AAAAOLD',
  repo_host: { id: 4, intermittent: false },
  compression: 'lz4',
  encryption: 'repokey-blake2',
  enabled: true,
  archive_count: 30,
  last_backup_at: new Date(Date.now() - 3_600_000).toISOString(),
  total_original_size: 10_737_418_240,
  total_compressed_size: 5_368_709_120,
  total_deduplicated_size: 2_684_354_560,
  agent_count: 2,
}

const refreshedHostKey = 'ssh-ed25519 AAAANEW'

const mockRepoSchedule = {
  id: 5,
  agent_id: 10,
  repo_id: 1,
  target_hostnames: ['web-server-01'],
  schedule_type: 'backup',
  cron_expression: '0 2 * * *',
  enabled: true,
  canary_enabled: false,
  last_run_at: '2026-05-30T02:00:00Z',
  next_run_at: '2026-05-31T02:00:00Z',
  exclude_patterns: [],
  ignore_global_excludes: false,
  keep_hourly: 24,
  keep_daily: 7,
  keep_weekly: 4,
  keep_monthly: 6,
  keep_yearly: 1,
  compact_enabled: true,
  pre_backup_commands: [],
  post_backup_commands: [],
  hook_timeout_seconds: 60,
}

let repoState: RepoWithStats

function setupApiSuccess(
  repo: RepoWithStats = mockRepo,
  scanHostKey = refreshedHostKey,
  schedules: unknown[] = [mockRepoSchedule],
  health: unknown[] = [],
): void {
  repoState = { ...repo }
  vi.mocked(apiClient.get).mockImplementation((url: string) => {
    if (url === `/repos/${repo.id}`) return Promise.resolve({ data: repoState })
    if (url === `/repos/${repo.id}/schedules`) return Promise.resolve({ data: schedules })
    if (url === '/stats/health') return Promise.resolve({ data: health })
    if (String(url).startsWith('/tags')) return Promise.resolve({ data: [] })
    if (String(url).endsWith('/tags')) return Promise.resolve({ data: [] })
    return Promise.resolve({ data: [] })
  })
  vi.mocked(apiClient.post).mockImplementation((url: string) => {
    if (url === `/repo-hosts/${repo.repo_host.id}/ssh-host-key/scan`) {
      return Promise.resolve({ data: { ssh_host_key: scanHostKey } })
    }
    return Promise.resolve({ data: {} })
  })
}

/**
 * Opens the Settings tab on a section. The five stacked cards that used to sit
 * on Overview live behind a sub-nav there now, the same shape agents and
 * schedules use.
 */
async function openSettings(
  wrapper: ReturnType<typeof renderWithPlugins>,
  section: string,
): Promise<void> {
  await wrapper.vm.$router.replace({ query: { tab: 'settings', section } })
  await flushPromises()
}

/** The tab strip button carrying this label. */
function tabButton(
  wrapper: ReturnType<typeof renderWithPlugins>,
  label: string,
): ReturnType<ReturnType<typeof renderWithPlugins>['find']> {
  const btn = wrapper.findAll('[role="tab"]').find((b) => b.text() === label)
  if (!btn) throw new Error(`no tab labelled ${label}`)
  return btn
}

async function renderRepoDetail(
  overrides: { id?: string; role?: string } = {},
): Promise<ReturnType<typeof renderWithPlugins>> {
  const wrapper = renderWithPlugins(RepoDetailView, {
    props: { id: overrides.id ?? '1' },
    storeState: { auth: { user: { role: overrides.role ?? 'admin' } } },
  })
  await flushPromises()
  return wrapper
}

const archiveA = {
  name: 'web-server-01-backup-2026-06-04T02:00:00',
  start: '2026-06-04T02:00:00',
  hostname: 'web-server-01',
  comment: '',
  original_size: 1_000,
  deduplicated_size: 500,
  matched: true,
  agent_hostname: 'web-server-01',
}
const archiveB = {
  name: 'db-server-01-backup-2026-06-04T03:00:00',
  start: '2026-06-04T03:00:00',
  hostname: 'db-server-01',
  comment: '',
  original_size: 2_000,
  deduplicated_size: 1_000,
  matched: true,
  agent_hostname: 'db-server-01',
}

function setupArchivesAB(): void {
  mockBrowserArchives.value = [archiveA, archiveB]
  mockSortedArchives.value = [archiveA, archiveB]
  setupApiSuccess()
}

describe('RepoDetailView', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    // Handlers chain, so a previous test's unmounted view would keep firing.
    for (const type of Object.keys(wsHandlers)) delete wsHandlers[type]
    mockBrowserArchives.value = []
    mockSortedArchives.value = []
    mockRequestArchiveDelete.mockResolvedValue(undefined)
    mockLoadArchives.mockResolvedValue(undefined)
  })

  it('renders repo name in breadcrumb and info grid', async () => {
    setupApiSuccess()
    const wrapper = await renderRepoDetail()

    expect(wrapper.text()).toContain('server-daily')
  })

  it('displays compression and encryption values', async () => {
    setupApiSuccess()
    const wrapper = await renderRepoDetail()
    await openSettings(wrapper, 'repository')

    const text = wrapper.text()
    expect(text).toContain('lz4')
    expect(text).toContain('repokey-blake2')
  })

  it('shows the repository host and SSH user in the info grid', async () => {
    setupApiSuccess()
    const wrapper = await renderRepoDetail()
    await openSettings(wrapper, 'repository')

    expect(wrapper.text()).toContain('backup.example.com:22')
    expect(wrapper.find('a[href="/repo-hosts/4"]').exists()).toBe(true)
  })

  // The key is pinned on the host now: a mismatch is flagged here, and
  // reviewed and accepted on the host for every repository on it.
  it('points at the host when the host key mismatches', async () => {
    setupApiSuccess()
    const wrapper = await renderRepoDetail()
    await openSettings(wrapper, 'repository')

    expect(wrapper.text()).toContain('different SSH host key')
    expect(wrapper.find('a[href="/repo-hosts/4?section=connection"]').exists()).toBe(true)
  })

  it('says nothing about the key when it matches', async () => {
    setupApiSuccess({ ...mockRepo, ssh_host_key: refreshedHostKey }, refreshedHostKey)
    const wrapper = await renderRepoDetail()
    await openSettings(wrapper, 'repository')

    expect(wrapper.text()).not.toContain('different SSH host key')
  })

  it('shows repo path in info grid', async () => {
    setupApiSuccess()
    const wrapper = await renderRepoDetail()

    expect(wrapper.text()).toContain('/backup/repos/server-daily')
  })

  it('shows the compacting-repository label for an in-progress compact op', async () => {
    setupApiSuccess({
      ...mockRepo,
      current_op: {
        kind: 'compact_repo',
        actor: 'admin',
        started_at: new Date().toISOString(),
        queued: 0,
      },
    })
    const wrapper = await renderRepoDetail()
    await openSettings(wrapper, 'repository')

    expect(wrapper.text()).toContain('Current operation')
    expect(wrapper.text()).toContain('Compacting repository (started by admin)')
  })

  it('shows "Compact repository" as the last-operation label once a compact has run', async () => {
    setupApiSuccess({
      ...mockRepo,
      last_op_kind: 'compact_repo',
      last_op_by: 'admin',
      last_op_at: new Date().toISOString(),
    })
    const wrapper = await renderRepoDetail()
    await openSettings(wrapper, 'repository')

    expect(wrapper.text()).toContain('Compact repository')
    expect(wrapper.text()).toContain('by admin')
  })

  it('opens on tiles carrying the archive count and the agents behind it', async () => {
    setupApiSuccess()
    const wrapper = await renderRepoDetail()

    const text = wrapper.find('.tiles').text()
    expect(text).toContain('30')
    expect(text).toContain('Archives')
    expect(text).toContain('2')
    expect(text).toContain('agents')
  })

  it('renders QuotaPanel component', async () => {
    setupApiSuccess()
    const wrapper = await renderRepoDetail()
    await openSettings(wrapper, 'quota')

    expect(wrapper.find('[data-testid="quota-panel"]').exists()).toBe(true)
  })

  it('shows Enabled status badge when repo is enabled', async () => {
    setupApiSuccess()
    const wrapper = await renderRepoDetail()

    expect(wrapper.text()).toContain('Enabled')
  })

  it('shows a sync schedule it has no words for as written', async () => {
    setupApiSuccess({ ...mockRepo, sync_schedule: '0 0,12 * * *' })
    const wrapper = await renderRepoDetail()
    const values = wrapper.findAll('.stat-value--lg').map((value) => value.text())
    expect(values).toContain('0 0,12 * * *')
  })

  it('shows Disabled status badge when repo is disabled', async () => {
    setupApiSuccess({ ...mockRepo, enabled: false })
    const wrapper = await renderRepoDetail()

    expect(wrapper.text()).toContain('Disabled')
  })

  it('shows Overview and Archives tabs', async () => {
    setupApiSuccess()
    const wrapper = await renderRepoDetail()

    const text = wrapper.text()
    expect(text).toContain('Overview')
    expect(text).toContain('Archives')
  })

  it('shows archives tab content when Archives tab is clicked', async () => {
    setupApiSuccess()
    const wrapper = await renderRepoDetail()

    const archivesTab = wrapper.findAll('.tab').find((b) => b.text() === 'Archives')
    expect(archivesTab).toBeDefined()
    await archivesTab!.trigger('click')
    await flushPromises()

    expect(wrapper.find('.empty-state').text()).toContain('No archives')
  })

  it('runs a schedule now from the Schedules tab', async () => {
    setupApiSuccess()
    const wrapper = await renderRepoDetail()

    const schedulesTab = wrapper.findAll('.tab').find((b) => b.text() === 'Schedules')
    expect(schedulesTab).toBeDefined()
    await schedulesTab!.trigger('click')
    await flushPromises()

    // The schedule row's play button, named for the schedule it runs.
    const runBtn = wrapper.find('.sched-run')
    expect(runBtn.exists()).toBe(true)
    expect(runBtn.attributes('title')).toBe('Run now')
    await runBtn.trigger('click')
    await flushPromises()

    // Toast container is teleported so verify via the apiClient call and the
    // loading state clearing, matching this file's other toast-triggering
    // tests (e.g. 'shows error toast when sync request fails').
    expect(vi.mocked(apiClient.post)).toHaveBeenCalledWith(
      `/schedules/${mockRepoSchedule.id}/run`,
      {},
    )
    expect(wrapper.find('.sched-run').attributes('disabled')).toBeUndefined()
    // Running does not open the schedule.
    expect(wrapper.vm.$router.currentRoute.value.path).not.toContain('/schedules/')
  })

  it('shows an error toast when running a schedule now fails', async () => {
    setupApiSuccess()
    vi.mocked(apiClient.post).mockRejectedValue(new Error('Connection refused'))

    const wrapper = await renderRepoDetail()

    const schedulesTab = wrapper.findAll('.tab').find((b) => b.text() === 'Schedules')
    await schedulesTab!.trigger('click')
    await flushPromises()

    const runBtn = wrapper.find('.sched-run')
    expect(runBtn.exists()).toBe(true)
    await runBtn.trigger('click')
    await flushPromises()

    expect(vi.mocked(apiClient.post)).toHaveBeenCalledWith(
      `/schedules/${mockRepoSchedule.id}/run`,
      {},
    )
    // Loading state clears even on failure -- the button is usable again.
    expect(wrapper.find('.sched-run').attributes('disabled')).toBeUndefined()
  })

  it('says Disabled and greys the dot for a disabled schedule', async () => {
    setupApiSuccess(mockRepo, refreshedHostKey, [{ ...mockRepoSchedule, enabled: false }])
    const wrapper = await renderRepoDetail()

    const schedulesTab = wrapper.findAll('.tab').find((b) => b.text() === 'Schedules')
    await schedulesTab!.trigger('click')
    await flushPromises()

    const row = wrapper.find(`[data-schedule-id="${mockRepoSchedule.id}"]`)
    expect(row.find('.sched-next').text()).toBe('Disabled')
    expect(row.find('.sched-dot').classes()).toContain('sched-dot--idle')
    expect(row.find('.sched-run').attributes('disabled')).toBeDefined()
  })

  it("shows a Failed outcome that navigates to the schedule's filtered activity log", async () => {
    setupApiSuccess(
      mockRepo,
      refreshedHostKey,
      [mockRepoSchedule],
      [
        {
          schedule_id: mockRepoSchedule.id,
          hostname: 'web-server-01',
          target_name: 'server-daily',
          last_status: 'failed',
          last_backup_at: '2026-05-30T02:00:00Z',
          is_overdue: false,
          last_error_message: 'Repository lock could not be acquired',
          cron_expression: '0 2 * * *',
          schedule_enabled: true,
        },
      ],
    )
    const wrapper = await renderRepoDetail()

    const schedulesTab = wrapper.findAll('.tab').find((b) => b.text() === 'Schedules')
    await schedulesTab!.trigger('click')
    await flushPromises()

    const failed = wrapper.find('.sched-error.sched-error--failed')
    expect(failed.exists()).toBe(true)
    expect(failed.attributes('title')).toBe('Repository lock could not be acquired')
    expect(wrapper.find('.sched-dot').classes()).toContain('sched-dot--danger')
    await failed.trigger('click')
    await flushPromises()

    expect(wrapper.vm.$router.currentRoute.value.path).toBe('/activity')
    expect(wrapper.vm.$router.currentRoute.value.query).toMatchObject({
      category: 'backup',
      schedule_id: String(mockRepoSchedule.id),
      status: 'failed',
    })
  })

  /** Opens the archive list's menu, which holds the grouping and the sort. */
  async function openListMenu(
    wrapper: Awaited<ReturnType<typeof renderRepoDetail>>,
  ): Promise<void> {
    const toggle = wrapper.find('button[aria-label="List options"]')
    expect(toggle.exists()).toBe(true)
    await toggle.trigger('click')
    await flushPromises()
  }

  /** Picks one grouping or sort from the archive list's menu. */
  async function chooseListOption(
    wrapper: Awaited<ReturnType<typeof renderRepoDetail>>,
    label: string,
  ): Promise<void> {
    await openListMenu(wrapper)
    const option = wrapper.findAll('[role="menuitemradio"]').find((b) => b.text().trim() === label)
    expect(option).toBeDefined()
    await option!.trigger('click')
    await flushPromises()
  }

  async function openArchivesTab(
    wrapper: Awaited<ReturnType<typeof renderRepoDetail>>,
  ): Promise<void> {
    const archivesTab = wrapper.findAll('.tab').find((b) => b.text() === 'Archives')
    expect(archivesTab).toBeDefined()
    await archivesTab!.trigger('click')
    await flushPromises()
  }

  /** The list rows, one per archive. */
  function archiveRows(
    wrapper: Awaited<ReturnType<typeof renderRepoDetail>>,
  ): ReturnType<Awaited<ReturnType<typeof renderRepoDetail>>['findAll']> {
    return wrapper.findAll('[data-testid="archive-row"]')
  }

  function archiveRow(
    wrapper: Awaited<ReturnType<typeof renderRepoDetail>>,
    name: string,
  ): ReturnType<Awaited<ReturnType<typeof renderRepoDetail>>['find']> {
    return wrapper.find(`[data-testid="archive-row"][aria-label="Open archive ${name}"]`)
  }

  /** Opens an archive from the list into the card beside it. */
  async function openArchive(
    wrapper: Awaited<ReturnType<typeof renderRepoDetail>>,
    name: string,
  ): Promise<void> {
    const row = archiveRow(wrapper, name)
    expect(row.exists()).toBe(true)
    await row.trigger('click')
    await flushPromises()
  }

  /** The open archive's menu entry that deletes it, however it is labelled right now. */
  async function deleteMenuItem(
    wrapper: Awaited<ReturnType<typeof renderRepoDetail>>,
  ): Promise<ReturnType<Awaited<ReturnType<typeof renderRepoDetail>>['find']>> {
    const toggle = wrapper.find('button[aria-label="Archive actions"]')
    expect(toggle.exists()).toBe(true)
    if (toggle.attributes('aria-expanded') !== 'true') {
      await toggle.trigger('click')
      await flushPromises()
    }
    const item = wrapper
      .findAll('.overflow-menu-item')
      .find((i) => i.text().trim().startsWith('Delet'))
    expect(item).toBeDefined()
    return item!
  }

  /** Opens `name` and asks to delete it from its card's menu. */
  async function requestDelete(
    wrapper: Awaited<ReturnType<typeof renderRepoDetail>>,
    name: string,
  ): Promise<void> {
    await openArchive(wrapper, name)
    const item = await deleteMenuItem(wrapper)
    expect(item.text().trim()).toBe('Delete archive...')
    await item.trigger('click')
    await flushPromises()
  }

  it('offers the groupings and sorts in the archive list menu', async () => {
    // Two hosts: host grouping is only offered when there is more than one.
    mockBrowserArchives.value = ['web-server-01', 'db-server-01'].map((hostname) => ({
      name: `${hostname}-2026-06-08T01:00:00`,
      start: '2026-06-08T01:00:00',
      hostname,
      comment: '',
      original_size: 1_000,
      deduplicated_size: 500,
      matched: true,
      agent_hostname: hostname,
    }))
    mockSortedArchives.value = [...mockBrowserArchives.value]
    setupApiSuccess()

    const wrapper = await renderRepoDetail()
    await openArchivesTab(wrapper)
    await openListMenu(wrapper)

    const options = wrapper.findAll('[role="menuitemradio"]').map((b) => b.text().trim())
    expect(options).toEqual([
      'By day',
      'By host',
      'Flat list',
      'Date newest first',
      'Date oldest first',
      'Size largest first',
      'Size smallest first',
      'Dedup largest first',
      'Dedup smallest first',
    ])
    // A repository several hosts write into starts grouped by host, newest first.
    const checked = wrapper
      .findAll('[role="menuitemradio"]')
      .filter((b) => b.attributes('aria-checked') === 'true')
      .map((b) => b.text().trim())
    expect(checked).toEqual(['By host', 'Date newest first'])
  })

  it('collapses host groups by default and expands on click', async () => {
    // Past three hosts the list is something to navigate rather than read, so
    // the groups start closed; below that they start open.
    mockBrowserArchives.value = Array.from({ length: 4 }, (_, i) => ({
      name: `host-${i}-2026-06-08T01:00:00`,
      start: '2026-06-08T01:00:00',
      hostname: `host-${i}`,
      comment: '',
      original_size: 1_000,
      deduplicated_size: 500,
      matched: true,
      agent_hostname: `host-${i}`,
    }))
    mockSortedArchives.value = [...mockBrowserArchives.value]
    setupApiSuccess()

    const wrapper = await renderRepoDetail()
    await openArchivesTab(wrapper)

    const groupHeader = wrapper.find('.group-header')
    expect(groupHeader.exists()).toBe(true)
    expect(wrapper.findAll('.group-header')).toHaveLength(4)
    expect(groupHeader.classes()).toContain('collapsed')
    expect(wrapper.find('.group-toggle').attributes('aria-expanded')).toBe('false')
    expect(archiveRows(wrapper)).toHaveLength(0)

    // The header itself is no longer the button - it holds a link to the agent,
    // so the toggle is a separate control inside it.
    await wrapper.find('.group-toggle').trigger('click')
    await flushPromises()

    expect(wrapper.find('.group-header').classes()).not.toContain('collapsed')
    expect(wrapper.find('.group-toggle').attributes('aria-expanded')).toBe('true')
    expect(archiveRows(wrapper)).toHaveLength(1)
    expect(archiveRows(wrapper)[0]!.attributes('aria-label')).toBe(
      'Open archive host-0-2026-06-08T01:00:00',
    )

    await wrapper.find('.group-toggle').trigger('click')
    await flushPromises()

    expect(wrapper.find('.group-header').classes()).toContain('collapsed')
    expect(archiveRows(wrapper)).toHaveLength(0)
  })

  describe('archive list interactions', () => {
    beforeEach(setupArchivesAB)

    it('toggles between grouped and flat archive list views', async () => {
      const wrapper = await renderRepoDetail()
      await openArchivesTab(wrapper)

      expect(wrapper.findAll('.group-header')).toHaveLength(2)
      expect(archiveRows(wrapper)).toHaveLength(2)

      await chooseListOption(wrapper, 'Flat list')

      expect(wrapper.find('.group-header').exists()).toBe(false)
      expect(wrapper.text()).toContain('All archives')
      expect(archiveRows(wrapper)).toHaveLength(2)
    })

    it('filters the archive list by typing in the search box', async () => {
      const wrapper = await renderRepoDetail()
      await openArchivesTab(wrapper)
      await chooseListOption(wrapper, 'Flat list')

      const filterInput = wrapper.find('input[aria-label="Search archives"]')
      await filterInput.setValue('db-server')
      await flushPromises()

      const rows = archiveRows(wrapper)
      expect(rows.length).toBe(1)
      expect(rows[0]!.text()).toContain('db-server-01')
      expect(wrapper.find('.archives-count').text()).toBe('1 of 2')
    })

    it('sorts the archive list from the list menu', async () => {
      const wrapper = await renderRepoDetail()
      await openArchivesTab(wrapper)
      await chooseListOption(wrapper, 'Flat list')

      // Newest first by default: B started an hour after A.
      expect(archiveRows(wrapper).map((r) => r.attributes('aria-label'))).toEqual([
        `Open archive ${archiveB.name}`,
        `Open archive ${archiveA.name}`,
      ])

      await chooseListOption(wrapper, 'Size smallest first')

      const rows = archiveRows(wrapper)
      expect(rows[0]!.text()).toContain('web-server-01-backup')
      expect(rows[1]!.text()).toContain('db-server-01-backup')
    })

    it('opens an archive from a grouped row and asks to delete it from its menu', async () => {
      const wrapper = await renderRepoDetail()
      await openArchivesTab(wrapper)

      // Two hosts is under the collapse threshold, so both groups render open.
      await requestDelete(wrapper, archiveA.name)

      expect(wrapper.find('.archive-head-name').text()).toBe(archiveA.name)
      expect(archiveRow(wrapper, archiveA.name).attributes('aria-current')).toBe('true')

      // BaseModal teleports to document.body, outside the mounted wrapper's tree.
      expect(document.body.querySelector('.archive-delete-message')?.textContent).toContain(
        archiveA.name,
      )
      expect(mockRequestArchiveDelete).not.toHaveBeenCalled()

      // Unmount so the still-open dialog's teleported content doesn't leak
      // into document.body for the next test in this file.
      wrapper.unmount()
    })

    it('opens and deletes an archive from the flat list, clearing the selection', async () => {
      const wrapper = await renderRepoDetail()
      await openArchivesTab(wrapper)
      await chooseListOption(wrapper, 'Flat list')

      expect(wrapper.text()).toContain('Pick an archive')

      await requestDelete(wrapper, archiveA.name)
      expect(wrapper.find('.archive-head-name').text()).toBe(archiveA.name)

      // BaseModal teleports to document.body, outside the mounted wrapper's tree.
      const confirmBtn = Array.from(document.body.querySelectorAll('button')).find(
        (b) => b.textContent === 'Delete archive',
      )
      expect(confirmBtn).toBeDefined()
      confirmBtn!.click()
      await flushPromises()

      expect(mockRequestArchiveDelete).toHaveBeenCalledWith(1, archiveA.name)
      expect(wrapper.find('.archive-head-name').exists()).toBe(false)
      expect(wrapper.text()).toContain('Pick an archive')
    })
  })

  it('shows danger zone for admin users', async () => {
    setupApiSuccess()
    const wrapper = await renderRepoDetail()
    await openSettings(wrapper, 'danger')

    expect(wrapper.text()).toContain('Delete repository')
  })

  // The danger zone renames and resets the repository, which changes the
  // header and the stat cards above it - so its `changed` has to refetch,
  // not just close the dialog.
  it('refreshes the repository when the danger zone reports a change', async () => {
    setupApiSuccess()
    const wrapper = await renderRepoDetail()
    const repoFetches = (): number =>
      vi.mocked(apiClient.get).mock.calls.filter((c) => String(c[0]) === '/repos/1').length
    const before = repoFetches()

    await openSettings(wrapper, 'danger')
    wrapper.findComponent(RepoDangerZone).vm.$emit('changed')
    await flushPromises()

    expect(repoFetches()).toBe(before + 1)
  })

  // The danger zone has no banner of its own; it hands failures up so they
  // land in the page-level error slot next to the repository it names.
  it('surfaces a danger-zone failure on the page', async () => {
    setupApiSuccess()
    const wrapper = await renderRepoDetail()
    await openSettings(wrapper, 'danger')

    wrapper.findComponent(RepoDangerZone).vm.$emit('error', 'repository is locked')
    await flushPromises()

    expect(wrapper.text()).toContain('repository is locked')
  })

  it('hides danger zone for non-admin users', async () => {
    setupApiSuccess()
    const wrapper = await renderRepoDetail({ role: 'viewer' })
    // The section is absent from the rail rather than disabled, so asking for
    // it by URL lands on the one section a viewer does have.
    await openSettings(wrapper, 'danger')

    expect(wrapper.findComponent(RepoDangerZone).exists()).toBe(false)
  })

  it('shows error message when repo load fails', async () => {
    vi.mocked(apiClient.get).mockRejectedValue(new Error('Not found'))
    const wrapper = await renderRepoDetail({ id: '99' })

    expect(wrapper.text()).toContain('Not found')
  })

  /**
   * Clicks "Sync now", then checks the button is back to its idle label and
   * the sync endpoint was called - the same outcome on success and failure.
   */
  async function syncAndExpectIdle(): Promise<void> {
    const wrapper = await renderRepoDetail()

    const syncBtn = wrapper.findAll('button').find((b) => b.text() === 'Sync now')
    expect(syncBtn).toBeDefined()
    await syncBtn!.trigger('click')
    await flushPromises()

    expect(wrapper.findAll('button').find((b) => b.text() === 'Sync now')).toBeDefined()
    expect(wrapper.findAll('button').find((b) => b.text() === 'Syncing...')).toBeUndefined()
    expect(vi.mocked(apiClient.post)).toHaveBeenCalledWith('/repos/1/sync?build_index=true')
  }

  it('calls sync endpoint and clears loading after 202 response', async () => {
    setupApiSuccess()
    vi.mocked(apiClient.post).mockResolvedValue({ status: 202, data: {} })

    // After 202 response loading clears -- button returns to normal label
    await syncAndExpectIdle()
  })

  it('shows error toast when sync request fails', async () => {
    setupApiSuccess()
    vi.mocked(apiClient.post).mockRejectedValue(new Error('Connection refused'))

    // Loading clears even on failure. The error toast is teleported out of
    // the wrapper, so the request itself is what the helper checks.
    await syncAndExpectIdle()
  })

  it('reloads data when id prop changes', async () => {
    const repo2 = { ...mockRepo, id: 2, name: 'db-hourly' }
    vi.mocked(apiClient.get).mockImplementation((url: string) => {
      if (url === '/repos/1') return Promise.resolve({ data: mockRepo })
      if (url === '/repos/2') return Promise.resolve({ data: repo2 })
      return Promise.resolve({ data: [] })
    })

    const wrapper = await renderRepoDetail()
    expect(wrapper.text()).toContain('server-daily')

    await wrapper.setProps({ id: '2' })
    await flushPromises()

    expect(wrapper.text()).toContain('db-hourly')
    expect(vi.mocked(apiClient.get)).toHaveBeenCalledWith('/repos/2')
  })

  describe('stale responses', () => {
    /** Answers `/repos/:id` from `respond`, everything else with an empty list. */
    function routeRepoGets(respond: (id: string) => Promise<unknown>): void {
      vi.mocked(apiClient.get).mockImplementation((url: string) => {
        const match = /^\/repos\/(\d+)$/.exec(url)
        if (match) return respond(match[1]) as never
        return Promise.resolve({ data: [] }) as never
      })
    }

    function deferred(): { promise: Promise<unknown>; resolve: (v: unknown) => void } {
      let resolve!: (v: unknown) => void
      const promise = new Promise<unknown>((res) => {
        resolve = res
      })
      return { promise, resolve }
    }

    it('keeps the newest repository when an earlier load lands last', async () => {
      const repo2 = { ...mockRepo, id: 2, name: 'db-hourly' }
      const repo3 = { ...mockRepo, id: 3, name: 'media-weekly' }
      const slow = deferred()
      routeRepoGets((id) => {
        if (id === '1') return Promise.resolve({ data: mockRepo })
        if (id === '2') return slow.promise
        return Promise.resolve({ data: repo3 })
      })

      const wrapper = await renderRepoDetail()
      await wrapper.setProps({ id: '2' })
      await wrapper.setProps({ id: '3' })
      await flushPromises()
      expect(wrapper.find('.crumb-current').text()).toBe('media-weekly')

      slow.resolve({ data: repo2 })
      await flushPromises()

      expect(wrapper.find('.crumb-current').text()).toBe('media-weekly')
      expect(wrapper.text()).not.toContain('db-hourly')
    })

    it('keeps the spinner up until the newest load lands', async () => {
      const repo2 = { ...mockRepo, id: 2, name: 'db-hourly' }
      const first = deferred()
      const second = deferred()
      routeRepoGets((id) => (id === '1' ? first.promise : second.promise))

      const view = await renderRepoDetail()
      await view.setProps({ id: '2' })
      first.resolve({ data: mockRepo })
      await flushPromises()

      // The first load settling must not hide the spinner the second still needs.
      expect(view.findComponent({ name: 'BaseSpinner' }).exists()).toBe(true)
      expect(view.text()).not.toContain('server-daily')

      second.resolve({ data: repo2 })
      await flushPromises()
      expect(view.find('.crumb-current').text()).toBe('db-hourly')
    })

    it('drops a background refresh for the repository the user just left', async () => {
      const repo2 = { ...mockRepo, id: 2, name: 'db-hourly' }
      let repo1Calls = 0
      const refresh = deferred()
      routeRepoGets((id) => {
        if (id === '1') {
          repo1Calls++
          return repo1Calls === 1 ? Promise.resolve({ data: mockRepo }) : refresh.promise
        }
        return Promise.resolve({ data: repo2 })
      })

      const wrapper = await renderRepoDetail()
      wsHandlers.DataChanged({})
      await wrapper.setProps({ id: '2' })
      await flushPromises()
      expect(wrapper.find('.crumb-current').text()).toBe('db-hourly')

      refresh.resolve({ data: mockRepo })
      await flushPromises()

      expect(wrapper.find('.crumb-current').text()).toBe('db-hourly')
    })

    it('keeps live import progress that arrived while a refresh was in flight', async () => {
      const importing = {
        ...mockRepo,
        importing: true,
        import_progress: 10,
        import_total: 100,
        import_status_message: 'Importing archive 10 of 100',
      }
      let calls = 0
      const refresh = deferred()
      routeRepoGets(() => {
        calls++
        return calls === 1 ? Promise.resolve({ data: { ...importing } }) : refresh.promise
      })

      const wrapper = await renderRepoDetail()
      wsHandlers.DataChanged({})
      wsHandlers.ImportProgress({
        repo_id: 1,
        progress: 40,
        total: 100,
        message: 'Importing archive 40 of 100',
      })
      await flushPromises()

      // The refetch was issued before progress 40 was persisted.
      refresh.resolve({ data: { ...importing, name: 'server-daily-renamed' } })
      await flushPromises()

      const shown = wrapper.findComponent({ name: 'RepoHeader' }).props('repo') as Record<
        string,
        unknown
      >
      expect(shown.name).toBe('server-daily-renamed')
      expect(shown.import_progress).toBe(40)
      expect(shown.import_status_message).toBe('Importing archive 40 of 100')
    })

    it('takes the fetched import state when no progress arrived meanwhile', async () => {
      const importing = {
        ...mockRepo,
        importing: true,
        import_progress: 10,
        import_total: 100,
        import_status_message: 'Importing archive 10 of 100',
      }
      let calls = 0
      routeRepoGets(() => {
        calls++
        return Promise.resolve({
          data:
            calls === 1
              ? { ...importing }
              : { ...importing, importing: false, import_status_message: null },
        })
      })

      const wrapper = await renderRepoDetail()
      wsHandlers.DataChanged({})
      await flushPromises()

      const shown = wrapper.findComponent({ name: 'RepoHeader' }).props('repo') as Record<
        string,
        unknown
      >
      expect(shown.importing).toBe(false)
      expect(shown.import_status_message).toBeNull()
    })
  })

  describe('archive filter via ?archive= query parameter', () => {
    beforeEach(setupArchivesAB)

    it('AC-U1: archive filter computed returns null when no ?archive= query is present', async () => {
      const wrapper = await renderRepoDetail()

      expect(wrapper.find('.archive-filter-banner').exists()).toBe(false)

      const archivesTab = wrapper.findAll('.tab').find((b) => b.text() === 'Archives')
      await archivesTab!.trigger('click')
      await flushPromises()

      expect(archiveRows(wrapper).length).toBe(2)
    })

    it('AC-U2: archive filter computed returns the archive name when ?archive=<name> is present', async () => {
      const wrapper = await renderRepoDetail()

      await wrapper.vm.$router.replace({ query: { archive: archiveA.name } })
      await flushPromises()

      expect(wrapper.vm.archiveFilterName).toBe(archiveA.name)
    })

    it('AC-U3: archive browser and filters are hidden, showing only the filter banner', async () => {
      const wrapper = await renderRepoDetail()

      // Navigate to archives tab with the archive filter
      await wrapper.vm.$router.replace({
        query: { tab: 'archives', archive: archiveA.name },
      })
      await flushPromises()

      expect(archiveRows(wrapper).length).toBe(0)
      expect(wrapper.find('.archive-controls').exists()).toBe(false)
      expect(wrapper.find('.archive-filter-banner').text()).toContain(
        `Showing only ${archiveA.name}`,
      )
    })

    it('AC-U4: clicking "Show all archives" clears the filter', async () => {
      const wrapper = await renderRepoDetail()

      // Navigate to archives tab with the archive filter
      await wrapper.vm.$router.replace({
        query: { tab: 'archives', archive: archiveA.name },
      })
      await flushPromises()

      expect(wrapper.find('.archive-filter-banner').exists()).toBe(true)

      const showAllBtn = wrapper.findAll('button').find((b) => b.text() === 'Show all archives')
      await showAllBtn!.trigger('click')
      await flushPromises()

      expect(wrapper.find('.archive-filter-banner').exists()).toBe(false)
      expect(archiveRows(wrapper).length).toBe(2)
    })

    it('AC-U5: archive filter with non-existent name shows only the filter banner', async () => {
      const wrapper = await renderRepoDetail()

      await wrapper.vm.$router.replace({
        query: { tab: 'archives', archive: 'nonexistent-archive' },
      })
      await flushPromises()

      expect(archiveRows(wrapper).length).toBe(0)
      expect(wrapper.find('.archive-controls').exists()).toBe(false)
      expect(wrapper.find('.archive-filter-banner').exists()).toBe(true)
      expect(wrapper.find('.archive-filter-banner').text()).toContain(
        'Showing only nonexistent-archive',
      )
    })

    it('AC-U6: offers no sort or grouping while an archive filter hides the browser', async () => {
      const wrapper = await renderRepoDetail()

      await wrapper.vm.$router.replace({
        query: { tab: 'archives', archive: archiveA.name },
      })
      await flushPromises()

      // The list menu, which holds the sort, is not there to change it.
      expect(wrapper.find('button[aria-label="List options"]').exists()).toBe(false)
      expect(archiveRows(wrapper).length).toBe(0)
      expect(wrapper.find('.archive-filter-banner').exists()).toBe(true)
    })

    it('AC-U8: opens the filtered archive in the card beside the banner', async () => {
      const wrapper = await renderRepoDetail()

      await wrapper.vm.$router.replace({
        query: { tab: 'archives', archive: archiveA.name },
      })
      await flushPromises()

      expect(wrapper.find('.archive-head-name').text()).toBe(archiveA.name)
    })

    it('AC-U7: clear archive filter via function call', async () => {
      const wrapper = await renderRepoDetail()

      await wrapper.vm.$router.replace({ query: { archive: archiveA.name } })
      await flushPromises()

      expect(wrapper.vm.archiveFilterName).toBe(archiveA.name)

      wrapper.vm.clearArchiveFilter()
      await flushPromises()

      expect(wrapper.vm.archiveFilterName).toBeNull()
    })
  })

  describe('archive deletion in-progress state', () => {
    const deletingArchive = {
      name: 'web-server-01-backup-2026-06-04T02:00:00',
      start: '2026-06-04T02:00:00',
      hostname: 'web-server-01',
      comment: '',
      original_size: 1_000,
      deduplicated_size: 500,
      matched: true,
      agent_hostname: 'web-server-01',
    }

    beforeEach(() => {
      mockBrowserArchives.value = [deletingArchive]
      mockSortedArchives.value = [deletingArchive]
      setupApiSuccess()
    })

    // BaseModal renders its footer via <Teleport to="body">, which lands
    // outside the wrapper's element tree, so it can't be reached with
    // wrapper.find(); go through the real DOM instead, matching this file's
    // existing document.body-based assertions for teleported content.
    async function clickModalConfirm(): Promise<void> {
      const confirmBtn = document.body.querySelector<HTMLButtonElement>(
        '.modal-dialog button.btn-danger',
      )
      expect(confirmBtn).not.toBeNull()
      expect(confirmBtn!.textContent).toBe('Delete archive')
      confirmBtn!.click()
      await flushPromises()
    }

    /** Opens the archive, asks to delete it from its menu and confirms. */
    async function deleteAndConfirm(
      wrapper: Awaited<ReturnType<typeof renderRepoDetail>>,
      name: string = deletingArchive.name,
    ): Promise<void> {
      await requestDelete(wrapper, name)
      await clickModalConfirm()
    }

    /** Whether the list row says its archive is being deleted. */
    function markedDeleting(
      wrapper: Awaited<ReturnType<typeof renderRepoDetail>>,
      name: string = deletingArchive.name,
    ): boolean {
      const row = archiveRow(wrapper, name)
      expect(row.exists()).toBe(true)
      return row.find('.archive-row-deleting').exists()
    }

    it('disables the delete action and blocks re-triggering once a delete is confirmed', async () => {
      const wrapper = await renderRepoDetail()
      await openArchivesTab(wrapper)

      await deleteAndConfirm(wrapper)

      expect(mockRequestArchiveDelete).toHaveBeenCalledWith(1, deletingArchive.name)
      // The modal closed and the row reflects the in-flight delete.
      expect(document.body.querySelector('.archive-delete-message')).toBeNull()
      expect(markedDeleting(wrapper)).toBe(true)

      // Opening the archive again shows the delete in flight and its menu
      // entry disabled.
      await openArchive(wrapper, deletingArchive.name)
      expect(wrapper.find('.archive-head-deleting').exists()).toBe(true)
      const item = await deleteMenuItem(wrapper)
      expect(item.text().trim()).toBe('Deleting...')
      expect(item.attributes('title')).toBe('Deletion in progress')
      expect(item.attributes('disabled')).toBeDefined()

      // Re-requesting deletion for the same archive while it's still pending
      // must not reopen the confirmation modal (the actual guard being tested).
      const archivesTab = wrapper.findComponent(RepoArchivesTab).vm
      archivesTab.requestArchiveDeletion(deletingArchive)
      await flushPromises()
      expect(archivesTab.archivePendingDeletion).toBeNull()
    })

    it('marks the row as deleting immediately, before the delete request resolves', async () => {
      // On a fast demo repo, the DELETE's own DataChanged notification can
      // reach the WebSocket handler - and prune the archive from the list -
      // before this request's promise would otherwise resolve. The
      // in-progress state must be set synchronously on confirm, not after
      // awaiting deleteArchiveByName, or that race means it's never observed.
      let resolveDelete: (() => void) | undefined
      mockRequestArchiveDelete.mockImplementation(
        () =>
          new Promise((resolve) => {
            resolveDelete = () => resolve(true)
          }),
      )

      const wrapper = await renderRepoDetail()
      await openArchivesTab(wrapper)

      await deleteAndConfirm(wrapper)

      expect(markedDeleting(wrapper)).toBe(true)
      expect(wrapper.find('.archive-head-deleting').exists()).toBe(true)

      resolveDelete?.()
      await flushPromises()
    })

    it('rolls back the in-progress marker when the delete request itself fails', async () => {
      mockRequestArchiveDelete.mockRejectedValue(new Error('Connection refused'))

      const wrapper = await renderRepoDetail()
      await openArchivesTab(wrapper)

      await deleteAndConfirm(wrapper)

      // The failed request must not leave the archive stuck as deleting
      // forever - the optimistic "deleting" marker set before the request
      // went out has to be rolled back once it's clear the delete never
      // happened.
      expect(markedDeleting(wrapper)).toBe(false)
      expect(wrapper.find('.archive-head-deleting').exists()).toBe(false)
      const item = await deleteMenuItem(wrapper)
      expect(item.text().trim()).toBe('Delete archive...')
      expect(item.attributes('disabled')).toBeUndefined()

      // A failed delete leaves the confirmation modal open (its own,
      // pre-existing behavior, unchanged here) - its teleported content
      // otherwise lingers in document.body and breaks other tests' modal
      // lookups, so tear it down explicitly.
      wrapper.unmount()
    })

    it('clears the in-progress state once the archive disappears from a DataChanged refresh', async () => {
      mockBrowserArchives.value = [deletingArchive, archiveB]
      mockSortedArchives.value = [deletingArchive, archiveB]
      const wrapper = await renderRepoDetail()
      await openArchivesTab(wrapper)

      await deleteAndConfirm(wrapper)

      expect(markedDeleting(wrapper)).toBe(true)

      // Simulate the server finishing the borg delete: the archive is gone
      // from the reloaded list, then a DataChanged event notifies the UI.
      mockBrowserArchives.value = [archiveB]
      mockSortedArchives.value = [archiveB]
      wsHandlers.DataChanged({})
      await flushPromises()

      expect(archiveRow(wrapper, deletingArchive.name).exists()).toBe(false)
      expect(wrapper.find('.archive-row-deleting').exists()).toBe(false)
      expect(wrapper.findComponent(RepoArchivesTab).vm.archivePendingDeletion).toBeNull()
    })

    it('removes the row and clears its in-progress state directly on ArchiveDeleted, without a DataChanged refresh', async () => {
      const wrapper = await renderRepoDetail()
      await openArchivesTab(wrapper)

      await deleteAndConfirm(wrapper)

      expect(markedDeleting(wrapper)).toBe(true)

      // Row selection isn't disabled while a delete is in flight - re-open
      // the still-listed (locally not-yet-pruned) archive to reproduce a
      // user re-opening its file browser mid-delete. ArchiveDeleted must
      // clear that too, not just the one confirmArchiveDeletion's own
      // success path already handles when nothing was re-selected since.
      await openArchive(wrapper, deletingArchive.name)
      expect(wrapper.find('.archive-head-name').text()).toBe(deletingArchive.name)

      // No further loadArchives call and no DataChanged - ArchiveDeleted
      // alone must be enough to drop the row. sortedArchives is mocked as
      // an independent ref here (a real computed in production, derived
      // from archives), so check the underlying archives list this handler
      // actually mutates rather than rendered text.
      const callsBefore = mockLoadArchives.mock.calls.length
      wsHandlers.ArchiveDeleted({ repo_id: mockRepo.id, archive_name: deletingArchive.name })
      await flushPromises()

      expect(mockLoadArchives.mock.calls.length).toBe(callsBefore)
      expect(mockBrowserArchives.value.some((a) => a.name === deletingArchive.name)).toBe(false)
      expect(markedDeleting(wrapper)).toBe(false)
      expect(wrapper.find('.archive-head-name').exists()).toBe(false)
      expect(wrapper.text()).toContain('Pick an archive')
    })

    it('ignores ArchiveDeleted events for a different repository', async () => {
      const wrapper = await renderRepoDetail()
      await openArchivesTab(wrapper)

      await deleteAndConfirm(wrapper)

      expect(markedDeleting(wrapper)).toBe(true)

      wsHandlers.ArchiveDeleted({ repo_id: mockRepo.id + 1, archive_name: deletingArchive.name })
      await flushPromises()

      expect(mockBrowserArchives.value.some((a) => a.name === deletingArchive.name)).toBe(true)
      expect(markedDeleting(wrapper)).toBe(true)
    })

    it('clears stale in-progress state once RepoOpChanged reports the repo is no longer deleting', async () => {
      const wrapper = await renderRepoDetail()
      await openArchivesTab(wrapper)

      await deleteAndConfirm(wrapper)

      expect(markedDeleting(wrapper)).toBe(true)

      // The archive is still in the list (e.g. the borg delete itself
      // failed), but the repo's delete queue has fully drained - the stale
      // "deleting" marker must not stick around forever.
      wsHandlers.RepoOpChanged({ repo_id: mockRepo.id, op: null })
      await flushPromises()

      expect(markedDeleting(wrapper)).toBe(false)
      await openArchive(wrapper, deletingArchive.name)
      const item = await deleteMenuItem(wrapper)
      expect(item.text().trim()).toBe('Delete archive...')
      expect(item.attributes('disabled')).toBeUndefined()
    })

    it('refetches before clearing on RepoOpChanged, not racing a DataChanged refresh already in flight', async () => {
      let resolveLoadArchives: () => void = () => {}
      mockLoadArchives.mockReturnValue(
        new Promise<void>((resolve) => {
          resolveLoadArchives = resolve
        }),
      )

      const wrapper = await renderRepoDetail()
      await openArchivesTab(wrapper)

      await deleteAndConfirm(wrapper)

      expect(markedDeleting(wrapper)).toBe(true)

      // RepoOpChanged reports the queue idle while its own refetch is still
      // outstanding - the marker must survive until that refetch resolves,
      // not clear immediately against whatever the list held before it.
      wsHandlers.RepoOpChanged({ repo_id: mockRepo.id, op: null })
      await flushPromises()

      expect(markedDeleting(wrapper)).toBe(true)

      resolveLoadArchives()
      await flushPromises()

      expect(markedDeleting(wrapper)).toBe(false)
    })

    it('does not sweep a different archive whose delete starts while the RepoOpChanged refetch is in flight', async () => {
      const otherArchive = {
        ...deletingArchive,
        name: 'web-server-01-backup-2026-06-05T02:00:00',
      }
      mockBrowserArchives.value = [deletingArchive, otherArchive]
      mockSortedArchives.value = [deletingArchive, otherArchive]

      let resolveLoadArchives: () => void = () => {}
      mockLoadArchives.mockReturnValue(
        new Promise<void>((resolve) => {
          resolveLoadArchives = resolve
        }),
      )

      const wrapper = await renderRepoDetail()
      await openArchivesTab(wrapper)

      await deleteAndConfirm(wrapper, deletingArchive.name)

      expect(markedDeleting(wrapper, deletingArchive.name)).toBe(true)

      // The queue drains for deletingArchive's completed delete - the
      // handler snapshots it as the name to sweep and starts its own
      // (silent) refetch.
      wsHandlers.RepoOpChanged({ repo_id: mockRepo.id, op: null })
      await flushPromises()

      // While that refetch is still outstanding, the user starts deleting a
      // wholly unrelated archive. This must be marked immediately and must
      // not be touched by the sweep once it resolves below.
      const archivesTab = wrapper.findComponent(RepoArchivesTab).vm
      archivesTab.requestArchiveDeletion(otherArchive)
      await archivesTab.confirmArchiveDeletion()
      await flushPromises()

      expect(markedDeleting(wrapper, otherArchive.name)).toBe(true)

      resolveLoadArchives()
      await flushPromises()

      // Only the snapshotted (already-resolved) delete is swept...
      expect(markedDeleting(wrapper, deletingArchive.name)).toBe(false)
      // ...the unrelated, still-in-flight delete must survive the sweep.
      expect(markedDeleting(wrapper, otherArchive.name)).toBe(true)
    })

    it('keeps the in-progress state while the automatic post-delete compact is running', async () => {
      const wrapper = await renderRepoDetail()
      await openArchivesTab(wrapper)

      await deleteAndConfirm(wrapper)

      expect(markedDeleting(wrapper)).toBe(true)

      // The delete itself finished (the tracked op moved on to the compact
      // that automatically follows it) but the archive hasn't disappeared
      // from the list yet - the row must stay marked through the compact,
      // not just through the delete.
      wsHandlers.RepoOpChanged({
        repo_id: mockRepo.id,
        op: { kind: 'compact_repo', actor: 'admin', started_at: new Date().toISOString() },
      })
      await flushPromises()

      expect(markedDeleting(wrapper)).toBe(true)
    })

    it('shows the in-progress state immediately on confirm, before the delete request resolves', async () => {
      let resolveDelete: ((value: boolean) => void) | undefined
      mockRequestArchiveDelete.mockImplementation(
        () =>
          new Promise<boolean>((resolve) => {
            resolveDelete = resolve
          }),
      )

      const wrapper = await renderRepoDetail()
      await openArchivesTab(wrapper)

      await deleteAndConfirm(wrapper)

      // The archive must flip to "in flight" the moment the user confirms,
      // not once the (still in-flight) delete request comes back - on its row
      // and in its still-open card, whose delete entry is disabled.
      expect(markedDeleting(wrapper)).toBe(true)
      expect(archiveRow(wrapper, deletingArchive.name).classes()).toContain('browser-row--dim')
      const item = await deleteMenuItem(wrapper)
      expect(item.attributes('disabled')).toBeDefined()

      resolveDelete?.(true)
      await flushPromises()
    })

    it('rolls back the in-progress state when the delete request fails', async () => {
      mockRequestArchiveDelete.mockRejectedValueOnce(new Error('boom'))

      const wrapper = await renderRepoDetail()
      await openArchivesTab(wrapper)

      await deleteAndConfirm(wrapper)

      // The delete never actually got queued, so the optimistic "in flight"
      // marker must not stick around and leave the archive undeletable.
      expect(markedDeleting(wrapper)).toBe(false)
      const item = await deleteMenuItem(wrapper)
      expect(item.attributes('disabled')).toBeUndefined()

      // A failed delete leaves the confirmation modal open (its own,
      // pre-existing behavior, unchanged here) - its teleported content
      // otherwise lingers in document.body and breaks other tests' modal
      // lookups, so tear it down explicitly.
      wrapper.unmount()
    })
  })

  describe('Break Lock', () => {
    async function openBreakLockDialog(
      wrapper: Awaited<ReturnType<typeof renderRepoDetail>>,
    ): Promise<void> {
      await openSettings(wrapper, 'danger')
      const breakLockBtn = wrapper.findAll('button').find((b) => b.text() === 'Break lock')
      expect(breakLockBtn).toBeDefined()
      await breakLockBtn!.trigger('click')
      await flushPromises()
    }

    async function clickBreakLockConfirm(): Promise<void> {
      const confirmBtn = document.body.querySelector<HTMLButtonElement>(
        '.modal-dialog button.btn-danger',
      )
      expect(confirmBtn).not.toBeNull()
      expect(confirmBtn!.textContent).toBe('Yes, break lock')
      confirmBtn!.click()
      await flushPromises()
    }

    it('shows borg_output alongside the confirmation message, not just the static message', async () => {
      setupApiSuccess()
      vi.mocked(apiClient.post).mockImplementation((url: string) => {
        if (url === '/repos/1/break-lock') {
          return Promise.resolve({
            data: {
              message: "lock broken on repository 'server-daily'",
              borg_output: 'cleared stale local cache lock at /cache/borg/abc123',
            },
          })
        }
        return Promise.resolve({ data: {} })
      })

      const wrapper = await renderRepoDetail()
      await openBreakLockDialog(wrapper)
      await clickBreakLockConfirm()

      const result = document.body.querySelector('.break-lock-success')
      expect(result).not.toBeNull()
      expect(result!.textContent).toContain("lock broken on repository 'server-daily'")
      expect(result!.textContent).toContain('cleared stale local cache lock at /cache/borg/abc123')

      // The dialog stays open after a successful break-lock so the admin can
      // read the result - its teleported content would otherwise leak into
      // document.body and break the next test's lookup, so tear it down.
      wrapper.unmount()
    })

    it('falls back to the plain message when there is no borg output to show', async () => {
      setupApiSuccess()
      vi.mocked(apiClient.post).mockImplementation((url: string) => {
        if (url === '/repos/1/break-lock') {
          return Promise.resolve({
            data: { message: "lock broken on repository 'server-daily'", borg_output: '' },
          })
        }
        return Promise.resolve({ data: {} })
      })

      const wrapper = await renderRepoDetail()
      await openBreakLockDialog(wrapper)
      await clickBreakLockConfirm()

      const result = document.body.querySelector('.break-lock-success')
      expect(result).not.toBeNull()
      expect(result!.textContent).toBe("lock broken on repository 'server-daily'")

      // Same as the test above: the dialog stays open, so its teleported
      // content would otherwise leak into document.body for whatever test
      // runs next.
      wrapper.unmount()
    })
  })
  describe('tab and section navigation', () => {
    // The Overview summarises the schedules and hands off to the tab that
    // owns them, rather than repeating the whole list twice on one page.
    it('jumps to the Schedules tab from the Overview summary', async () => {
      const wrapper = await renderRepoDetail()

      const viewAll = wrapper.findAll('button').find((b) => b.text() === 'View all')
      expect(viewAll).toBeDefined()

      await viewAll!.trigger('click')
      await flushPromises()

      expect(tabButton(wrapper, 'Schedules').attributes('aria-selected')).toBe('true')
    })

    // ?section= is what makes a settings pane linkable and survives a reload,
    // so choosing a pane has to write it back rather than only read it.
    it('records the chosen settings section in the query', async () => {
      const wrapper = await renderRepoDetail()
      await openSettings(wrapper, 'repository')

      const quota = wrapper.findAll('.accordion-head').find((b) => b.text() === 'Storage quota')
      expect(quota).toBeDefined()
      expect(quota!.attributes('aria-expanded')).toBe('false')

      await quota!.trigger('click')
      await flushPromises()

      expect(quota!.attributes('aria-expanded')).toBe('true')
      expect(wrapper.find('[data-testid="quota-panel"]').exists()).toBe(true)
      expect(wrapper.vm.$route.query.section).toBe('quota')
      // The tab it belongs to is kept, so the link round-trips.
      expect(wrapper.vm.$route.query.tab).toBe('settings')
    })

    // Editing a repository's own fields changes the numbers the header and the
    // Overview tiles show, so a save has to pull the record again rather than
    // leave the page describing the pre-edit state.
    it('refetches the repository when its settings card saves', async () => {
      const wrapper = await renderRepoDetail()
      await openSettings(wrapper, 'repository')

      const before = vi
        .mocked(apiClient.get)
        .mock.calls.filter((c) => String(c[0]) === '/repos/1').length

      wrapper.findComponent(RepoOverviewCard).vm.$emit('saved')
      await flushPromises()

      const after = vi
        .mocked(apiClient.get)
        .mock.calls.filter((c) => String(c[0]) === '/repos/1').length
      expect(after).toBeGreaterThan(before)
    })

    it('falls back to the repository pane for an unknown section', async () => {
      const wrapper = await renderRepoDetail()
      await openSettings(wrapper, 'not-a-section')

      const open = wrapper
        .findAll('.accordion-head')
        .filter((h) => h.attributes('aria-expanded') === 'true')
      expect(open.map((h) => h.text())).toEqual(['Repository'])
    })
  })
})
