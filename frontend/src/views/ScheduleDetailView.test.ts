// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises } from '@vue/test-utils'
import { nextTick } from 'vue'

vi.mock('../api/client', () => ({
  apiClient: {
    get: vi.fn(),
    post: vi.fn(),
    put: vi.fn(),
    delete: vi.fn(),
  },
}))

vi.mock('../components/CronBuilder.vue', () => ({
  default: {
    props: ['modelValue'],
    emits: ['update:modelValue'],
    template:
      '<input class="cron-builder-stub" :value="modelValue" @input="$emit(\'update:modelValue\', $event.target.value)" />',
  },
}))

vi.mock('../components/ToggleSwitch.vue', () => ({
  default: {
    // `label` is carried through so a test can pick one toggle out of a
    // section that has several - the Targets section has one per repository
    // as well as the per-agent-paths switch.
    props: ['modelValue', 'label'],
    emits: ['update:modelValue'],
    template:
      '<input type="checkbox" class="toggle-switch-stub" :data-label="label" :checked="modelValue" @change="$emit(\'update:modelValue\', $event.target.checked)" />',
  },
}))

vi.mock('../components/BaseSpinner.vue', () => ({
  default: { template: '<div class="base-spinner" />' },
}))

// The open archive's file tree; deleting the archive lives in its menu, so the
// stub carries that one action for an admin.
vi.mock('../components/ArchiveFileBrowser.vue', () => ({
  default: {
    props: ['repoId', 'archive', 'isAdmin', 'deleting'],
    emits: ['delete-archive'],
    template:
      '<div class="archive-file-browser-stub"><button v-if="isAdmin" type="button" class="stub-delete-archive" :disabled="deleting" @click="$emit(\'delete-archive\')">Delete archive...</button></div>',
  },
}))

vi.mock('../utils/cron', () => ({
  cronToHuman: (expr: string): string => `human(${expr})`,
}))

vi.mock('../composables/useTimezone', () => ({
  getConfiguredTimezone: (): string | undefined => undefined,
}))

vi.mock('../utils/logger', () => ({
  logger: { error: vi.fn(), warn: vi.fn(), info: vi.fn() },
}))

// Captured WebSocket message handlers - populated during component setup().
// Accessing wsHandlers here is safe because onMessage is only CALLED during
// component setup(), which happens inside test functions after module evaluation.
// The real useWebSocket keeps a Set of callbacks per message type - the
// component registers more than one handler for 'DataChanged' (its own
// schedule refresh plus useArchiveDeletionEvents'), so this composes rather
// than overwrites, to match that fan-out instead of only ever running the
// last handler registered for a given type. The global beforeEach below
// clears it between every test, so composed handlers never carry over from
// an earlier test's (by-then-unmounted) component instance.
const wsHandlers: Record<string, (payload: unknown) => void> = {}

beforeEach(() => {
  for (const key of Object.keys(wsHandlers)) {
    delete wsHandlers[key]
  }
})

vi.mock('../composables/useWebSocket', () => ({
  useWebSocket: () => ({
    onMessage: (type: string, cb: (p: unknown) => void) => {
      const previous = wsHandlers[type]
      wsHandlers[type] = (payload) => {
        previous?.(payload)
        cb(payload)
      }
    },
  }),
}))

import { apiClient } from '../api/client'
import { dismissModal, openModals, renderWithPlugins } from '../test-utils'
import { dependencyHost } from '../test-utils/dependencyFixtures'
import { hookCommand } from '../utils/hookCommands'
import ScheduleDetailView from './ScheduleDetailView.vue'
import { logger } from '../utils/logger'
import { useToast } from '../composables/useToast'

const mockApiClient = apiClient as {
  get: ReturnType<typeof vi.fn>
  post: ReturnType<typeof vi.fn>
  put: ReturnType<typeof vi.fn>
  delete: ReturnType<typeof vi.fn>
}

const mockSchedule = {
  id: 1,
  agent_id: 10,
  repo_id: 20,
  schedule_type: 'backup',
  cron_expression: '0 2 * * *',
  enabled: true,
  canary_enabled: false,
  last_run_at: '2026-05-30T02:00:00Z',
  next_run_at: '2026-05-31T02:00:00Z',
  exclude_patterns: ['*.cache', 'node_modules'],
  ignore_global_excludes: false,
  keep_hourly: 24,
  keep_daily: 7,
  keep_weekly: 4,
  keep_monthly: 6,
  keep_yearly: 1,
  compact_enabled: true,
  pre_backup_commands: [hookCommand('docker exec mydb pg_dump -U postgres mydb > /tmp/dump.sql')],
  post_backup_commands: [],
  hook_timeout_seconds: 60,
  missed_backup_threshold: 3,
  files_mode: 'host',
  run_host_commands: true,
}

const mockCheckSchedule = {
  ...mockSchedule,
  id: 2,
  schedule_type: 'check',
  cron_expression: '0 * * * *',
  keep_daily: 0,
  keep_weekly: 0,
  keep_monthly: 0,
  keep_yearly: 0,
  pre_backup_commands: [],
  post_backup_commands: [],
}

const mockVerifySchedule = {
  ...mockSchedule,
  id: 3,
  schedule_type: 'verify',
}

/** What the Settings › Sources preview reads from each host's own files. */
const HOST_FILES = {
  default_backup_paths: ['/etc'],
  default_pre_backup_commands: [],
  default_post_backup_commands: [],
}

const mockAgents = [
  { id: 10, hostname: 'web-server-01', display_name: 'Web Server', ...HOST_FILES },
  { id: 11, hostname: 'db-server-01', display_name: null, ...HOST_FILES },
]

const mockRepos = [
  { id: 20, name: 'server-daily', repo_path: '/repo/daily' },
  { id: 21, name: 'database-hourly', repo_path: '/repo/db' },
]

function setupEditMode(schedule = mockSchedule): void {
  mockApiClient.get.mockImplementation((url: string) => {
    if (url === `/schedules/${schedule.id}`) return Promise.resolve({ data: schedule })
    if (url === `/schedules/${schedule.id}/repos`)
      return Promise.resolve({
        data: [{ repo_id: schedule.repo_id, execution_order: 0, required: true }],
      })
    if (url === `/schedules/${schedule.id}/targets`)
      return Promise.resolve({ data: [{ agent_id: schedule.agent_id, execution_order: 0 }] })
    if (url === `/schedules/${schedule.id}/sources`)
      return Promise.resolve({ data: { backup_sources: ['/data'], backup_sources_per_agent: [] } })
    if (url === '/agents') return Promise.resolve({ data: mockAgents })
    if (url === '/repos') return Promise.resolve({ data: mockRepos })
    if (String(url).endsWith('/reports'))
      return Promise.resolve({ data: { reports: [], total: 0 } })
    if (String(url).endsWith('/catch-up'))
      return Promise.resolve({ data: { hosts: [], repository_hosts: [] } })
    return Promise.resolve({ data: [] })
  })
}

async function createEditWrapper(): Promise<ReturnType<typeof renderWithPlugins>> {
  setupEditMode()
  const wrapper = renderWithPlugins(ScheduleDetailView, { props: { id: '1' } })
  await flushPromises()
  return wrapper
}

function setupEditModeWithReport(report: Record<string, unknown>): void {
  // Every report the API returns names the repository it was written to, and
  // the Backups tab only lists the ones belonging to the target it browses.
  const withRepo = { repo_id: mockSchedule.repo_id, ...report }
  mockApiClient.get.mockImplementation((url: string) => {
    if (url === '/schedules/1') return Promise.resolve({ data: mockSchedule })
    if (url === '/schedules/1/repos')
      return Promise.resolve({ data: [{ repo_id: 20, execution_order: 0, required: true }] })
    if (url === '/schedules/1/targets')
      return Promise.resolve({ data: [{ agent_id: mockSchedule.agent_id, execution_order: 0 }] })
    if (url === '/schedules/1/sources')
      return Promise.resolve({ data: { backup_sources: ['/data'], backup_sources_per_host: [] } })
    if (url === '/schedules/1/reports')
      return Promise.resolve({ data: { reports: [withRepo], total: 1 } })
    if (url === '/schedules/1/reports/failed/count') {
      const count = report.status === 'failed' ? 1 : 0
      return Promise.resolve({ data: { count } })
    }
    if (url === '/agents') return Promise.resolve({ data: mockAgents })
    if (url === '/repos') return Promise.resolve({ data: mockRepos })
    if (String(url).endsWith('/reports'))
      return Promise.resolve({ data: { reports: [], total: 0 } })
    if (String(url).endsWith('/catch-up'))
      return Promise.resolve({ data: { hosts: [], repository_hosts: [] } })
    return Promise.resolve({ data: [] })
  })
}

async function renderAndStartBackup(): Promise<ReturnType<typeof renderWithPlugins>> {
  setupEditMode()
  const wrapper = renderWithPlugins(ScheduleDetailView, { props: { id: '1' } })
  await flushPromises()

  wsHandlers['BackupStarted']?.({
    hostname: 'web-server-01',
    agent_id: 10,
    target_name: 'server-daily',
    archive_name: null,
    schedule_id: 1,
    started_at: new Date().toISOString(),
  })
  await nextTick()
  return wrapper
}

/** Switches to the Settings tab, where the save bar and its form live. */
async function goToSettings(wrapper: ReturnType<typeof renderWithPlugins>): Promise<void> {
  await wrapper
    .findAll('.tab')
    .find((t) => t.text() === 'Settings')!
    .trigger('click')
  await flushPromises()
}

/**
 * Opens a collapsible settings section; assumes the Settings tab is already
 * active. A section that is already open is left open - clicking its head
 * again would fold it away.
 */
async function goToSection(
  wrapper: ReturnType<typeof renderWithPlugins>,
  label: string,
): Promise<void> {
  const head = wrapper.findAll('.accordion-head').find((b) => b.text() === label)!
  if (head.attributes('aria-expanded') !== 'true') await head.trigger('click')
  await flushPromises()
  expect(head.attributes('aria-expanded')).toBe('true')
}

/** Reads a `dt`/`dd` pair out of the Overview tab's info-grid by its label. */
function infoValueFor(wrapper: ReturnType<typeof renderWithPlugins>, label: string): string {
  const dts = wrapper.findAll('.info-grid dt')
  const dt = dts.find((d) => d.text() === label)
  return dt!.element.nextElementSibling!.textContent ?? ''
}

async function renderEditModeAndSave(): Promise<ReturnType<typeof renderWithPlugins>> {
  setupEditMode()
  mockApiClient.put.mockResolvedValue({ data: mockSchedule })
  const wrapper = renderWithPlugins(ScheduleDetailView, { props: { id: '1' } })
  await flushPromises()
  await goToSettings(wrapper)

  const saveBtn = wrapper.findAll('button').find((b) => b.text() === 'Save changes')
  await saveBtn!.trigger('click')
  await flushPromises()
  return wrapper
}
describe('ScheduleDetailView - edit mode', () => {
  beforeEach(() => {
    vi.clearAllMocks()
  })

  afterEach(() => {
    vi.restoreAllMocks()
  })

  it('displays breadcrumb with schedule type', async () => {
    const wrapper = await createEditWrapper()

    expect(wrapper.text()).toContain('Schedules')
    expect(wrapper.text()).toContain('Backup')
  })

  it('renders the header with the schedule type when it has no name', async () => {
    const wrapper = await createEditWrapper()

    expect(wrapper.find('h1').text()).toBe('Backup')
  })

  it('labels a verify-type schedule correctly and hides the Backups tab', async () => {
    setupEditMode(mockVerifySchedule)
    const wrapper = renderWithPlugins(ScheduleDetailView, { props: { id: '3' } })
    await flushPromises()

    expect(wrapper.find('h1').text()).toBe('Verify (extract dry-run)')
    expect(wrapper.findAll('.tab').some((t) => t.text() === 'Backups')).toBe(false)
  })

  it('opens on the Overview tab and shows agent and repo in the info summary', async () => {
    const wrapper = await createEditWrapper()

    expect(wrapper.text()).toContain('Web Server')
    expect(wrapper.text()).toContain('server-daily')
  })

  it('shows the next run date in the info summary', async () => {
    const wrapper = await createEditWrapper()

    expect(infoValueFor(wrapper, 'Next run')).not.toContain('—')
  })

  it('shows a human-readable cron in the info summary', async () => {
    const wrapper = await createEditWrapper()

    expect(wrapper.text()).toContain('human(0 2 * * *)')
  })

  it('shows an em dash for a null next_run_at', async () => {
    setupEditMode({ ...mockSchedule, next_run_at: null })
    const wrapper = renderWithPlugins(ScheduleDetailView, { props: { id: '1' } })
    await flushPromises()

    expect(infoValueFor(wrapper, 'Next run')).toContain('—')
  })

  it('shows Never for a null last_run_at', async () => {
    setupEditMode({ ...mockSchedule, last_run_at: null })
    const wrapper = renderWithPlugins(ScheduleDetailView, { props: { id: '1' } })
    await flushPromises()

    expect(infoValueFor(wrapper, 'Last run')).toContain('Never')
  })

  it('shows retention fields under Settings > Retention for a backup schedule', async () => {
    const wrapper = await createEditWrapper()
    await goToSettings(wrapper)
    await goToSection(wrapper, 'Retention')

    expect(wrapper.text()).toContain('Daily')
    expect(wrapper.text()).toContain('Weekly')
    expect(wrapper.text()).toContain('Monthly')
  })

  it('shows weekly retention values on the Retention section', async () => {
    const weeklySchedule = {
      ...mockSchedule,
      cron_expression: '0 3 * * 0',
      keep_daily: 0,
      keep_weekly: 52,
      keep_monthly: 12,
      keep_yearly: 5,
    }
    setupEditMode(weeklySchedule)
    const wrapper = renderWithPlugins(ScheduleDetailView, { props: { id: '1' } })
    await flushPromises()
    await goToSettings(wrapper)
    await goToSection(wrapper, 'Retention')

    const weeklyRow = wrapper
      .findAll('.pane-row')
      .find((row) => row.find('.field-title').text() === 'Weekly')
    expect(weeklyRow).toBeDefined()
    expect((weeklyRow?.find('input[type="number"]').element as HTMLInputElement).value).toBe('52')
  })

  it('has an Advanced section under Settings for a backup schedule', async () => {
    const wrapper = await createEditWrapper()
    await goToSettings(wrapper)

    const sections = wrapper.findAll('.accordion-head').map((b) => b.text())
    expect(sections).toContain('Advanced')
  })

  it('does not show an Advanced section for a check-type schedule', async () => {
    setupEditMode(mockCheckSchedule)
    const wrapper = renderWithPlugins(ScheduleDetailView, { props: { id: '2' } })
    await flushPromises()
    await goToSettings(wrapper)

    const sections = wrapper.findAll('.accordion-head').map((b) => b.text())
    expect(sections).not.toContain('Advanced')
  })

  it('shows and saves the remote rate limit field on the Advanced section', async () => {
    setupEditMode()
    mockApiClient.put.mockResolvedValue({ data: mockSchedule })
    const wrapper = renderWithPlugins(ScheduleDetailView, { props: { id: '1' } })
    await flushPromises()
    await goToSettings(wrapper)
    await goToSection(wrapper, 'Advanced')

    expect(wrapper.text()).toContain('Remote rate limit')
    const rateLimitInput = wrapper
      .findAll('input[type="number"]')
      .find((i) => i.element.value === '0')
    expect(rateLimitInput).toBeTruthy()

    await rateLimitInput!.setValue(2000)

    const saveBtn = wrapper.findAll('button').find((b) => b.text() === 'Save changes')
    await saveBtn!.trigger('click')
    await flushPromises()

    expect(mockApiClient.put).toHaveBeenCalledWith(
      '/schedules/1',
      expect.objectContaining({ rate_limit_kbps: 2000 }),
    )
  })

  it('names a verify schedule by what it does, not by its type word', async () => {
    // "Verify" alone reads as a status check; the page says what borg is
    // actually asked to do, and the heading falls back to it when the
    // schedule has no name.
    setupEditMode(mockVerifySchedule)
    const wrapper = renderWithPlugins(ScheduleDetailView, { props: { id: '3' } })
    await flushPromises()

    expect(wrapper.text()).toContain('Verify (extract dry-run)')
  })

  it('does not show Advanced tab for check type', async () => {
    // Advanced is a Settings sub-nav section now rather than a top-level tab,
    // so it must never appear in the tab strip - for any schedule type.
    setupEditMode(mockCheckSchedule)
    const wrapper = renderWithPlugins(ScheduleDetailView, { props: { id: '2' } })
    await flushPromises()

    const tabs = wrapper.findAll('.tab')
    expect(tabs.some((t) => t.text() === 'Advanced')).toBe(false)
  })

  it('shows Save changes only on the Settings tab', async () => {
    const wrapper = await createEditWrapper()

    expect(wrapper.find('.save-bar').exists()).toBe(false)
    await goToSettings(wrapper)
    expect(wrapper.findAll('button').find((b) => b.text() === 'Save changes')).toBeTruthy()
  })

  it('calls PUT on save', async () => {
    await renderEditModeAndSave()

    expect(mockApiClient.put).toHaveBeenCalledWith('/schedules/1', expect.any(Object))
  })

  // Pausing and resuming a schedule happens here, not on the Schedules list:
  // the list's rows are links to this page and carry no switch of their own.
  it('disables an enabled schedule from the Enabled switch in Settings', async () => {
    setupEditMode()
    mockApiClient.put.mockResolvedValue({ data: { ...mockSchedule, enabled: false } })
    const wrapper = renderWithPlugins(ScheduleDetailView, { props: { id: '1' } })
    await flushPromises()
    await goToSettings(wrapper)

    const toggle = wrapper.find('.toggle-switch-stub[data-label="Enabled"]')
    expect((toggle.element as HTMLInputElement).checked).toBe(true)
    await toggle.setValue(false)
    await wrapper
      .findAll('button')
      .find((b) => b.text() === 'Save changes')!
      .trigger('click')
    await flushPromises()

    expect(mockApiClient.put).toHaveBeenCalledWith(
      '/schedules/1',
      expect.objectContaining({ cron_expression: mockSchedule.cron_expression, enabled: false }),
    )
  })

  it('enables a disabled schedule from the Enabled switch in Settings', async () => {
    setupEditMode({ ...mockSchedule, enabled: false })
    mockApiClient.put.mockResolvedValue({ data: { ...mockSchedule, enabled: true } })
    const wrapper = renderWithPlugins(ScheduleDetailView, { props: { id: '1' } })
    await flushPromises()

    expect(wrapper.text()).toContain('Disabled')
    await goToSettings(wrapper)
    const toggle = wrapper.find('.toggle-switch-stub[data-label="Enabled"]')
    expect((toggle.element as HTMLInputElement).checked).toBe(false)
    await toggle.setValue(true)
    await wrapper
      .findAll('button')
      .find((b) => b.text() === 'Save changes')!
      .trigger('click')
    await flushPromises()

    expect(mockApiClient.put).toHaveBeenCalledWith(
      '/schedules/1',
      expect.objectContaining({ enabled: true }),
    )
  })

  it('shows error banner on load failure', async () => {
    mockApiClient.get.mockRejectedValue(new Error('Not found'))
    const wrapper = renderWithPlugins(ScheduleDetailView, { props: { id: '999' } })
    await flushPromises()

    expect(wrapper.find('.error-banner').exists()).toBe(true)
  })

  it('shows save success message after successful save', async () => {
    const wrapper = await renderEditModeAndSave()

    expect(wrapper.find('.save-success').exists()).toBe(true)
    expect(wrapper.text()).toContain('Saved')
  })

  /** The banner is on a three-second timer, so a save that just succeeded and
      one that finished a while ago have to stop looking alike - otherwise a
      stale "Saved" sits over unsaved edits. */
  it('clears the saved banner once its timeout elapses', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    try {
      const wrapper = await renderEditModeAndSave()
      expect(wrapper.find('.save-success').exists()).toBe(true)

      vi.advanceTimersByTime(3000)
      await nextTick()

      expect(wrapper.find('.save-success').exists()).toBe(false)
    } finally {
      vi.useRealTimers()
    }
  })

  /** Leaving the page inside those three seconds used to leave the reset
      timer running against a component that no longer exists. */
  it('cancels the saved banner timer when the page is left', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    try {
      const wrapper = await renderEditModeAndSave()
      expect(wrapper.find('.save-success').exists()).toBe(true)
      expect(vi.getTimerCount()).toBeGreaterThan(0)

      wrapper.unmount()

      expect(vi.getTimerCount()).toBe(0)
    } finally {
      vi.useRealTimers()
    }
  })

  /** The editor is bound to the same state the save is reading, so leaving it
      live during the request invites edits that quietly never reach the server. */
  it('locks the target editor while the save is in flight', async () => {
    setupEditMode()
    // A save that never settles, so the page stays mid-request.
    mockApiClient.put.mockReturnValue(new Promise(() => {}))
    const wrapper = renderWithPlugins(ScheduleDetailView, { props: { id: '1' } })
    await flushPromises()
    await goToSettings(wrapper)
    await goToSection(wrapper, 'Targets')

    const repoSelect = (): ReturnType<typeof wrapper.find> =>
      wrapper.find('select[aria-label="Repository for target 1"]')
    expect(repoSelect().attributes('disabled')).toBeUndefined()

    await wrapper
      .findAll('button')
      .find((b) => b.text() === 'Save changes')!
      .trigger('click')
    await nextTick()

    expect(repoSelect().attributes('disabled')).toBeDefined()
  })

  /** The API refuses a target list with nothing required; saying so here beats
      a round trip that comes back 400. */
  it('refuses to save a schedule left with no required repository', async () => {
    const wrapper = await createEditWrapper()
    const vm = wrapper.vm as unknown as {
      save: () => Promise<void>
      saveError: string | null
      repoTargets: { repo_id: number; required: boolean }[]
    }

    vm.repoTargets = [{ repo_id: 20, required: false }]
    await vm.save()
    await flushPromises()

    expect(vm.saveError).toContain('mark at least one of them required')
    expect(mockApiClient.put).not.toHaveBeenCalled()

    vm.repoTargets = []
    await vm.save()
    await flushPromises()

    expect(vm.saveError).toContain('Select at least one repository')
    expect(mockApiClient.put).not.toHaveBeenCalled()
  })

  /** A size left blank or out of range while snapshots are on is refused
      here, not sent: a cleared number field holds no number at all. */
  it('refuses to save a snapshot schedule without a usable LVM size', async () => {
    const wrapper = await createEditWrapper()
    const vm = wrapper.vm as unknown as {
      save: () => Promise<void>
      saveError: string | null
      form: { fs_snapshot: string; lvm_snapshot_percent: number | string }
    }

    for (const percent of ['', 0, 101]) {
      vm.form.fs_snapshot = 'required'
      vm.form.lvm_snapshot_percent = percent
      await vm.save()
      await flushPromises()

      expect(vm.saveError).toBe('Enter an LVM snapshot size from 1 to 100 under Advanced.')
      expect(mockApiClient.put).not.toHaveBeenCalled()
    }
  })

  /** The wizard's rule, on edit: own files with no path, or no files and
      neither VMs nor databases, would back up nothing. */
  it('refuses to save a schedule left with nothing to back up', async () => {
    const wrapper = await createEditWrapper()
    const vm = wrapper.vm as unknown as {
      save: () => Promise<void>
      saveError: string | null
      form: {
        files_mode: string
        backup_sources: string
        vm_snapshot_enabled: boolean
        database_backup_enabled: boolean
      }
    }

    vm.form.files_mode = 'own'
    vm.form.backup_sources = ''
    await vm.save()
    await flushPromises()
    expect(vm.saveError).toBe(
      'Under Sources, give this schedule at least one backup path for its own files.',
    )

    vm.form.files_mode = 'off'
    vm.form.vm_snapshot_enabled = false
    vm.form.database_backup_enabled = false
    await vm.save()
    await flushPromises()
    expect(vm.saveError).toBe(
      'Under Sources, give this schedule virtual machines or databases, since it reads no files.',
    )
    expect(mockApiClient.put).not.toHaveBeenCalled()
  })

  it('shows save error when schedule is null (edit mode)', async () => {
    mockApiClient.get.mockRejectedValue(new Error('Load failed'))
    const wrapper = renderWithPlugins(ScheduleDetailView, { props: { id: '999' } })
    await flushPromises()

    // The save() null-guard is defensive - the save bar is hidden when schedule
    // is null (v-if="schedule" wraps the form). Test the ref directly.
    const vm = wrapper.vm as { save: () => Promise<void>; saveError: string | null }
    expect(vm.saveError).toBeNull()

    await vm.save()
    await flushPromises()

    // Previously schedule.value!.id would throw. The guard now produces a
    // friendly error message instead.
    expect(vm.saveError).toBe('Schedule not found')
  })

  it('shows save error on PUT failure', async () => {
    setupEditMode()
    mockApiClient.put.mockRejectedValue(new Error('Server error'))
    const wrapper = renderWithPlugins(ScheduleDetailView, { props: { id: '1' } })
    await flushPromises()
    await goToSettings(wrapper)

    const saveBtn = wrapper.findAll('button').find((b) => b.text() === 'Save changes')
    await saveBtn!.trigger('click')
    await flushPromises()

    expect(wrapper.find('.error-inline').exists()).toBe(true)
  })

  // A host no longer turns dumps or VM snapshots off: it backs up whatever
  // it includes. The header warns about the hosts of a schedule that takes
  // databases or VMs but include none, counted from each host's own lists.
  describe('hosts with no VMs or database sources set up', () => {
    /**
     * A schedule on three targets: Web Server includes no VM and no database
     * source, db-server-01 includes one of each, and agent 99 is not in the
     * agent list at all (deleted, or not visible to this user).
     */
    async function renderWithSourceTargets(
      sources: {
        vm_snapshot_enabled: boolean
        database_backup_enabled: boolean
      },
      role: 'admin' | 'operator' = 'admin',
    ): Promise<ReturnType<typeof renderWithPlugins>> {
      const schedule = { ...mockSchedule, ...sources }
      setupEditMode(schedule)
      const fallback = mockApiClient.get.getMockImplementation()!
      mockApiClient.get.mockImplementation((url: string) => {
        if (url === '/schedules/1/targets')
          return Promise.resolve({
            data: [
              { agent_id: 10, execution_order: 0 },
              { agent_id: 11, execution_order: 1 },
              { agent_id: 99, execution_order: 2 },
            ],
          })
        const none = url.startsWith('/agents/web-server-01/')
        if (url.endsWith('/vms'))
          return Promise.resolve({
            data: { vms: none ? [{ included: false }] : [{ included: true }] },
          })
        if (url.endsWith('/databases'))
          return Promise.resolve({
            data: { sources: none ? [] : [{ included: true }, { included: false }] },
          })
        return fallback(url)
      })
      const wrapper = renderWithPlugins(ScheduleDetailView, {
        props: { id: '1' },
        storeState: { auth: { user: { role } } },
      })
      await flushPromises()
      return wrapper
    }

    // A schedule taking each host's files can be moved to a host whose paths
    // are set up afterwards; until then its page says that host reads none.
    it("names the targets with no paths while it takes each host's files", async () => {
      const renderWith = async (files_mode: 'host' | 'own') => {
        setupEditMode({ ...mockSchedule, files_mode })
        const fallback = mockApiClient.get.getMockImplementation()!
        mockApiClient.get.mockImplementation((url: string) =>
          url === '/agents'
            ? Promise.resolve({
                data: [{ ...mockAgents[0], default_backup_paths: [] }, mockAgents[1]],
              })
            : fallback(url),
        )
        const wrapper = renderWithPlugins(ScheduleDetailView, { props: { id: '1' } })
        await flushPromises()
        return wrapper
      }

      const host = await renderWith('host')
      const notice = host.get('[data-testid="source-not-set-up-files"]')
      expect(notice.text()).toContain('No files will be backed up on 1 host')
      expect(notice.findAll('.dump-mismatch-host').map((a) => a.text())).toEqual(['Web Server'])

      const own = await renderWith('own')
      expect(own.find('[data-testid="source-not-set-up-files"]').exists()).toBe(false)
    })

    it('names only the known targets that have no database sources set up', async () => {
      const wrapper = await renderWithSourceTargets({
        vm_snapshot_enabled: false,
        database_backup_enabled: true,
      })

      const notice = wrapper.get('[data-testid="source-not-set-up-databases"]')
      expect(notice.text()).toContain('No databases will be dumped on 1 host')
      expect(notice.findAll('.dump-mismatch-host').map((a) => a.text())).toEqual(['Web Server'])
      expect(wrapper.find('[data-testid="source-not-set-up-vms"]').exists()).toBe(false)
    })

    it('names only the known targets that have no VMs set up', async () => {
      const wrapper = await renderWithSourceTargets({
        vm_snapshot_enabled: true,
        database_backup_enabled: false,
      })

      const notice = wrapper.get('[data-testid="source-not-set-up-vms"]')
      expect(notice.text()).toContain('No virtual machines will be backed up on 1 host')
      expect(notice.findAll('.dump-mismatch-host').map((a) => a.text())).toEqual(['Web Server'])
      expect(wrapper.find('[data-testid="source-not-set-up-databases"]').exists()).toBe(false)
    })

    // Reading a host's database list is admin-only; for anyone else the VM
    // warning still works and the database one is left out, never guessed.
    it('still names hosts with no VMs for a viewer who may not read database lists', async () => {
      const wrapper = await renderWithSourceTargets(
        { vm_snapshot_enabled: true, database_backup_enabled: true },
        'operator',
      )

      const notice = wrapper.get('[data-testid="source-not-set-up-vms"]')
      expect(notice.findAll('.dump-mismatch-host').map((a) => a.text())).toEqual(['Web Server'])
      expect(wrapper.find('[data-testid="source-not-set-up-databases"]').exists()).toBe(false)
      const urls = mockApiClient.get.mock.calls.map((call) => String(call[0]))
      expect(urls.filter((url) => url.endsWith('/databases'))).toEqual([])
    })

    it('says nothing when the schedule itself takes neither', async () => {
      const wrapper = await renderWithSourceTargets({
        vm_snapshot_enabled: false,
        database_backup_enabled: false,
      })

      expect(wrapper.find('[data-testid="source-not-set-up-databases"]').exists()).toBe(false)
      expect(wrapper.find('[data-testid="source-not-set-up-vms"]').exists()).toBe(false)
      // Nothing to warn about, so the hosts' lists are not even read.
      const urls = mockApiClient.get.mock.calls.map((call) => String(call[0]))
      expect(urls.filter((url) => url.endsWith('/vms') || url.endsWith('/databases'))).toEqual([])
    })
  })

  it('shows Run now and no Cancel backup button when nothing is running', async () => {
    const wrapper = await createEditWrapper()

    const buttons = wrapper.findAll('button').map((b) => b.text())
    expect(buttons).toContain('Run now')
    expect(buttons).not.toContain('Cancel backup')
  })

  it('clicking Run now triggers the schedule with an empty body', async () => {
    useToast().toasts.value = []
    mockApiClient.post.mockResolvedValue({ data: {} })
    const wrapper = await createEditWrapper()

    const runNowButton = wrapper.findAll('button').find((b) => b.text() === 'Run now')
    expect(runNowButton).toBeTruthy()
    await runNowButton!.trigger('click')
    await flushPromises()

    expect(mockApiClient.post).toHaveBeenCalledWith('/schedules/1/run', {})
    expect(useToast().toasts.value.map((t) => t.message)).toContain('Backup started.')
  })

  // A verify run is named by what borg is asked to do, not by its type word.
  it('names a verify schedule by its full wording when Run now starts it', async () => {
    useToast().toasts.value = []
    setupEditMode(mockVerifySchedule)
    mockApiClient.post.mockResolvedValue({ data: {} })
    const wrapper = renderWithPlugins(ScheduleDetailView, { props: { id: '3' } })
    await flushPromises()

    await wrapper
      .findAll('button')
      .find((b) => b.text() === 'Run now')!
      .trigger('click')
    await flushPromises()

    expect(mockApiClient.post).toHaveBeenCalledWith('/schedules/3/run', {})
    expect(useToast().toasts.value.map((t) => t.message)).toContain(
      'Verify (extract dry-run) started.',
    )
  })

  // The backup_reports row for a run-now is inserted before the request even
  // returns, so refetching reports right after is a reliable way to pick up
  // "Cancel backup" - unlike the BackupStarted WS broadcast alone, which a
  // burst of BackupLog lines from the very run it announces can delay past
  // the point the run has already finished (see run_dispatch.rs).
  it('shows Cancel backup after Run now without waiting on a WS event', async () => {
    let reportsRequested = false
    mockApiClient.get.mockImplementation((url: string) => {
      if (url === '/schedules/1') return Promise.resolve({ data: mockSchedule })
      if (url === '/schedules/1/targets')
        return Promise.resolve({ data: [{ agent_id: mockSchedule.agent_id, execution_order: 0 }] })
      if (url === '/schedules/1/sources')
        return Promise.resolve({
          data: { backup_sources: ['/data'], backup_sources_per_agent: [] },
        })
      if (url === '/schedules/1/reports') {
        const reports = reportsRequested ? [{ id: 1, status: 'pending' }] : []
        reportsRequested = true
        return Promise.resolve({ data: { reports, total: reports.length } })
      }
      if (url === '/agents') return Promise.resolve({ data: mockAgents })
      if (url === '/repos') return Promise.resolve({ data: mockRepos })
      if (String(url).endsWith('/reports'))
        return Promise.resolve({ data: { reports: [], total: 0 } })
      if (String(url).endsWith('/catch-up'))
        return Promise.resolve({ data: { hosts: [], repository_hosts: [] } })
      return Promise.resolve({ data: [] })
    })
    mockApiClient.post.mockResolvedValue({ data: {} })
    const wrapper = renderWithPlugins(ScheduleDetailView, { props: { id: '1' } })
    await flushPromises()

    expect(wrapper.findAll('button').map((b) => b.text())).toContain('Run now')

    const runNowButton = wrapper.findAll('button').find((b) => b.text() === 'Run now')
    await runNowButton!.trigger('click')
    await flushPromises()

    const buttons = wrapper.findAll('button').map((b) => b.text())
    expect(buttons).toContain('Cancel backup')
    expect(buttons).not.toContain('Run now')
  })

  it('shows an Overdue badge and Retry button for an overdue target, with an offline note', async () => {
    mockApiClient.get.mockImplementation((url: string) => {
      if (url === '/schedules/1') return Promise.resolve({ data: mockSchedule })
      if (url === '/schedules/1/repos')
        return Promise.resolve({ data: [{ repo_id: 20, execution_order: 0, required: true }] })
      if (url === '/schedules/1/targets')
        return Promise.resolve({
          data: [
            { agent_id: 10, execution_order: 0 },
            { agent_id: 11, execution_order: 1 },
          ],
        })
      if (url === '/schedules/1/sources')
        return Promise.resolve({
          data: { backup_sources: ['/data'], backup_sources_per_agent: [] },
        })
      if (url === '/agents')
        return Promise.resolve({
          data: [
            {
              id: 10,
              hostname: 'web-server-01',
              display_name: 'Web Server',
              is_connected: false,
              last_seen_at: '2026-05-23T02:00:00Z',
              ...HOST_FILES,
            },
            {
              id: 11,
              hostname: 'db-server-01',
              display_name: null,
              is_connected: true,
              last_seen_at: '2026-05-30T02:00:00Z',
              ...HOST_FILES,
            },
          ],
        })
      if (url === '/repos') return Promise.resolve({ data: mockRepos })
      if (url === '/stats/health')
        return Promise.resolve({
          data: [
            {
              repo_id: 20,
              schedule_id: 1,
              hostname: 'web-server-01',
              target_name: 'server-daily',
              last_status: 'success',
              last_backup_at: '2026-05-23T02:00:00Z',
              is_overdue: true,
              last_error_message: null,
              cron_expression: '0 2 * * *',
              schedule_enabled: true,
            },
            {
              repo_id: 20,
              schedule_id: 1,
              hostname: 'db-server-01',
              target_name: 'server-daily',
              last_status: 'success',
              last_backup_at: '2026-05-30T02:00:00Z',
              is_overdue: false,
              last_error_message: null,
              cron_expression: '0 2 * * *',
              schedule_enabled: true,
            },
          ],
        })
      if (String(url).endsWith('/reports'))
        return Promise.resolve({ data: { reports: [], total: 0 } })
      if (String(url).endsWith('/catch-up'))
        return Promise.resolve({ data: { hosts: [], repository_hosts: [] } })
      return Promise.resolve({ data: [] })
    })
    mockApiClient.post.mockResolvedValue({ data: {} })
    const wrapper = renderWithPlugins(ScheduleDetailView, { props: { id: '1' } })
    await flushPromises()

    // Header badge: one target overdue.
    expect(wrapper.text()).toContain('1 target overdue')
    expect(wrapper.text()).toContain('Overdue')
    expect(wrapper.text()).toContain('Agent offline (last seen')

    const retryButton = wrapper.findAll('button').find((b) => b.text() === 'Retry')
    expect(retryButton).toBeTruthy()
    await retryButton!.trigger('click')
    await flushPromises()

    expect(mockApiClient.post).toHaveBeenCalledWith('/schedules/1/run', { agent_ids: [10] })
  })

  it('seeds running state from recent reports and shows Cancel backup instead of Run now', async () => {
    setupEditModeWithReport({ id: 1, status: 'started' })
    const wrapper = renderWithPlugins(ScheduleDetailView, { props: { id: '1' } })
    await flushPromises()

    const buttons = wrapper.findAll('button').map((b) => b.text())
    expect(buttons).toContain('Cancel backup')
    expect(buttons).not.toContain('Run now')
  })

  /** Answers `/agents` with `web-server-01` (id 10) connected or not, leaving every other call as set up. */
  function withWebServerConnected(connected: boolean): void {
    const base = mockApiClient.get.getMockImplementation() as (url: string) => Promise<unknown>
    mockApiClient.get.mockImplementation((url: string) =>
      url === '/agents'
        ? Promise.resolve({
            data: mockAgents.map((a) => (a.id === 10 ? { ...a, is_connected: connected } : a)),
          })
        : base(url),
    )
  }

  /**
   * A Run now or Retry for a host that is offline is held until it reconnects,
   * so the page must not claim a backup is in progress that has not started.
   */
  it('shows a run held for an offline host as queued until the host reconnects', async () => {
    setupEditModeWithReport({ id: 1, status: 'pending', agent_id: 10 })
    withWebServerConnected(false)
    const wrapper = renderWithPlugins(ScheduleDetailView, { props: { id: '1' } })
    await flushPromises()

    const card = wrapper.find('.live-log-card')
    expect(card.text()).toContain('Backup queued')
    expect(card.text()).toContain(
      'Web Server is offline. The backup starts as soon as it reconnects.',
    )
    expect(card.text()).not.toContain('Waiting for progress')
    expect(wrapper.find('.badge--warning').text()).toContain('Queued')
    // A queued run can still be called off.
    expect(wrapper.findAll('button').map((b) => b.text())).toContain('Cancel backup')

    withWebServerConnected(true)
    wsHandlers['AgentConnected']?.({ hostname: 'web-server-01', agent_id: 10 })
    await flushPromises()

    expect(wrapper.find('.live-log-card').text()).toContain('Backup in progress')
    expect(wrapper.find('.badge--accent').text()).toContain('Running')
  })

  it('does not call a run queued once it has reported progress', async () => {
    setupEditModeWithReport({ id: 1, status: 'started', agent_id: 10 })
    withWebServerConnected(false)
    const wrapper = renderWithPlugins(ScheduleDetailView, { props: { id: '1' } })
    await flushPromises()
    expect(wrapper.find('.badge--warning').text()).toContain('Queued')

    wsHandlers['BackupLog']?.({
      hostname: 'web-server-01',
      agent_id: 10,
      schedule_id: 1,
      repo_id: 20,
      line: JSON.stringify({ type: 'archive_progress', nfiles: 3, original_size: 10, path: '/a' }),
    })
    await nextTick()

    expect(wrapper.find('.badge--accent').text()).toContain('Running')
    expect(wrapper.find('.live-log-card').text()).toContain('Backup in progress')
  })

  it('names a repository whose catch-up is pending on the Overview', async () => {
    setupEditMode()
    const base = mockApiClient.get.getMockImplementation() as (url: string) => Promise<unknown>
    mockApiClient.get.mockImplementation((url: string) =>
      url === '/schedules/1/repos'
        ? Promise.resolve({
            data: [
              {
                repo_id: 20,
                execution_order: 0,
                required: true,
                catch_up_pending_for: '2026-09-20T03:00:00Z',
              },
            ],
          })
        : base(url),
    )
    const wrapper = renderWithPlugins(ScheduleDetailView, { props: { id: '1' } })
    await flushPromises()

    expect(wrapper.text()).toContain('Pending for server-daily')
  })

  it('keeps the page when refreshing agents after a disconnect fails', async () => {
    setupEditModeWithReport({ id: 1, status: 'pending', agent_id: 10 })
    const wrapper = renderWithPlugins(ScheduleDetailView, { props: { id: '1' } })
    await flushPromises()
    const base = mockApiClient.get.getMockImplementation() as (url: string) => Promise<unknown>
    mockApiClient.get.mockImplementation((url: string) =>
      url === '/agents' ? Promise.reject(new Error('offline')) : base(url),
    )

    wsHandlers['AgentDisconnected']?.({ hostname: 'web-server-01', agent_id: 10 })
    await flushPromises()

    expect(logger.error).toHaveBeenCalledWith('background agent refresh failed', expect.any(Error))
    expect(wrapper.find('.live-log-card').exists()).toBe(true)
  })

  it.each([
    [false, 'Retry queued for Web Server - it runs when the host reconnects.'],
    [true, 'Retry started for Web Server.'],
  ])('says what a retry did when the host is connected=%s', async (connected, message) => {
    setupEditModeWithReport({ id: 1, status: 'success', agent_id: 10 })
    withWebServerConnected(connected)
    const base = mockApiClient.get.getMockImplementation() as (url: string) => Promise<unknown>
    mockApiClient.get.mockImplementation((url: string) =>
      url === '/stats/health'
        ? Promise.resolve({
            data: [
              {
                repo_id: 20,
                schedule_id: 1,
                hostname: 'web-server-01',
                target_name: 'server-daily',
                last_status: 'success',
                last_backup_at: '2026-05-23T02:00:00Z',
                is_overdue: true,
                last_error_message: null,
                cron_expression: '0 2 * * *',
                schedule_enabled: true,
              },
            ],
          })
        : base(url),
    )
    mockApiClient.post.mockResolvedValue({ data: {} })
    const wrapper = renderWithPlugins(ScheduleDetailView, { props: { id: '1' } })
    await flushPromises()

    await wrapper
      .findAll('button')
      .find((b) => b.text() === 'Retry')!
      .trigger('click')
    await flushPromises()

    expect(useToast().toasts.value.map((t) => t.message)).toContain(message)
  })

  it('calls cancel API when Cancel backup is clicked', async () => {
    setupEditModeWithReport({ id: 1, status: 'pending' })
    mockApiClient.post.mockResolvedValue({ data: {} })
    const wrapper = renderWithPlugins(ScheduleDetailView, { props: { id: '1' } })
    await flushPromises()

    const cancelBtn = wrapper.findAll('button').find((b) => b.text() === 'Cancel backup')
    await cancelBtn!.trigger('click')
    await flushPromises()

    expect(mockApiClient.post).toHaveBeenCalledWith('/schedules/1/cancel')
  })

  it('opens the schedule\'s run history in the Activity log from the Overview\'s "View all" link', async () => {
    setupEditModeWithReport({
      id: 1,
      status: 'success',
      finished_at: '2026-06-01T02:00:00Z',
      agent_id: 10,
      original_size: 100,
      duration_secs: 10,
    })
    const wrapper = renderWithPlugins(ScheduleDetailView, { props: { id: '1' } })
    await flushPromises()

    expect(
      wrapper
        .findAll('.tab')
        .find((t) => t.attributes('aria-selected') === 'true')!
        .text(),
    ).toBe('Overview')
    // There is no Logs tab any more: the Activity log, filtered, replaces it.
    expect(wrapper.findAll('.tab').map((t) => t.text())).toEqual([
      'Overview',
      'Backups',
      'Settings',
    ])

    const link = wrapper.find('.section-link')
    expect(link.text()).toBe('View all in Activity log')
    await link.trigger('click')
    await flushPromises()

    const router = (wrapper.vm as { $router: { currentRoute: { value: { fullPath: string } } } })
      .$router
    expect(router.currentRoute.value.fullPath).toBe('/activity?category=backup&schedule_id=1')
  })

  it('loads the next page of runs on the Backups tab on Load more', async () => {
    setupEditModeWithReport({
      id: 1,
      status: 'success',
      finished_at: '2026-06-01T02:00:00Z',
      agent_id: 10,
      started_at: '2026-06-01T01:55:00Z',
      original_size: 100,
      duration_secs: 10,
      archive_name: 'web-server-01-2026-06-01',
    })
    // Override just the reports fetch to report more rows than were loaded.
    const baseImpl = mockApiClient.get.getMockImplementation()!
    mockApiClient.get.mockImplementation((url: string) => {
      if (url === '/schedules/1/reports') {
        return baseImpl(url).then((res: { data: { reports: unknown[]; total: number } }) => ({
          data: { ...res.data, total: 5 },
        }))
      }
      return baseImpl(url)
    })
    const wrapper = renderWithPlugins(ScheduleDetailView, { props: { id: '1' } })
    await flushPromises()
    await wrapper
      .findAll('.tab')
      .find((t) => t.text() === 'Backups')!
      .trigger('click')
    await flushPromises()
    mockApiClient.get.mockClear()

    const loadMoreBtn = wrapper.find('.pager-load-more button')
    expect(loadMoreBtn.text()).toContain('more runs')
    await loadMoreBtn.trigger('click')
    await flushPromises()

    expect(mockApiClient.get).toHaveBeenCalledWith(
      '/schedules/1/reports',
      expect.objectContaining({ params: expect.objectContaining({ offset: 1 }) }),
    )
  })

  // Regression test: the activeTab watcher used to call loadReports()
  // unconditionally on every switch to a tab that lists runs, which is a full
  // reportsPager.load() - a first-page reset. Leaving the tab (e.g. to
  // Overview) and coming back used to silently throw away whatever "Load
  // more" progress the user had made, with nothing on screen to explain why
  // their report count dropped back down.
  it('keeps Load more progress on the Backups tab across a tab switch away and back', async () => {
    setupEditModeWithReport({
      id: 1,
      status: 'success',
      finished_at: '2026-06-01T02:00:00Z',
      agent_id: 10,
      started_at: '2026-06-01T01:55:00Z',
      original_size: 100,
      duration_secs: 10,
      archive_name: 'web-server-01-2026-06-01',
    })
    const baseImpl = mockApiClient.get.getMockImplementation()!
    mockApiClient.get.mockImplementation((url: string) => {
      if (url === '/schedules/1/reports') {
        return baseImpl(url).then((res: { data: { reports: unknown[]; total: number } }) => ({
          data: { ...res.data, total: 5 },
        }))
      }
      return baseImpl(url)
    })
    const wrapper = renderWithPlugins(ScheduleDetailView, { props: { id: '1' } })
    await flushPromises()
    const tab = (label: string) => wrapper.findAll('.tab').find((t) => t.text() === label)!

    await tab('Backups').trigger('click')
    await flushPromises()
    await wrapper.find('.pager-load-more button').trigger('click')
    await flushPromises()
    expect(wrapper.find('.pager-load-more').text()).toContain('2 most recent runs (of 5)')

    mockApiClient.get.mockClear()
    await tab('Overview').trigger('click')
    await flushPromises()
    await tab('Backups').trigger('click')
    await flushPromises()

    // No first-page reload on the way back, and the progress is still shown.
    expect(mockApiClient.get).not.toHaveBeenCalledWith('/schedules/1/reports', expect.anything())
    expect(wrapper.find('.pager-load-more').text()).toContain('2 most recent runs (of 5)')
  })

  // A failed run wrote no archive, so this schedule's Backups tab has nothing
  // to show for it - the run detail's Open in Activity log hands it to the
  // log, filtered to its host and schedule and opened on that run.
  it('sends a failed run to its output in the Activity log from the run detail', async () => {
    setupEditModeWithReport({
      id: 7,
      status: 'failed',
      finished_at: '2026-06-01T02:00:00Z',
      started_at: '2026-06-01T01:50:00Z',
      agent_id: 10,
      original_size: 0,
      duration_secs: 5,
      archive_name: null,
      error_message: 'Repository lock could not be acquired',
      warnings: [],
    })
    const wrapper = renderWithPlugins(ScheduleDetailView, { props: { id: '1' } })
    await flushPromises()

    const open = wrapper.findAll('button').find((b) => b.text() === 'Open in Activity log')
    expect(open).toBeDefined()
    await open!.trigger('click')
    await flushPromises()

    const router = (wrapper.vm as { $router: { currentRoute: { value: { fullPath: string } } } })
      .$router
    expect(router.currentRoute.value.fullPath).toBe(
      '/activity?category=backup&hostname=web-server-01&schedule_id=1&report=7',
    )
  })

  // The host a run belongs to is resolved at click time - so a run whose host
  // cannot be named (an agent since deleted, no hostname on the report either)
  // has to stay put rather than open the log on a host it cannot name.
  it('stays put when a run names no host to open', async () => {
    setupEditModeWithReport({
      id: 8,
      agent_id: 999,
      hostname: null,
      status: 'failed',
      finished_at: '2026-06-01T02:00:00Z',
      started_at: '2026-06-01T01:50:00Z',
      original_size: 0,
      duration_secs: 5,
      archive_name: null,
      error_message: 'Repository lock could not be acquired',
      warnings: [],
    })
    const wrapper = renderWithPlugins(ScheduleDetailView, { props: { id: '1' } })
    await flushPromises()
    const router = (wrapper.vm as { $router: { currentRoute: { value: { path: string } } } })
      .$router
    const before = router.currentRoute.value.path

    await wrapper
      .findAll('button')
      .find((b) => b.text() === 'Open in Activity log')!
      .trigger('click')
    await flushPromises()

    expect(router.currentRoute.value.path).toBe(before)
    expect(router.currentRoute.value.path).not.toContain('/activity')
    expect(logger.error).toHaveBeenCalledWith('cannot open a run whose host is unknown', 8)
  })

  it('reorders targets from the real Settings tab and saves the new order', async () => {
    mockApiClient.get.mockImplementation((url: string) => {
      if (url === '/schedules/1') return Promise.resolve({ data: mockSchedule })
      if (url === '/schedules/1/repos')
        return Promise.resolve({ data: [{ repo_id: 20, execution_order: 0, required: true }] })
      if (url === '/schedules/1/targets')
        return Promise.resolve({
          data: [
            { agent_id: 10, execution_order: 0 },
            { agent_id: 11, execution_order: 1 },
          ],
        })
      if (url === '/schedules/1/sources')
        return Promise.resolve({
          data: { backup_sources: ['/data'], backup_sources_per_agent: [] },
        })
      if (url === '/agents') return Promise.resolve({ data: mockAgents })
      if (url === '/repos') return Promise.resolve({ data: mockRepos })
      if (String(url).endsWith('/reports'))
        return Promise.resolve({ data: { reports: [], total: 0 } })
      if (String(url).endsWith('/catch-up'))
        return Promise.resolve({ data: { hosts: [], repository_hosts: [] } })
      return Promise.resolve({ data: [] })
    })
    mockApiClient.put.mockResolvedValue({ data: mockSchedule })
    const wrapper = renderWithPlugins(ScheduleDetailView, { props: { id: '1' } })
    await flushPromises()
    await goToSettings(wrapper)
    await goToSection(wrapper, 'Targets')

    await wrapper.find('.order-btn[title="Move down"]').trigger('click')
    await wrapper
      .findAll('button')
      .find((b) => b.text() === 'Save changes')!
      .trigger('click')
    await flushPromises()

    expect(mockApiClient.put).toHaveBeenCalledWith(
      '/schedules/1',
      expect.objectContaining({ agent_ids: [11, 10] }),
    )
  })

  it('propagates form/overrides/per-host-sources updates emitted by the real Settings tab', async () => {
    const wrapper = await createEditWrapper()
    await goToSettings(wrapper)

    const settingsTab = wrapper.findComponent({ name: 'ScheduleSettingsTab' })
    expect(settingsTab.exists()).toBe(true)

    const newForm = {
      ...(settingsTab.props('form') as Record<string, unknown>),
      name: 'Renamed via emit',
    }
    const newOverrides = {
      ...(settingsTab.props('overrides') as Record<string, unknown>),
      usePerHostExcludes: true,
    }
    await settingsTab.vm.$emit('update:form', newForm)
    await settingsTab.vm.$emit('update:overrides', newOverrides)
    await settingsTab.vm.$emit('update:perHostSources', { 10: '/custom/path' })

    expect(settingsTab.props('form')).toEqual(newForm)
    expect(settingsTab.props('overrides')).toEqual(newOverrides)
    expect(settingsTab.props('perHostSources')).toEqual({ 10: '/custom/path' })
  })

  it('propagates repo and on-failure select changes from the real Settings tab into the save payload', async () => {
    mockApiClient.get.mockImplementation((url: string) => {
      if (url === '/schedules/1') return Promise.resolve({ data: mockSchedule })
      if (url === '/schedules/1/repos')
        return Promise.resolve({ data: [{ repo_id: 20, execution_order: 0, required: true }] })
      if (url === '/schedules/1/targets')
        return Promise.resolve({ data: [{ agent_id: mockSchedule.agent_id, execution_order: 0 }] })
      if (url === '/schedules/1/sources')
        return Promise.resolve({
          data: { backup_sources: ['/data'], backup_sources_per_agent: [] },
        })
      if (url === '/agents') return Promise.resolve({ data: mockAgents })
      if (url === '/repos') return Promise.resolve({ data: mockRepos })
      if (String(url).endsWith('/reports'))
        return Promise.resolve({ data: { reports: [], total: 0 } })
      if (String(url).endsWith('/catch-up'))
        return Promise.resolve({ data: { hosts: [], repository_hosts: [] } })
      return Promise.resolve({ data: [] })
    })
    mockApiClient.put.mockResolvedValue({ data: mockSchedule })
    const wrapper = renderWithPlugins(ScheduleDetailView, { props: { id: '1' } })
    await flushPromises()
    await goToSettings(wrapper)
    await goToSection(wrapper, 'Targets')

    // General stays open above Targets, so the selects are read inside Targets.
    const selects = wrapper.get('#acc-body-targets').findAll('select')
    await selects[0].setValue('21')
    await selects[1].setValue('continue')

    await wrapper
      .findAll('button')
      .find((b) => b.text() === 'Save changes')!
      .trigger('click')
    await flushPromises()

    expect(mockApiClient.put).toHaveBeenCalledWith(
      '/schedules/1',
      expect.objectContaining({ repo_id: 21, on_failure: 'continue' }),
    )
  })

  it('propagates the per-host-paths toggle and a per-host textarea into the save payload', async () => {
    mockApiClient.get.mockImplementation((url: string) => {
      if (url === '/schedules/1') return Promise.resolve({ data: mockSchedule })
      if (url === '/schedules/1/repos')
        return Promise.resolve({ data: [{ repo_id: 20, execution_order: 0, required: true }] })
      if (url === '/schedules/1/targets')
        return Promise.resolve({
          data: [
            { agent_id: 10, execution_order: 0 },
            { agent_id: 11, execution_order: 1 },
          ],
        })
      if (url === '/schedules/1/sources')
        return Promise.resolve({
          data: { backup_sources: ['/data'], backup_sources_per_agent: [] },
        })
      if (url === '/agents') return Promise.resolve({ data: mockAgents })
      if (url === '/repos') return Promise.resolve({ data: mockRepos })
      if (String(url).endsWith('/reports'))
        return Promise.resolve({ data: { reports: [], total: 0 } })
      if (String(url).endsWith('/catch-up'))
        return Promise.resolve({ data: { hosts: [], repository_hosts: [] } })
      return Promise.resolve({ data: [] })
    })
    mockApiClient.put.mockResolvedValue({ data: mockSchedule })
    const wrapper = renderWithPlugins(ScheduleDetailView, { props: { id: '1' } })
    await flushPromises()
    await goToSettings(wrapper)
    // The paths and their per-host switch moved from Targets to Sources, and
    // only a schedule with its own files has paths of its own to split.
    await goToSection(wrapper, 'Sources')
    await wrapper
      .findAll('[role="radiogroup"][aria-label="Files"] button')
      .find((b) => b.text() === 'Own files')!
      .trigger('click')

    await wrapper.find('.toggle-switch-stub[data-label="Different paths per host"]').setValue(true)
    await nextTick()
    await wrapper
      .findAll('button')
      .find((b) => b.text() === 'Edit')!
      .trigger('click')
    await wrapper.find('.area-input-sm').setValue('/custom/backup/path')

    // The section's own Save writes the values and saves the schedule.
    await wrapper
      .findAll('button')
      .find((b) => b.text() === 'Save')!
      .trigger('click')
    await flushPromises()

    expect(mockApiClient.put).toHaveBeenCalledWith(
      '/schedules/1',
      expect.objectContaining({
        files_mode: 'own',
        backup_sources: [],
        backup_sources_per_agent: [{ agent_id: 10, paths: ['/custom/backup/path'] }],
      }),
    )
  })
})

describe('ScheduleDetailView - WebSocket handlers', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    for (const key of Object.keys(wsHandlers)) {
      delete wsHandlers[key]
    }
  })

  afterEach(() => {
    vi.restoreAllMocks()
  })

  it('refreshes the schedule on DataChanged without clobbering an unsaved Settings edit', async () => {
    const wrapper = await createEditWrapper()
    await goToSettings(wrapper)

    const cronInput = wrapper.find('.cron-builder-stub')
    await cronInput.setValue('0 9 * * *')

    const callsBefore = mockApiClient.get.mock.calls.filter((c) => c[0] === '/schedules/1').length

    mockApiClient.get.mockImplementation((url: string) => {
      if (url === '/schedules/1')
        return Promise.resolve({ data: { ...mockSchedule, last_run_at: '2026-06-15T03:00:00Z' } })
      if (url === '/schedules/1/repos')
        return Promise.resolve({ data: [{ repo_id: 20, execution_order: 0, required: true }] })
      if (url === '/schedules/1/targets')
        return Promise.resolve({ data: [{ agent_id: mockSchedule.agent_id, execution_order: 0 }] })
      if (url === '/schedules/1/sources')
        return Promise.resolve({
          data: { backup_sources: ['/data'], backup_sources_per_agent: [] },
        })
      if (url === '/agents') return Promise.resolve({ data: mockAgents })
      if (url === '/repos') return Promise.resolve({ data: mockRepos })
      if (String(url).endsWith('/catch-up'))
        return Promise.resolve({ data: { hosts: [], repository_hosts: [] } })
      return Promise.resolve({ data: [] })
    })

    wsHandlers['DataChanged']?.({})
    await flushPromises()

    // The schedule row was re-fetched (this is what actually picks up a
    // manual/catch-up run's last_run_at bump)...
    const callsAfter = mockApiClient.get.mock.calls.filter((c) => c[0] === '/schedules/1').length
    expect(callsAfter).toBe(callsBefore + 1)
    // ...but the unsaved cron edit on the Settings tab must survive: DataChanged
    // must not repopulate the form the way a full loadData() would.
    expect((wrapper.find('.cron-builder-stub').element as HTMLInputElement).value).toBe('0 9 * * *')
  })

  it('logs and leaves the page working when the background schedule refresh fails', async () => {
    const wrapper = await createEditWrapper()

    mockApiClient.get.mockImplementation((url: string) => {
      if (url === '/schedules/1') return Promise.reject(new Error('boom'))
      if (url.endsWith('/reports')) return Promise.resolve({ data: { reports: [], total: 0 } })
      if (String(url).endsWith('/catch-up'))
        return Promise.resolve({ data: { hosts: [], repository_hosts: [] } })
      return Promise.resolve({ data: [] })
    })

    wsHandlers['DataChanged']?.({})
    await flushPromises()

    expect(logger.error).toHaveBeenCalledWith(
      'background schedule refresh failed',
      expect.any(Error),
    )
    // The last-good schedule stays on screen rather than the page blanking out.
    expect(wrapper.text()).toContain('human(0 2 * * *)')
  })

  async function createActiveBackupWrapper(): Promise<ReturnType<typeof renderWithPlugins>> {
    setupEditMode()
    const wrapper = renderWithPlugins(ScheduleDetailView, { props: { id: '1' } })
    await flushPromises()
    wsHandlers['BackupStarted']?.({
      hostname: 'web-server-01',
      agent_id: 10,
      target_name: 'server-daily',
      archive_name: null,
      schedule_id: 1,
      started_at: new Date().toISOString(),
    })
    await nextTick()
    return wrapper
  }

  const startedPayload = {
    hostname: 'web-server-01',
    agent_id: 10,
    target_name: 'server-daily',
    archive_name: null,
    schedule_id: 1,
    started_at: new Date().toISOString(),
  }

  it('BackupStarted with matching schedule_id shows the live progress card', async () => {
    const wrapper = await createEditWrapper()
    wsHandlers['BackupStarted']?.({
      hostname: 'web-server-01',
      agent_id: 10,
      target_name: 'server-daily',
      archive_name: 'server-daily-2026-06-26',
      schedule_id: 1,
      started_at: new Date().toISOString(),
    })
    await nextTick()

    expect(wrapper.find('.live-log-card').exists()).toBe(true)
    expect(wrapper.text()).toContain('Backup in progress')
  })

  it('BackupStarted with non-matching schedule_id does not activate progress card', async () => {
    const wrapper = await createEditWrapper()
    wsHandlers['BackupStarted']?.({ ...startedPayload, schedule_id: 999, archive_name: null })
    await nextTick()

    expect(wrapper.find('.live-log-card').exists()).toBe(false)
  })

  it('BackupStarted with null schedule_id and matching repo name activates progress card', async () => {
    const wrapper = await createEditWrapper()
    wsHandlers['BackupStarted']?.({ ...startedPayload, schedule_id: null, archive_name: null })
    await nextTick()

    expect(wrapper.find('.live-log-card').exists()).toBe(true)
  })

  it('resolves the live backup hostname to the agent display name, matching agentLabel', async () => {
    const wrapper = await createEditWrapper()
    wsHandlers['BackupStarted']?.(startedPayload)
    await nextTick()

    // mockAgents' id 10 has hostname 'web-server-01' and display_name 'Web Server' -
    // the badge must show the display name, not the raw WS hostname, so it lines up
    // with the name ScheduleOverviewTab's agentLabel(id) gives the same host.
    expect(wrapper.find('.live-log-card').text()).toContain('Web Server')
  })

  it('BackupCompleted with matching schedule_id hides the live progress card', async () => {
    const wrapper = await createActiveBackupWrapper()

    // The server carries the ids inside the report, not beside it.
    wsHandlers['BackupCompleted']?.({
      hostname: 'web-server-01',
      agent_id: 10,
      target_name: 'server-daily',
      report: { schedule_id: 1, repo_id: mockSchedule.repo_id },
    })
    await nextTick()

    expect(wrapper.find('.live-log-card').exists()).toBe(false)
  })

  it('BackupStopped hides the live progress card of a cancelled backup', async () => {
    const wrapper = await createActiveBackupWrapper()

    wsHandlers['BackupStopped']?.({
      hostname: 'web-server-01',
      agent_id: 10,
      target_name: 'server-daily',
      repo_id: mockSchedule.repo_id,
      schedule_id: 1,
    })
    await nextTick()

    expect(wrapper.find('.live-log-card').exists()).toBe(false)
  })

  it('BackupStopped without a schedule matches on the target repository', async () => {
    const wrapper = await createActiveBackupWrapper()

    wsHandlers['BackupStopped']?.({
      hostname: 'web-server-01',
      agent_id: 10,
      target_name: 'server-daily',
      repo_id: 999,
      schedule_id: null,
    })
    await nextTick()
    expect(wrapper.find('.live-log-card').exists()).toBe(true)

    wsHandlers['BackupStopped']?.({
      hostname: 'web-server-01',
      agent_id: 10,
      target_name: 'server-daily',
      repo_id: mockSchedule.repo_id,
      schedule_id: null,
    })
    await nextTick()
    expect(wrapper.find('.live-log-card').exists()).toBe(false)
  })

  /**
   * The bug this guards: the handler compared `target_name` against this
   * page's primary repository, so a completion on a secondary target never
   * matched and the card sat on "running" until a full reload.
   */
  it('BackupCompleted on a secondary target still hides the live progress card', async () => {
    const wrapper = await createActiveBackupWrapper()

    wsHandlers['BackupCompleted']?.({
      hostname: 'web-server-01',
      agent_id: 10,
      target_name: 'offsite-weekly',
      report: { schedule_id: 1, repo_id: 999 },
    })
    await nextTick()

    expect(wrapper.find('.live-log-card').exists()).toBe(false)
  })

  /**
   * The fallback for a completion that carries no schedule: the repository has
   * to be one this schedule writes to.
   */
  /**
   * The bug this guards: the page derived the primary from `repoTargets[0]`,
   * the first target *written*, while the server keeps `schedules.repo_id` on
   * the first target *required*. A list that writes a best-effort copy first
   * made the page name the wrong repository.
   */
  it('names the repository the server calls primary, not the first written', async () => {
    mockApiClient.get.mockImplementation((url: string) => {
      if (url === '/schedules/1') return Promise.resolve({ data: { ...mockSchedule, repo_id: 21 } })
      if (url === '/schedules/1/repos')
        return Promise.resolve({
          data: [
            { repo_id: 20, execution_order: 0, required: false },
            { repo_id: 21, execution_order: 1, required: true },
          ],
        })
      if (url === '/schedules/1/targets')
        return Promise.resolve({ data: [{ agent_id: mockSchedule.agent_id, execution_order: 0 }] })
      if (url === '/schedules/1/sources')
        return Promise.resolve({ data: { backup_sources: [], backup_sources_per_agent: [] } })
      if (url === '/schedules/1/reports')
        return Promise.resolve({ data: { reports: [], total: 0 } })
      if (url === '/agents') return Promise.resolve({ data: mockAgents })
      if (url === '/repos') return Promise.resolve({ data: mockRepos })
      if (String(url).endsWith('/catch-up'))
        return Promise.resolve({ data: { hosts: [], repository_hosts: [] } })
      return Promise.resolve({ data: [] })
    })
    const wrapper = renderWithPlugins(ScheduleDetailView, { props: { id: '1' } })
    await flushPromises()

    const overview = wrapper.findComponent({ name: 'ScheduleOverviewTab' })
    expect(overview.exists()).toBe(true)
    // repo 21 is required and second in write order; repo 20 is best effort
    // and written first. The server's primary is 21.
    expect(overview.props('repoName')).toBe('database-hourly')
  })

  it('BackupCompleted without a schedule matches on the target repository', async () => {
    const wrapper = await createActiveBackupWrapper()

    wsHandlers['BackupCompleted']?.({
      hostname: 'web-server-01',
      agent_id: 10,
      target_name: 'server-daily',
      report: { schedule_id: null, repo_id: mockSchedule.repo_id },
    })
    await nextTick()

    expect(wrapper.find('.live-log-card').exists()).toBe(false)
  })

  it('BackupCompleted without a schedule ignores a repository this one does not write to', async () => {
    const wrapper = await createActiveBackupWrapper()

    wsHandlers['BackupCompleted']?.({
      hostname: 'web-server-01',
      agent_id: 10,
      target_name: 'someone-elses-repo',
      report: { schedule_id: null, repo_id: 4242 },
    })
    await nextTick()

    expect(wrapper.find('.live-log-card').exists()).toBe(true)
  })

  /** Websocket input: a malformed message must be ignored, not thrown on. */
  it('BackupCompleted without a report is ignored', async () => {
    const wrapper = await createActiveBackupWrapper()

    expect(() =>
      wsHandlers['BackupCompleted']?.({
        hostname: 'web-server-01',
        agent_id: 10,
        target_name: 'server-daily',
      }),
    ).not.toThrow()
    await nextTick()

    expect(wrapper.find('.live-log-card').exists()).toBe(true)
  })

  it('BackupCompleted for another schedule leaves the card alone', async () => {
    const wrapper = await createActiveBackupWrapper()

    wsHandlers['BackupCompleted']?.({
      hostname: 'web-server-01',
      agent_id: 10,
      target_name: 'server-daily',
      report: { schedule_id: 2, repo_id: mockSchedule.repo_id },
    })
    await nextTick()

    expect(wrapper.find('.live-log-card').exists()).toBe(true)
  })

  it('BackupLog with matching schedule_id and archive_progress JSON updates progress data', async () => {
    const wrapper = await renderAndStartBackup()

    wsHandlers['BackupLog']?.({
      hostname: 'web-server-01',
      agent_id: 10,
      schedule_id: 1,
      repo_id: 20,
      line: JSON.stringify({
        type: 'archive_progress',
        nfiles: 1234,
        original_size: 5368709120,
        path: '/home/user/important.txt',
      }),
    })
    await nextTick()

    expect(wrapper.find('.live-log-empty').exists()).toBe(false)
    expect(wrapper.text()).toContain('1,234')
    expect(wrapper.text()).toContain('/home/user/important.txt')
  })

  it('replayed BackupLog updates a running backup after reload', async () => {
    setupEditModeWithReport({
      id: 1,
      status: 'started',
      started_at: '2026-06-27T10:00:00Z',
      agent_id: 10,
      original_size: 0,
    })
    const wrapper = renderWithPlugins(ScheduleDetailView, { props: { id: '1' } })
    await flushPromises()

    expect(wrapper.find('.live-log-card').exists()).toBe(true)
    expect(wrapper.find('.live-log-empty').exists()).toBe(true)

    wsHandlers['BackupLog']?.({
      hostname: 'web-server-01',
      agent_id: 10,
      schedule_id: 1,
      repo_id: 20,
      line: JSON.stringify({
        type: 'archive_progress',
        nfiles: 321,
        original_size: 4096,
        path: '/srv/data.tar',
      }),
    })
    await nextTick()

    expect(wrapper.find('.live-log-empty').exists()).toBe(false)
    expect(wrapper.text()).toContain('321')
    expect(wrapper.text()).toContain('/srv/data.tar')
  })

  it('BackupLog with wrong schedule_id does not update progress', async () => {
    const wrapper = await renderAndStartBackup()

    wsHandlers['BackupLog']?.({
      hostname: 'web-server-01',
      agent_id: 10,
      schedule_id: 999,
      repo_id: 20,
      line: JSON.stringify({
        type: 'archive_progress',
        nfiles: 1,
        original_size: 100,
        path: '/tmp/file',
      }),
    })
    await nextTick()

    expect(wrapper.find('.live-log-empty').exists()).toBe(true)
  })

  it('BackupLog with null schedule_id and matching repo_id updates progress', async () => {
    const wrapper = await renderAndStartBackup()

    wsHandlers['BackupLog']?.({
      hostname: 'web-server-01',
      agent_id: 10,
      schedule_id: null,
      repo_id: 20,
      line: JSON.stringify({
        type: 'archive_progress',
        nfiles: 500,
        original_size: 1073741824,
        path: '',
      }),
    })
    await nextTick()

    expect(wrapper.find('.live-log-empty').exists()).toBe(false)
    expect(wrapper.text()).toContain('500')
  })

  it('BackupLog with null schedule_id and wrong repo_id does not update progress', async () => {
    const wrapper = await renderAndStartBackup()

    wsHandlers['BackupLog']?.({
      hostname: 'web-server-01',
      agent_id: 10,
      schedule_id: null,
      repo_id: 999,
      line: JSON.stringify({
        type: 'archive_progress',
        nfiles: 100,
        original_size: 100,
        path: '/tmp/file',
      }),
    })
    await nextTick()

    expect(wrapper.find('.live-log-empty').exists()).toBe(true)
  })

  it('BackupLog with non-JSON line does not render raw log output', async () => {
    const wrapper = await renderAndStartBackup()

    wsHandlers['BackupLog']?.({
      hostname: 'web-server-01',
      agent_id: 10,
      schedule_id: 1,
      repo_id: 20,
      line: 'Creating archive server-daily-2026-06-26...',
    })
    await nextTick()

    expect(wrapper.find('.live-log-output').exists()).toBe(false)
    expect(wrapper.text()).not.toContain('Creating archive server-daily-2026-06-26...')
  })
})

describe('ScheduleDetailView - Backups tab', () => {
  beforeEach(() => {
    vi.clearAllMocks()
  })

  afterEach(() => {
    vi.restoreAllMocks()
  })

  function setupBackupWithReports(mockReports: unknown[]): void {
    // Reports name the repository they were written to; the tab lists only the
    // ones for the target it browses, so the fixtures carry the primary's id.
    const withRepo = mockReports.map((r) => ({
      repo_id: mockSchedule.repo_id,
      ...(r as Record<string, unknown>),
    }))
    mockApiClient.get.mockImplementation((url: string) => {
      if (url === '/schedules/1') return Promise.resolve({ data: mockSchedule })
      if (url === '/schedules/1/repos')
        return Promise.resolve({ data: [{ repo_id: 20, execution_order: 0, required: true }] })
      if (url === '/schedules/1/targets')
        return Promise.resolve({ data: [{ agent_id: mockSchedule.agent_id, execution_order: 0 }] })
      if (url === '/schedules/1/sources')
        return Promise.resolve({
          data: { backup_sources: ['/data'], backup_sources_per_agent: [] },
        })
      if (url === '/schedules/1/reports')
        return Promise.resolve({ data: { reports: withRepo, total: withRepo.length } })
      if (url === '/agents') return Promise.resolve({ data: mockAgents })
      if (url === '/repos') return Promise.resolve({ data: mockRepos })
      if (String(url).endsWith('/reports'))
        return Promise.resolve({ data: { reports: [], total: 0 } })
      if (String(url).endsWith('/catch-up'))
        return Promise.resolve({ data: { hosts: [], repository_hosts: [] } })
      return Promise.resolve({ data: [] })
    })
  }

  async function createBackupsWrapper(
    reports: unknown[],
  ): Promise<ReturnType<typeof renderWithPlugins>> {
    setupBackupWithReports(reports)
    const wrapper = renderWithPlugins(ScheduleDetailView, { props: { id: '1' } })
    await flushPromises()
    return wrapper
  }

  async function goToBackups(wrapper: ReturnType<typeof renderWithPlugins>): Promise<void> {
    await wrapper
      .findAll('.tab')
      .find((t) => t.text() === 'Backups')!
      .trigger('click')
    await flushPromises()
  }

  type Wrapper = ReturnType<typeof renderWithPlugins>

  /** The archive list's row for `name`, if listed. */
  function archiveRow(wrapper: Wrapper, name: string) {
    return wrapper
      .findAll('[data-testid="archive-row"]')
      .find((r) => r.get('.browser-row-title').text() === name)
  }

  /** Whether a row carries the "Deleting" marker of a queued borg delete. */
  function markedDeleting(wrapper: Wrapper, name: string): boolean {
    return archiveRow(wrapper, name)!.find('.archive-row-deleting').exists()
  }

  /**
   * Deletes an archive the way a reader does: opens it from the list, picks
   * Delete from the open archive's menu, and confirms.
   */
  async function deleteArchive(wrapper: Wrapper, name: string): Promise<void> {
    await archiveRow(wrapper, name)!.trigger('click')
    await flushPromises()
    await wrapper.get('.stub-delete-archive').trigger('click')
    await flushPromises()
    const confirm = document.body.querySelector<HTMLButtonElement>(
      '.modal-dialog button.btn-danger',
    )
    expect(confirm).not.toBeNull()
    confirm!.click()
    await flushPromises()
  }

  it('shows Backups tab button for backup-type schedule in edit mode', async () => {
    const wrapper = await createBackupsWrapper([])

    const tabs = wrapper.findAll('.tab')
    expect(tabs.some((t) => t.text() === 'Backups')).toBe(true)
  })

  it('does NOT show Backups tab button for check-type schedule', async () => {
    mockApiClient.get.mockImplementation((url: string) => {
      if (url === '/schedules/2') return Promise.resolve({ data: mockCheckSchedule })
      if (url === '/schedules/2/repos')
        return Promise.resolve({ data: [{ repo_id: 20, execution_order: 0, required: true }] })
      if (url === '/schedules/2/targets')
        return Promise.resolve({
          data: [{ agent_id: mockCheckSchedule.agent_id, execution_order: 0 }],
        })
      if (url === '/schedules/2/sources')
        return Promise.resolve({ data: { backup_sources: [], backup_sources_per_agent: [] } })
      if (url === '/agents') return Promise.resolve({ data: mockAgents })
      if (url === '/repos') return Promise.resolve({ data: mockRepos })
      if (String(url).endsWith('/reports'))
        return Promise.resolve({ data: { reports: [], total: 0 } })
      if (String(url).endsWith('/catch-up'))
        return Promise.resolve({ data: { hosts: [], repository_hosts: [] } })
      return Promise.resolve({ data: [] })
    })
    const wrapper = renderWithPlugins(ScheduleDetailView, { props: { id: '2' } })
    await flushPromises()

    const tabs = wrapper.findAll('.tab')
    expect(tabs.some((t) => t.text() === 'Backups')).toBe(false)
  })

  it('shows empty state when no reports have archive_name', async () => {
    const wrapper = await createBackupsWrapper([
      {
        id: 1,
        status: 'success',
        archive_name: null,
        started_at: '2026-06-01T02:00:00Z',
        original_size: 100,
        agent_id: 10,
      },
    ])

    await goToBackups(wrapper)

    expect(wrapper.text()).toContain('No backup archives found')
  })

  it('shows archive rows when reports have archive_name', async () => {
    const wrapper = await createBackupsWrapper([
      {
        id: 1,
        status: 'success',
        archive_name: 'test-archive-2026-06-02',
        started_at: '2026-06-02T02:00:00Z',
        original_size: 500,
        agent_id: 10,
        hostname: 'web-server-01',
      },
      {
        id: 2,
        status: 'success',
        archive_name: 'test-archive-2026-06-01',
        started_at: '2026-06-01T02:00:00Z',
        original_size: 400,
        agent_id: 10,
        hostname: 'web-server-01',
      },
      {
        id: 3,
        status: 'success',
        archive_name: null,
        started_at: '2026-06-01T03:00:00Z',
        original_size: 200,
        agent_id: 10,
        hostname: 'web-server-01',
      },
    ])

    await goToBackups(wrapper)

    const texts = wrapper.text()
    expect(texts).toContain('test-archive-2026-06-02')
    expect(texts).toContain('test-archive-2026-06-01')
    expect(texts.indexOf('test-archive-2026-06-02')).toBeLessThan(
      texts.indexOf('test-archive-2026-06-01'),
    )
    expect(texts).not.toContain('No backup archives found')
  })

  it('clicking an archive row selects it and shows file browser', async () => {
    const wrapper = await createBackupsWrapper([
      {
        id: 1,
        status: 'success',
        archive_name: 'test-archive-2026-06-01',
        started_at: '2026-06-01T02:00:00Z',
        original_size: 500,
        agent_id: 10,
        hostname: 'web-server-01',
      },
    ])

    await goToBackups(wrapper)

    const browser = () => wrapper.findComponent('.archive-file-browser-stub')
    expect(browser().props('archive')).toBeNull()
    await archiveRow(wrapper, 'test-archive-2026-06-01')!.trigger('click')
    await flushPromises()

    const row = archiveRow(wrapper, 'test-archive-2026-06-01')!
    expect(row.attributes('aria-current')).toBe('true')
    expect(row.classes()).toContain('browser-row--selected')
    expect((browser().props('archive') as { name: string }).name).toBe('test-archive-2026-06-01')
    expect(browser().props('repoId')).toBe(20)
  })

  it('releases a row whose borg delete failed, once the repo queue goes idle', async () => {
    // Deleting is new on this tab. Without the repo-idle event wired through,
    // a delete that borg accepted and then failed left the archive in the list
    // with its row stuck on "Deleting" until a full page reload: the archive is
    // still present, so neither ArchiveDeleted nor the DataChanged prune ever
    // covers it.
    setupBackupWithReports([
      {
        id: 1,
        status: 'success',
        archive_name: 'test-archive-2026-06-01',
        started_at: '2026-06-01T02:00:00Z',
        original_size: 500,
        deduplicated_size: 200,
        agent_id: 10,
        hostname: 'web-server-01',
      },
    ])
    mockApiClient.delete.mockResolvedValue({
      data: { success: true, archive_name: 'test-archive-2026-06-01' },
    })

    const wrapper = renderWithPlugins(ScheduleDetailView, {
      props: { id: '1' },
      storeState: { auth: { user: { role: 'admin' } } },
    })
    await flushPromises()
    await goToBackups(wrapper)

    await deleteArchive(wrapper, 'test-archive-2026-06-01')
    expect(mockApiClient.delete).toHaveBeenCalled()
    expect(markedDeleting(wrapper, 'test-archive-2026-06-01')).toBe(true)

    // borg failed, so the archive is still listed - but the repository's
    // operation queue has drained, which means the delete is over either way.
    wsHandlers['RepoOpChanged']?.({ repo_id: 20, op: null })
    await flushPromises()

    expect(markedDeleting(wrapper, 'test-archive-2026-06-01')).toBe(false)
    expect(wrapper.find('.archive-row-deleting').exists()).toBe(false)
  })

  // The same failed-delete recovery, but against a secondary target. The view
  // matches these events on a repo id, and reading the schedule's *primary*
  // one filtered out every event for the secondary target's copies - leaving
  // the row stuck on "Deleting..." until a page reload.
  it("clears a failed delete marker on the secondary target's copy", async () => {
    mockApiClient.get.mockImplementation((url: string) => {
      if (url === '/schedules/1') return Promise.resolve({ data: mockSchedule })
      if (url === '/schedules/1/repos')
        return Promise.resolve({
          data: [
            { repo_id: 20, execution_order: 0, required: true },
            { repo_id: 21, execution_order: 1, required: false },
          ],
        })
      if (url === '/schedules/1/targets')
        return Promise.resolve({ data: [{ agent_id: mockSchedule.agent_id, execution_order: 0 }] })
      if (url === '/schedules/1/sources')
        return Promise.resolve({
          data: { backup_sources: ['/data'], backup_sources_per_agent: [] },
        })
      if (url === '/schedules/1/reports')
        return Promise.resolve({
          data: {
            reports: [
              {
                id: 1,
                repo_id: 20,
                status: 'success',
                archive_name: 'on-primary',
                started_at: '2026-06-01T02:00:00Z',
                original_size: 500,
                deduplicated_size: 200,
                agent_id: 10,
                hostname: 'web-server-01',
              },
              {
                id: 2,
                repo_id: 21,
                status: 'success',
                archive_name: 'on-offsite',
                started_at: '2026-06-01T02:05:00Z',
                original_size: 500,
                deduplicated_size: 200,
                agent_id: 10,
                hostname: 'web-server-01',
              },
            ],
            total: 2,
          },
        })
      if (url === '/agents') return Promise.resolve({ data: mockAgents })
      if (url === '/repos') return Promise.resolve({ data: mockRepos })
      if (String(url).endsWith('/reports'))
        return Promise.resolve({ data: { reports: [], total: 0 } })
      if (String(url).endsWith('/catch-up'))
        return Promise.resolve({ data: { hosts: [], repository_hosts: [] } })
      return Promise.resolve({ data: [] })
    })
    mockApiClient.delete.mockResolvedValue({
      data: { success: true, archive_name: 'on-offsite' },
    })

    const wrapper = renderWithPlugins(ScheduleDetailView, {
      props: { id: '1' },
      storeState: { auth: { user: { role: 'admin' } } },
    })
    await flushPromises()
    await goToBackups(wrapper)

    // Both targets' archives are one list; the offsite copy is its own row.
    expect(archiveRow(wrapper, 'on-offsite')).toBeDefined()
    expect(archiveRow(wrapper, 'on-primary')).toBeDefined()

    await deleteArchive(wrapper, 'on-offsite')
    expect(markedDeleting(wrapper, 'on-offsite')).toBe(true)

    // The queue drained for the secondary target, not for the primary.
    wsHandlers['RepoOpChanged']?.({ repo_id: 21, op: null })
    await flushPromises()

    expect(markedDeleting(wrapper, 'on-offsite')).toBe(false)
    expect(wrapper.find('.archive-row-deleting').exists()).toBe(false)
  })

  // The target list is fetched separately from the schedule itself, so it is
  // empty both while that request is still in flight and for as long as it
  // yields nothing. Matching deletion events against an empty list would drop
  // every one of them - including the repo-idle event that releases a failed
  // delete - so the schedule's own repository stands in until targets arrive.
  it('routes deletion events by the schedule repository while no targets are known', async () => {
    setupBackupWithReports([
      {
        id: 1,
        status: 'success',
        archive_name: 'test-archive-2026-06-01',
        started_at: '2026-06-01T02:00:00Z',
        original_size: 500,
        deduplicated_size: 200,
        agent_id: 10,
        hostname: 'web-server-01',
      },
    ])
    const withTargets = mockApiClient.get.getMockImplementation()!
    mockApiClient.get.mockImplementation((url: string) =>
      url === '/schedules/1/repos' ? Promise.resolve({ data: [] }) : withTargets(url),
    )
    mockApiClient.delete.mockResolvedValue({
      data: { success: true, archive_name: 'test-archive-2026-06-01' },
    })

    const wrapper = renderWithPlugins(ScheduleDetailView, {
      props: { id: '1' },
      storeState: { auth: { user: { role: 'admin' } } },
    })
    await flushPromises()
    await goToBackups(wrapper)

    await deleteArchive(wrapper, 'test-archive-2026-06-01')
    expect(markedDeleting(wrapper, 'test-archive-2026-06-01')).toBe(true)

    wsHandlers['RepoOpChanged']?.({ repo_id: mockSchedule.repo_id, op: null })
    await flushPromises()

    expect(markedDeleting(wrapper, 'test-archive-2026-06-01')).toBe(false)
  })

  it('refetches the schedule reports when the server reports data changed', async () => {
    const wrapper = await createBackupsWrapper([
      {
        id: 1,
        status: 'success',
        archive_name: 'test-archive-2026-06-01',
        started_at: '2026-06-01T02:00:00Z',
        original_size: 500,
        agent_id: 10,
        hostname: 'web-server-01',
      },
    ])
    await goToBackups(wrapper)

    const before = mockApiClient.get.mock.calls.filter((c) =>
      String(c[0]).includes('/reports'),
    ).length

    wsHandlers['DataChanged']?.({})
    await flushPromises()

    const after = mockApiClient.get.mock.calls.filter((c) =>
      String(c[0]).includes('/reports'),
    ).length
    // loadReports() now fetches the report list and the unbounded failed
    // count in parallel, so one refetch is two "/reports"-matching calls.
    expect(after).toBe(before + 2)
  })

  // Regression test: a run dispatched elsewhere (a cron firing, another
  // session's Run now) never touches this page directly - the server's
  // DataChanged broadcast (sent on every backup start and completion) is the
  // only signal it gets, and it must reach the Overview's Recent runs too, not
  // just the Backups tab this describe block otherwise exercises.
  it("picks up a new run on the Overview's Recent runs from a DataChanged event without user action", async () => {
    const report = {
      id: 1,
      status: 'success',
      archive_name: 'test-archive-2026-06-01',
      started_at: '2026-06-01T02:00:00Z',
      finished_at: '2026-06-01T02:05:00Z',
      original_size: 500,
      agent_id: 10,
      hostname: 'web-server-01',
    }
    const wrapper = await createBackupsWrapper([report])
    expect(wrapper.findAll('.run-pill')).toHaveLength(1)

    const withNewReport = [
      report,
      {
        ...report,
        id: 2,
        archive_name: 'test-archive-2026-06-02',
        started_at: '2026-06-02T02:00:00Z',
      },
    ]
    setupBackupWithReports(withNewReport)

    wsHandlers['DataChanged']?.({})
    await flushPromises()

    expect(wrapper.findAll('.run-pill')).toHaveLength(2)
  })

  // The count backs a menu badge, not the page itself - a failure fetching
  // it during a refresh must not break the report list refresh alongside it
  // (regression: it used to sit inside the same Promise.all as the report
  // list, so a rejection there took the whole refresh down with it).
  it('logs and keeps the report list refresh working when the count fetch fails', async () => {
    // Re-mocked below as the refresh payload, so it carries its repository the
    // way the API's own rows do.
    const report = {
      id: 1,
      status: 'success',
      archive_name: 'test-archive-2026-06-01',
      started_at: '2026-06-01T02:00:00Z',
      original_size: 500,
      agent_id: 10,
      hostname: 'web-server-01',
      repo_id: mockSchedule.repo_id,
    }
    const wrapper = await createBackupsWrapper([report])
    await goToBackups(wrapper)

    mockApiClient.get.mockImplementation((url: string) => {
      if (url === '/schedules/1') return Promise.resolve({ data: mockSchedule })
      if (url === '/schedules/1/reports/failed/count') return Promise.reject(new Error('boom'))
      if (url === '/schedules/1/reports')
        return Promise.resolve({ data: { reports: [report], total: 1 } })
      if (String(url).endsWith('/reports'))
        return Promise.resolve({ data: { reports: [], total: 0 } })
      if (String(url).endsWith('/catch-up'))
        return Promise.resolve({ data: { hosts: [], repository_hosts: [] } })
      return Promise.resolve({ data: [] })
    })

    wsHandlers['DataChanged']?.({})
    await flushPromises()

    expect(logger.error).toHaveBeenCalledWith(
      'countFailedScheduleReports failed',
      expect.any(Error),
    )
    expect(wrapper.text()).toContain('test-archive-2026-06-01')
  })

  it('releases the row the server names as finished deleting', async () => {
    setupBackupWithReports([
      {
        id: 1,
        status: 'success',
        archive_name: 'test-archive-2026-06-01',
        started_at: '2026-06-01T02:00:00Z',
        original_size: 500,
        deduplicated_size: 200,
        agent_id: 10,
        hostname: 'web-server-01',
      },
    ])
    mockApiClient.delete.mockResolvedValue({
      data: { success: true, archive_name: 'test-archive-2026-06-01' },
    })

    const wrapper = renderWithPlugins(ScheduleDetailView, {
      props: { id: '1' },
      storeState: { auth: { user: { role: 'admin' } } },
    })
    await flushPromises()
    await goToBackups(wrapper)

    await deleteArchive(wrapper, 'test-archive-2026-06-01')
    expect(markedDeleting(wrapper, 'test-archive-2026-06-01')).toBe(true)

    // The server names exactly which archive finished, so the marker goes
    // without waiting for a refetch to notice the row is gone.
    wsHandlers['ArchiveDeleted']?.({ repo_id: 20, archive_name: 'test-archive-2026-06-01' })
    await flushPromises()

    expect(wrapper.find('.archive-row-deleting').exists()).toBe(false)
  })

  it('hides save bar on Backups tab', async () => {
    const wrapper = await createBackupsWrapper([
      {
        id: 1,
        status: 'success',
        archive_name: 'test-archive-2026-06-01',
        started_at: '2026-06-01T02:00:00Z',
        original_size: 500,
        agent_id: 10,
        hostname: 'web-server-01',
      },
    ])

    await goToBackups(wrapper)

    expect(wrapper.find('.save-bar').exists()).toBe(false)
  })

  it('resets selected archive when schedule id changes', async () => {
    setupEditMode()
    const wrapper = renderWithPlugins(ScheduleDetailView, { props: { id: '1' } })
    await flushPromises()

    const vm = wrapper.vm as { selectedBackupReport: { id: number; archive_name: string } | null }
    vm.selectedBackupReport = { id: 1, archive_name: 'test-archive' }
    await nextTick()
    expect(vm.selectedBackupReport).not.toBeNull()

    setupEditMode({ ...mockSchedule, id: 2 })
    await wrapper.setProps({ id: '2' })
    await flushPromises()

    expect(vm.selectedBackupReport).toBeNull()
  })
})

describe('ScheduleDetailView - header actions', () => {
  beforeEach(() => {
    vi.clearAllMocks()
  })

  afterEach(() => {
    vi.restoreAllMocks()
  })

  async function openMenu(wrapper: ReturnType<typeof renderWithPlugins>): Promise<void> {
    await wrapper.find('.overflow-toggle').trigger('click')
    await flushPromises()
  }

  it('reaches the delete confirmation through the header overflow menu', async () => {
    const wrapper = await createEditWrapper()
    await openMenu(wrapper)

    const deleteItem = wrapper
      .findAll('.overflow-menu-item')
      .find((i) => i.text() === 'Delete schedule')
    expect(deleteItem).toBeTruthy()
    await deleteItem!.trigger('click')
    await flushPromises()

    expect(openModals(wrapper)).toHaveLength(1)
    expect(wrapper.text()).toContain('This action cannot be undone.')
  })

  it('has no Logs item in the overflow menu - the run history is in the Activity log', async () => {
    const wrapper = await createEditWrapper()
    await openMenu(wrapper)

    expect(wrapper.findAll('.overflow-menu-item').some((i) => i.text() === 'Logs')).toBe(false)
  })

  it("shows a failed run in the Overview's run detail", async () => {
    setupEditModeWithReport({
      id: 1,
      status: 'failed',
      finished_at: '2026-06-01T02:00:00Z',
      agent_id: 10,
      error_message: 'Connection refused',
    })
    const wrapper = renderWithPlugins(ScheduleDetailView, { props: { id: '1' } })
    await flushPromises()

    // No Logs tab: the run is read from the Overview, its output in the Activity log.
    expect(wrapper.findAll('button.tab').some((t) => t.text().startsWith('Logs'))).toBe(false)
    const row = wrapper.find('.run-detail .log-row')
    expect(row.exists()).toBe(true)
    expect(row.find('.log-row-dot').classes()).toContain('status-dot--danger')
    expect(row.text()).toContain('Connection refused')
  })
})

describe('ScheduleDetailView - delete confirmation', () => {
  beforeEach(() => {
    vi.clearAllMocks()
  })

  async function openDeleteDialog(): Promise<ReturnType<typeof renderWithPlugins>> {
    const wrapper = await createEditWrapper()
    await wrapper.find('.overflow-toggle').trigger('click')
    await wrapper
      .findAll('.overflow-menu-item')
      .find((b) => b.text().trim() === 'Delete schedule')!
      .trigger('click')
    await flushPromises()
    return wrapper
  }

  it('names what is about to be lost before deleting', async () => {
    const wrapper = await openDeleteDialog()

    expect(mockApiClient.delete).not.toHaveBeenCalled()
    expect(wrapper.text()).toContain('All associated backup reports will also be removed.')
    expect(wrapper.text()).toContain('This action cannot be undone.')
  })

  it('deletes the schedule on confirmation', async () => {
    mockApiClient.delete.mockResolvedValue({ data: {} })
    const wrapper = await openDeleteDialog()

    await wrapper
      .findAll('.modal-footer button')
      .find((b) => b.text().trim() === 'Delete schedule')!
      .trigger('click')
    await flushPromises()

    expect(mockApiClient.delete).toHaveBeenCalledWith('/schedules/1')
  })

  it('reports a failed delete and closes the dialog', async () => {
    mockApiClient.delete.mockRejectedValue(new Error('schedule running'))
    const wrapper = await openDeleteDialog()

    await wrapper
      .findAll('.modal-footer button')
      .find((b) => b.text().trim() === 'Delete schedule')!
      .trigger('click')
    await flushPromises()

    expect(wrapper.find('.state-error, .form-error, .error-banner').exists()).toBe(true)
    expect(openModals(wrapper)).toHaveLength(0)
  })

  // Deleting takes every backup report with it, so both ways out of the
  // confirmation have to leave the schedule alone.
  it.each([
    [
      'Cancel',
      async (w: ReturnType<typeof renderWithPlugins>): Promise<void> => {
        await w
          .findAll('.modal-footer button')
          .find((b) => b.text().trim() === 'Cancel')!
          .trigger('click')
        await flushPromises()
      },
    ],
    ['a dismissal', dismissModal],
  ])('backs out of the delete on %s', async (_how, close) => {
    const wrapper = await openDeleteDialog()

    await close(wrapper)

    expect(mockApiClient.delete).not.toHaveBeenCalled()
    expect(openModals(wrapper)).toHaveLength(0)
  })
})

// A failed run has no archive behind it, so clearing it out is safe - the
// server (not this component) is the source of truth for who may do it,
// same as the pre-existing Delete-schedule flow above.
describe('ScheduleDetailView - clean up failed backups', () => {
  beforeEach(() => {
    vi.clearAllMocks()
  })

  async function openMenu(wrapper: ReturnType<typeof renderWithPlugins>): Promise<void> {
    await wrapper.find('.overflow-toggle').trigger('click')
    await flushPromises()
  }

  async function createAdminWrapperWithFailedReport(): Promise<
    ReturnType<typeof renderWithPlugins>
  > {
    setupEditModeWithReport({ id: 1, status: 'failed', started_at: '2026-06-01T02:00:00Z' })
    const wrapper = renderWithPlugins(ScheduleDetailView, {
      props: { id: '1' },
      storeState: { auth: { user: { role: 'admin' } } },
    })
    await flushPromises()
    return wrapper
  }

  it('is omitted when nothing has failed', async () => {
    setupEditMode()
    const wrapper = renderWithPlugins(ScheduleDetailView, {
      props: { id: '1' },
      storeState: { auth: { user: { role: 'admin' } } },
    })
    await flushPromises()
    await openMenu(wrapper)

    expect(
      wrapper.findAll('.overflow-menu-item').some((i) => i.text().startsWith('Clean up failed')),
    ).toBe(false)
  })

  it('reaches the confirmation through the header overflow menu', async () => {
    const wrapper = await createAdminWrapperWithFailedReport()
    await openMenu(wrapper)

    const cleanItem = wrapper
      .findAll('.overflow-menu-item')
      .find((i) => i.text() === 'Clean up failed backups (1)')
    expect(cleanItem).toBeTruthy()
    await cleanItem!.trigger('click')
    await flushPromises()

    expect(openModals(wrapper)).toHaveLength(1)
    expect(wrapper.text()).toContain('This action cannot be undone.')
  })

  it('closes the dialog without deleting when Cancel is clicked', async () => {
    const wrapper = await createAdminWrapperWithFailedReport()
    await openMenu(wrapper)
    await wrapper
      .findAll('.overflow-menu-item')
      .find((i) => i.text() === 'Clean up failed backups (1)')!
      .trigger('click')
    await flushPromises()

    await wrapper
      .findAll('.modal-footer button')
      .find((b) => b.text().trim() === 'Cancel')!
      .trigger('click')
    await flushPromises()

    expect(mockApiClient.delete).not.toHaveBeenCalled()
    expect(openModals(wrapper)).toHaveLength(0)
  })

  it('closes the dialog without deleting on dismissal', async () => {
    const wrapper = await createAdminWrapperWithFailedReport()
    await openMenu(wrapper)
    await wrapper
      .findAll('.overflow-menu-item')
      .find((i) => i.text() === 'Clean up failed backups (1)')!
      .trigger('click')
    await flushPromises()

    await dismissModal(wrapper)

    expect(mockApiClient.delete).not.toHaveBeenCalled()
    expect(openModals(wrapper)).toHaveLength(0)
  })

  it('deletes the failed reports on confirmation', async () => {
    mockApiClient.delete.mockResolvedValue({ data: { deleted: 1 } })
    const wrapper = await createAdminWrapperWithFailedReport()
    await openMenu(wrapper)
    await wrapper
      .findAll('.overflow-menu-item')
      .find((i) => i.text() === 'Clean up failed backups (1)')!
      .trigger('click')
    await flushPromises()

    await wrapper
      .findAll('.modal-footer button')
      .find((b) => b.text().trim() === 'Delete failed reports')!
      .trigger('click')
    await flushPromises()

    expect(mockApiClient.delete).toHaveBeenCalledWith('/schedules/1/reports/failed')
    expect(openModals(wrapper)).toHaveLength(0)
  })

  it('reports a failure and leaves the dialog open', async () => {
    mockApiClient.delete.mockRejectedValue(new Error('locked'))
    const wrapper = await createAdminWrapperWithFailedReport()
    await openMenu(wrapper)
    await wrapper
      .findAll('.overflow-menu-item')
      .find((i) => i.text() === 'Clean up failed backups (1)')!
      .trigger('click')
    await flushPromises()

    await wrapper
      .findAll('.modal-footer button')
      .find((b) => b.text().trim() === 'Delete failed reports')!
      .trigger('click')
    await flushPromises()

    expect(openModals(wrapper)).toHaveLength(1)
  })
})

describe('ScheduleDetailView - per-agent overrides', () => {
  beforeEach(() => {
    vi.clearAllMocks()
  })

  const TWO_TARGETS = [
    { agent_id: 10, execution_order: 0 },
    { agent_id: 11, execution_order: 1 },
  ]

  function setupWithSources(sources: Record<string, unknown>): void {
    mockApiClient.get.mockImplementation((url: string) => {
      if (url === '/schedules/1') return Promise.resolve({ data: mockSchedule })
      if (url === '/schedules/1/repos')
        return Promise.resolve({ data: [{ repo_id: 20, execution_order: 0, required: true }] })
      if (url === '/schedules/1/targets') return Promise.resolve({ data: TWO_TARGETS })
      if (url === '/schedules/1/sources') return Promise.resolve({ data: sources })
      if (url === '/agents') return Promise.resolve({ data: mockAgents })
      if (url === '/repos') return Promise.resolve({ data: mockRepos })
      if (String(url).endsWith('/reports'))
        return Promise.resolve({ data: { reports: [], total: 0 } })
      if (String(url).endsWith('/catch-up'))
        return Promise.resolve({ data: { hosts: [], repository_hosts: [] } })
      return Promise.resolve({ data: [] })
    })
  }

  async function renderAdvanced(
    sources: Record<string, unknown>,
  ): Promise<ReturnType<typeof renderWithPlugins>> {
    setupWithSources(sources)
    mockApiClient.put.mockResolvedValue({ data: mockSchedule })
    const wrapper = renderWithPlugins(ScheduleDetailView, { props: { id: '1' } })
    await flushPromises()
    await goToSettings(wrapper)
    await goToSection(wrapper, 'Advanced')
    return wrapper
  }

  async function save(wrapper: ReturnType<typeof renderWithPlugins>): Promise<void> {
    await wrapper
      .findAll('button')
      .find((b) => b.text() === 'Save changes')!
      .trigger('click')
    await flushPromises()
  }

  /** Settings › Sources of a schedule that sets its own files. */
  async function renderOwnFiles(
    sources: Record<string, unknown>,
  ): Promise<ReturnType<typeof renderWithPlugins>> {
    setupWithSources(sources)
    const fallback = mockApiClient.get.getMockImplementation()!
    mockApiClient.get.mockImplementation((url: string) =>
      url === '/schedules/1'
        ? Promise.resolve({ data: { ...mockSchedule, files_mode: 'own' } })
        : fallback(url),
    )
    mockApiClient.put.mockResolvedValue({ data: { ...mockSchedule, files_mode: 'own' } })
    const wrapper = renderWithPlugins(ScheduleDetailView, { props: { id: '1' } })
    await flushPromises()
    await goToSettings(wrapper)
    await goToSection(wrapper, 'Sources')
    return wrapper
  }

  it("reopens on the schedule's files mode and host-commands choice and sends them back", async () => {
    setupWithSources({ backup_sources: [], backup_sources_per_agent: [] })
    const fallback = mockApiClient.get.getMockImplementation()!
    mockApiClient.get.mockImplementation((url: string) =>
      url === '/schedules/1'
        ? Promise.resolve({
            // Reading no files, it has to take something else.
            data: {
              ...mockSchedule,
              files_mode: 'off',
              run_host_commands: false,
              database_backup_enabled: true,
            },
          })
        : fallback(url),
    )
    mockApiClient.put.mockResolvedValue({ data: mockSchedule })
    const wrapper = renderWithPlugins(ScheduleDetailView, { props: { id: '1' } })
    await flushPromises()
    await goToSettings(wrapper)
    await goToSection(wrapper, 'Sources')

    const files = wrapper.findAll('[role="radiogroup"][aria-label="Files"] button')
    expect(files.find((b) => b.attributes('aria-checked') === 'true')!.text()).toBe('Off')

    await save(wrapper)
    expect(mockApiClient.put).toHaveBeenCalledWith(
      '/schedules/1',
      expect.objectContaining({ files_mode: 'off', run_host_commands: false }),
    )
  })

  // Saved per-host paths win over the shared ones, so turning the split off
  // has to delete them; a schedule that never split its paths sends none.
  it('deletes the saved per-host paths when the split is turned off', async () => {
    setupWithSources({
      backup_sources: [],
      backup_sources_per_agent: [{ agent_id: 10, paths: ['/per/host'] }],
    })
    mockApiClient.put.mockResolvedValue({ data: mockSchedule })
    const wrapper = renderWithPlugins(ScheduleDetailView, { props: { id: '1' } })
    await flushPromises()
    const vm = wrapper.vm as unknown as {
      save: () => Promise<void>
      usePerHostPaths: boolean
      form: { files_mode: string; backup_sources: string }
    }
    expect(vm.usePerHostPaths).toBe(true)

    vm.form.files_mode = 'own'
    vm.usePerHostPaths = false
    vm.form.backup_sources = '/shared'
    await vm.save()
    await flushPromises()

    const payload = mockApiClient.put.mock.calls[0][1] as Record<string, unknown>
    expect(payload.backup_sources).toEqual(['/shared'])
    expect(payload.backup_sources_per_agent).toEqual([])

    // Once deleted, a later save has nothing left to delete.
    await vm.save()
    await flushPromises()
    const next = mockApiClient.put.mock.calls[1][1] as Record<string, unknown>
    expect(next.backup_sources_per_agent).toBeUndefined()
  })

  // Per-host excludes, includes, patterns and commands can no longer be set
  // one host at a time; a schedule that still has them shows which hosts,
  // and "Use the shared values" deletes them on the next save.
  it('deletes the per-host values once the shared ones are chosen', async () => {
    const wrapper = await renderOwnFiles({
      backup_sources: ['/data'],
      backup_sources_per_agent: [],
      exclude_patterns_per_agent: [
        { agent_id: 10, raw_text: '*.cache' },
        { agent_id: 11, raw_text: '*.tmp' },
      ],
    })
    const notice = wrapper.get('[data-testid="per-host-file-values"]')
    expect(notice.text()).toContain('Web Server (excludes)')

    await notice
      .findAll('button')
      .find((b) => b.text() === 'Use the shared values')!
      .trigger('click')
    expect(wrapper.find('[data-testid="per-host-file-values"]').exists()).toBe(false)
    await save(wrapper)

    expect(mockApiClient.put).toHaveBeenCalledWith(
      '/schedules/1',
      expect.objectContaining({
        exclude_patterns_per_agent: [],
        include_patterns_per_agent: [],
        file_change_patterns_per_agent: [],
        commands_per_agent: [],
      }),
    )
  })

  // A schedule saved with per-agent excludes has to come back in per-agent
  // mode: reopening it in shared mode would silently flatten every host's
  // list into one on the next save.
  it('reopens in per-agent mode and sends the excludes back per agent', async () => {
    const wrapper = await renderAdvanced({
      backup_sources: [],
      backup_sources_per_agent: [
        { agent_id: 10, paths: ['/srv'] },
        { agent_id: 11, paths: ['/var'] },
      ],
      exclude_patterns_per_agent: [
        { agent_id: 10, raw_text: '*.cache' },
        { agent_id: 11, raw_text: '*.tmp' },
      ],
    })

    await save(wrapper)

    expect(mockApiClient.put).toHaveBeenCalledWith(
      '/schedules/1',
      expect.objectContaining({
        exclude_patterns_raw: '',
        exclude_patterns_per_agent: [
          { agent_id: 10, raw_text: '*.cache' },
          { agent_id: 11, raw_text: '*.tmp' },
        ],
        backup_sources_per_agent: [
          { agent_id: 10, paths: ['/srv'] },
          { agent_id: 11, paths: ['/var'] },
        ],
      }),
    )
  })

  // Mirrors the exclude-patterns case above: include patterns get the same
  // per-agent-override reopen/round-trip behavior.
  it('reopens in per-agent mode and sends the includes back per agent', async () => {
    const wrapper = await renderAdvanced({
      backup_sources: [],
      backup_sources_per_agent: [
        { agent_id: 10, paths: ['/srv'] },
        { agent_id: 11, paths: ['/var'] },
      ],
      include_patterns_per_agent: [
        { agent_id: 10, raw_text: '/srv/keep' },
        { agent_id: 11, raw_text: '/var/keep' },
      ],
    })

    await save(wrapper)

    expect(mockApiClient.put).toHaveBeenCalledWith(
      '/schedules/1',
      expect.objectContaining({
        include_patterns_raw: '',
        include_patterns_per_agent: [
          { agent_id: 10, raw_text: '/srv/keep' },
          { agent_id: 11, raw_text: '/var/keep' },
        ],
        backup_sources_per_agent: [
          { agent_id: 10, paths: ['/srv'] },
          { agent_id: 11, paths: ['/var'] },
        ],
      }),
    )
  })

  it('reopens in per-agent mode and sends the file change patterns back per agent', async () => {
    const wrapper = await renderAdvanced({
      backup_sources: ['/data'],
      backup_sources_per_agent: [],
      file_change_patterns_per_agent: [
        { agent_id: 10, raw_text: '/data/wal/** ignore' },
        { agent_id: 11, raw_text: '/var/log/** warn' },
      ],
    })

    await save(wrapper)

    expect(mockApiClient.put).toHaveBeenCalledWith(
      '/schedules/1',
      expect.objectContaining({
        file_change_patterns_raw: '',
        file_change_patterns_per_agent: [
          { agent_id: 10, raw_text: '/data/wal/** ignore' },
          { agent_id: 11, raw_text: '/var/log/** warn' },
        ],
      }),
    )
  })

  it('reopens in per-agent mode and sends both hook command lists back per agent', async () => {
    const wrapper = await renderAdvanced({
      backup_sources: ['/data'],
      backup_sources_per_agent: [],
      commands_per_agent: [
        {
          agent_id: 10,
          pre_backup_commands: [hookCommand('stop-app')],
          post_backup_commands: [hookCommand('start-app')],
        },
        { agent_id: 11, pre_backup_commands: [], post_backup_commands: [] },
      ],
    })

    await save(wrapper)

    expect(mockApiClient.put).toHaveBeenCalledWith(
      '/schedules/1',
      expect.objectContaining({
        commands_per_agent: [
          {
            agent_id: 10,
            pre_backup_commands: [hookCommand('stop-app')],
            post_backup_commands: [hookCommand('start-app')],
          },
          { agent_id: 11, pre_backup_commands: [], post_backup_commands: [] },
        ],
      }),
    )
  })

  // A CommandListEditor entry can be left blank (e.g. after "+ Add command"
  // with nothing typed yet); saving must drop those rather than sending an
  // empty-string command through to the agent.
  // The command lists moved from Advanced to the schedule's own files under
  // Sources, saved by that section's own Save.
  // The schedule row a save returns has no paths of its own; the page must not
  // blank the ones just saved and show the section as having none.
  it('keeps showing its own paths after the section saves', async () => {
    const wrapper = await renderOwnFiles({
      backup_sources: ['/data'],
      backup_sources_per_agent: [],
    })
    await wrapper
      .findAll('button')
      .find((b) => b.text() === 'Edit')!
      .trigger('click')
    await wrapper.find('#file-sources-paths').setValue('/home')
    await wrapper
      .findAll('button')
      .find((b) => b.text() === 'Save')!
      .trigger('click')
    await flushPromises()

    expect(mockApiClient.put).toHaveBeenCalledWith(
      '/schedules/1',
      expect.objectContaining({ backup_sources: ['/home'] }),
    )
    expect(wrapper.find('.own-files .path-item').text()).toBe('/home')
  })

  it('drops blank command entries but keeps real ones when saving', async () => {
    const wrapper = await renderOwnFiles({
      backup_sources: ['/data'],
      backup_sources_per_agent: [],
    })
    await wrapper
      .findAll('button')
      .find((b) => b.text() === 'Edit')!
      .trigger('click')

    const editors = wrapper.findAllComponents({ name: 'CommandListEditor' })
    await editors[0].vm.$emit('update:modelValue', [
      hookCommand('docker exec mydb pg_dump -U postgres mydb > /tmp/dump.sql'),
      hookCommand(''),
      hookCommand('   '),
    ])
    await editors[1].vm.$emit('update:modelValue', [
      hookCommand(''),
      hookCommand('systemctl start app'),
    ])

    await wrapper
      .findAll('button')
      .find((b) => b.text() === 'Save')!
      .trigger('click')
    await flushPromises()

    expect(mockApiClient.put).toHaveBeenCalledWith(
      '/schedules/1',
      expect.objectContaining({
        pre_backup_commands: [
          hookCommand('docker exec mydb pg_dump -U postgres mydb > /tmp/dump.sql'),
        ],
        post_backup_commands: [hookCommand('systemctl start app')],
      }),
    )
  })

  // The shared fields stay in charge when the server sent no per-agent rows,
  // so an empty list must not flip the schedule into per-agent mode.
  it('stays in shared mode when no per-agent rows come back', async () => {
    const wrapper = await renderAdvanced({
      backup_sources: ['/data'],
      backup_sources_per_agent: [],
      exclude_patterns_per_agent: [],
      file_change_patterns_per_agent: [],
      commands_per_agent: [],
    })

    await save(wrapper)

    const payload = mockApiClient.put.mock.calls[0][1] as Record<string, unknown>
    expect(payload.exclude_patterns_per_agent).toBeUndefined()
    expect(payload.file_change_patterns_per_agent).toBeUndefined()
    expect(payload.commands_per_agent).toBeUndefined()
  })
})

describe('ScheduleDetailView - load ordering', () => {
  beforeEach(() => {
    vi.clearAllMocks()
  })

  afterEach(() => {
    vi.restoreAllMocks()
  })

  it('asks for this schedule health only, not the whole installation', async () => {
    await createEditWrapper()

    const healthCall = mockApiClient.get.mock.calls.find(
      (call: unknown[]) => call[0] === '/stats/health',
    )
    expect(healthCall).toBeDefined()
    const config = healthCall![1] as { params?: { schedule_id?: string } }
    expect(config.params?.schedule_id).toBe('1')
  })

  it('renders the settings form before health and the report list arrive', async () => {
    // The two deferred requests never settle here, so anything the page shows
    // is proof it did not wait on them.
    let releaseHealth: (() => void) | undefined
    let releaseReports: (() => void) | undefined
    mockApiClient.get.mockImplementation((url: string) => {
      if (url === '/schedules/1') return Promise.resolve({ data: mockSchedule })
      if (url === '/schedules/1/repos')
        return Promise.resolve({ data: [{ repo_id: 20, execution_order: 0, required: true }] })
      if (url === '/schedules/1/targets')
        return Promise.resolve({ data: [{ agent_id: 10, execution_order: 0 }] })
      if (url === '/schedules/1/sources')
        return Promise.resolve({
          data: { backup_sources: ['/data'], backup_sources_per_agent: [] },
        })
      if (url === '/agents') return Promise.resolve({ data: mockAgents })
      if (url === '/repos') return Promise.resolve({ data: mockRepos })
      if (url === '/stats/health')
        return new Promise((resolve) => {
          releaseHealth = (): void => resolve({ data: [] })
        })
      if (url === '/schedules/1/reports')
        return new Promise((resolve) => {
          releaseReports = (): void => resolve({ data: { reports: [], total: 0 } })
        })
      if (String(url).endsWith('/catch-up'))
        return Promise.resolve({ data: { hosts: [], repository_hosts: [] } })
      return Promise.resolve({ data: [] })
    })

    const wrapper = renderWithPlugins(ScheduleDetailView, { props: { id: '1' } })
    await flushPromises()

    expect(wrapper.find('.base-spinner').exists()).toBe(false)
    await goToSettings(wrapper)
    expect(wrapper.find('.cron-builder-stub').exists()).toBe(true)

    releaseHealth?.()
    releaseReports?.()
    await flushPromises()
  })

  it('drops a slow response for a schedule the user has navigated away from', async () => {
    let releaseFirstCount: ((count: number) => void) | undefined
    mockApiClient.get.mockImplementation((url: string) => {
      if (url === '/schedules/1') return Promise.resolve({ data: mockSchedule })
      if (url === '/schedules/2') return Promise.resolve({ data: mockCheckSchedule })
      if (url.startsWith('/schedules/') && url.endsWith('/repos'))
        return Promise.resolve({ data: [{ repo_id: 20, execution_order: 0, required: true }] })
      if (url.endsWith('/targets'))
        return Promise.resolve({ data: [{ agent_id: 10, execution_order: 0 }] })
      if (url.endsWith('/sources'))
        return Promise.resolve({
          data: { backup_sources: ['/data'], backup_sources_per_agent: [] },
        })
      if (url === '/agents') return Promise.resolve({ data: mockAgents })
      if (url === '/repos') return Promise.resolve({ data: mockRepos })
      if (url === '/schedules/1/reports/failed/count')
        return new Promise((resolve) => {
          releaseFirstCount = (count: number): void => resolve({ data: { count } })
        })
      if (url === '/schedules/2/reports/failed/count')
        return Promise.resolve({ data: { count: 0 } })
      if (String(url).endsWith('/reports'))
        return Promise.resolve({ data: { reports: [], total: 0 } })
      if (String(url).endsWith('/catch-up'))
        return Promise.resolve({ data: { hosts: [], repository_hosts: [] } })
      return Promise.resolve({ data: [] })
    })

    const wrapper = renderWithPlugins(ScheduleDetailView, {
      props: { id: '1' },
      storeState: { auth: { user: { role: 'admin' } } },
    })
    await flushPromises()
    await wrapper.setProps({ id: '2' })
    await flushPromises()

    // Schedule 1's count finally lands. Schedule 2 is on screen and has
    // nothing failed, so its menu must not offer to clean up seven runs.
    releaseFirstCount?.(7)
    await flushPromises()

    await wrapper.find('.overflow-toggle').trigger('click')
    await flushPromises()
    expect(
      wrapper.findAll('.overflow-menu-item').some((i) => i.text().startsWith('Clean up failed')),
    ).toBe(false)
  })

  // Same guard on the report list, which the Backups tab renders directly: a
  // run belonging to the schedule the user left must not show up under the
  // one they are on.
  // The whole point of moving these three off the critical path is that the
  // page no longer depends on them. Each one failing must leave the schedule
  // rendered and readable, with the failure logged rather than surfaced.
  const deferredRequests = [
    { label: 'health', url: '/stats/health' },
    { label: 'the report list', url: '/schedules/1/reports' },
    { label: 'the failed-report count', url: '/schedules/1/reports/failed/count' },
  ] as const

  for (const { label, url } of deferredRequests) {
    it(`still renders the schedule when ${label} fails`, async () => {
      mockApiClient.get.mockImplementation((requested: string) => {
        if (requested === url) return Promise.reject(new Error('boom'))
        if (requested === '/schedules/1') return Promise.resolve({ data: mockSchedule })
        if (requested === '/schedules/1/repos')
          return Promise.resolve({ data: [{ repo_id: 20, execution_order: 0, required: true }] })
        if (requested === '/schedules/1/targets')
          return Promise.resolve({ data: [{ agent_id: 10, execution_order: 0 }] })
        if (requested === '/schedules/1/sources')
          return Promise.resolve({
            data: { backup_sources: ['/data'], backup_sources_per_agent: [] },
          })
        if (requested === '/agents') return Promise.resolve({ data: mockAgents })
        if (requested === '/repos') return Promise.resolve({ data: mockRepos })
        if (requested.endsWith('/reports'))
          return Promise.resolve({ data: { reports: [], total: 0 } })
        if (requested.endsWith('/catch-up'))
          return Promise.resolve({ data: { hosts: [], repository_hosts: [] } })
        return Promise.resolve({ data: [] })
      })

      const wrapper = renderWithPlugins(ScheduleDetailView, { props: { id: '1' } })
      await flushPromises()

      expect(wrapper.find('.error-banner').exists()).toBe(false)
      await goToSettings(wrapper)
      expect(wrapper.find('.cron-builder-stub').exists()).toBe(true)
      expect(logger.error).toHaveBeenCalled()
    })
  }

  // The rows now arrive already scoped to this schedule, so the only match
  // left is the target host. The Overview tab's badge covers the same lookup;
  // this pins the header's count, which reads it through `overdueTargetCount`.
  it('marks a target overdue from the scoped health rows', async () => {
    mockApiClient.get.mockImplementation((url: string) => {
      if (url === '/schedules/1') return Promise.resolve({ data: mockSchedule })
      if (url === '/schedules/1/repos')
        return Promise.resolve({ data: [{ repo_id: 20, execution_order: 0, required: true }] })
      if (url === '/schedules/1/targets')
        return Promise.resolve({ data: [{ agent_id: 10, execution_order: 0 }] })
      if (url === '/schedules/1/sources')
        return Promise.resolve({
          data: { backup_sources: ['/data'], backup_sources_per_agent: [] },
        })
      if (url === '/agents') return Promise.resolve({ data: mockAgents })
      if (url === '/repos') return Promise.resolve({ data: mockRepos })
      if (url === '/stats/health')
        return Promise.resolve({
          data: [
            {
              repo_id: 20,
              schedule_id: 1,
              hostname: 'web-server-01',
              target_name: 'server-daily',
              is_overdue: true,
              schedule_enabled: true,
              consecutive_missed_backups: 0,
              missed_backup_threshold: 3,
            },
          ],
        })
      if (String(url).endsWith('/reports'))
        return Promise.resolve({ data: { reports: [], total: 0 } })
      if (String(url).endsWith('/catch-up'))
        return Promise.resolve({ data: { hosts: [], repository_hosts: [] } })
      return Promise.resolve({ data: [] })
    })

    const wrapper = renderWithPlugins(ScheduleDetailView, { props: { id: '1' } })
    await flushPromises()

    expect(wrapper.text()).toContain('1 target overdue')
  })

  // A running backup's ETA is extrapolated from the last settled run's size.
  // Nothing exercised that arithmetic, so the whole computation was dead
  // weight as far as the tests were concerned.
  it('estimates the remaining time of a running backup from the last run', async () => {
    setupEditModeWithReport({
      id: 1,
      status: 'success',
      started_at: '2026-06-01T02:00:00Z',
      agent_id: 10,
      original_size: 1000,
    })
    const wrapper = renderWithPlugins(ScheduleDetailView, { props: { id: '1' } })
    await flushPromises()

    wsHandlers['BackupStarted']?.({
      hostname: 'web-server-01',
      agent_id: 10,
      target_name: 'server-daily',
      archive_name: null,
      schedule_id: 1,
      started_at: new Date().toISOString(),
    })
    await nextTick()

    wsHandlers['BackupLog']?.({
      hostname: 'web-server-01',
      agent_id: 10,
      schedule_id: 1,
      repo_id: 20,
      line: JSON.stringify({
        type: 'archive_progress',
        nfiles: 10,
        original_size: 500,
        path: '/srv/data',
      }),
    })
    await nextTick()

    expect(wrapper.text()).toContain('Est. remaining')
  })

  // A target whose agent is not in the agent list - hidden, or deleted out
  // from under the schedule - has no hostname to match health on, so the
  // lookup has to bail rather than mis-key on another host's row.
  it('handles a target whose agent is missing from the agent list', async () => {
    mockApiClient.get.mockImplementation((url: string) => {
      if (url === '/schedules/1') return Promise.resolve({ data: mockSchedule })
      if (url === '/schedules/1/repos')
        return Promise.resolve({ data: [{ repo_id: 20, execution_order: 0, required: true }] })
      if (url === '/schedules/1/targets')
        return Promise.resolve({ data: [{ agent_id: 99, execution_order: 0 }] })
      if (url === '/schedules/1/sources')
        return Promise.resolve({
          data: { backup_sources: ['/data'], backup_sources_per_agent: [] },
        })
      if (url === '/agents') return Promise.resolve({ data: mockAgents })
      if (url === '/repos') return Promise.resolve({ data: mockRepos })
      if (url === '/stats/health')
        return Promise.resolve({
          data: [
            {
              repo_id: 20,
              schedule_id: 1,
              hostname: 'web-server-01',
              target_name: 'server-daily',
              is_overdue: true,
              schedule_enabled: true,
              consecutive_missed_backups: 0,
              missed_backup_threshold: 3,
            },
          ],
        })
      if (String(url).endsWith('/reports'))
        return Promise.resolve({ data: { reports: [], total: 0 } })
      if (String(url).endsWith('/catch-up'))
        return Promise.resolve({ data: { hosts: [], repository_hosts: [] } })
      return Promise.resolve({ data: [] })
    })

    const wrapper = renderWithPlugins(ScheduleDetailView, { props: { id: '1' } })
    await flushPromises()

    expect(wrapper.text()).toContain('#99')
    // web-server-01's row is overdue, but agent 99 is not that host, so the
    // count must not borrow it.
    expect(wrapper.text()).not.toContain('1 target overdue')
  })

  // Two schedules can target the same host, and `healthForAgent` matches on
  // hostname alone. Until the new schedule's own health lands there must be
  // nothing to match against, or its page inherits the old one's verdict.
  it('does not show the previous schedule health while the new one loads', async () => {
    const overdueRow = {
      repo_id: 20,
      schedule_id: 1,
      hostname: 'web-server-01',
      target_name: 'server-daily',
      is_overdue: true,
      schedule_enabled: true,
      consecutive_missed_backups: 0,
      missed_backup_threshold: 3,
    }
    let releaseSecondHealth: (() => void) | undefined
    mockApiClient.get.mockImplementation((url: string, config?: { params?: unknown }) => {
      if (url === '/schedules/1') return Promise.resolve({ data: mockSchedule })
      if (url === '/schedules/4') return Promise.resolve({ data: { ...mockSchedule, id: 4 } })
      if (url.startsWith('/schedules/') && url.endsWith('/repos'))
        return Promise.resolve({ data: [{ repo_id: 20, execution_order: 0, required: true }] })
      if (url.endsWith('/targets'))
        return Promise.resolve({ data: [{ agent_id: 10, execution_order: 0 }] })
      if (url.endsWith('/sources'))
        return Promise.resolve({
          data: { backup_sources: ['/data'], backup_sources_per_agent: [] },
        })
      if (url === '/agents') return Promise.resolve({ data: mockAgents })
      if (url === '/repos') return Promise.resolve({ data: mockRepos })
      if (url === '/stats/health') {
        const params = config?.params as { schedule_id?: string } | undefined
        if (params?.schedule_id === '1') return Promise.resolve({ data: [overdueRow] })
        // Schedule 4's own health stays in flight, which is the window under test.
        return new Promise((resolve) => {
          releaseSecondHealth = (): void => resolve({ data: [] })
        })
      }
      if (String(url).endsWith('/reports'))
        return Promise.resolve({ data: { reports: [], total: 0 } })
      if (String(url).endsWith('/catch-up'))
        return Promise.resolve({ data: { hosts: [], repository_hosts: [] } })
      return Promise.resolve({ data: [] })
    })

    const wrapper = renderWithPlugins(ScheduleDetailView, { props: { id: '1' } })
    await flushPromises()
    // Without this the assertion below could pass on a page that never showed
    // the badge at all.
    expect(wrapper.text()).toContain('1 target overdue')

    await wrapper.setProps({ id: '4' })
    await flushPromises()

    expect(wrapper.text()).not.toContain('1 target overdue')

    releaseSecondHealth?.()
    await flushPromises()
  })

  // The mirror of the health case: the core group sets the schedule's own
  // identity, so a slow one landing late puts the abandoned schedule's name and
  // targets back beside the current schedule's badges.
  it('drops a slow core load for a schedule the user has navigated away from', async () => {
    let releaseFirstSchedule: (() => void) | undefined
    mockApiClient.get.mockImplementation((url: string) => {
      if (url === '/schedules/1')
        return new Promise((resolve) => {
          releaseFirstSchedule = (): void =>
            resolve({ data: { ...mockSchedule, name: 'Schedule Alpha' } })
        })
      if (url === '/schedules/4')
        return Promise.resolve({ data: { ...mockSchedule, id: 4, name: 'Schedule Beta' } })
      if (url.startsWith('/schedules/') && url.endsWith('/repos'))
        return Promise.resolve({ data: [{ repo_id: 20, execution_order: 0, required: true }] })
      if (url.endsWith('/targets'))
        return Promise.resolve({ data: [{ agent_id: 10, execution_order: 0 }] })
      if (url.endsWith('/sources'))
        return Promise.resolve({
          data: { backup_sources: ['/data'], backup_sources_per_agent: [] },
        })
      if (url === '/agents') return Promise.resolve({ data: mockAgents })
      if (url === '/repos') return Promise.resolve({ data: mockRepos })
      if (String(url).endsWith('/reports'))
        return Promise.resolve({ data: { reports: [], total: 0 } })
      if (String(url).endsWith('/catch-up'))
        return Promise.resolve({ data: { hosts: [], repository_hosts: [] } })
      return Promise.resolve({ data: [] })
    })

    const wrapper = renderWithPlugins(ScheduleDetailView, { props: { id: '1' } })
    await flushPromises()

    await wrapper.setProps({ id: '4' })
    await flushPromises()
    // Precondition: schedule 4 really is on screen, so the assertion below is
    // about the late arrival rather than a page that never rendered.
    expect(wrapper.text()).toContain('Schedule Beta')

    releaseFirstSchedule?.()
    await flushPromises()

    expect(wrapper.text()).toContain('Schedule Beta')
    expect(wrapper.text()).not.toContain('Schedule Alpha')
  })

  // Two loads overlap whenever the user switches mid-flight, and the abandoned
  // one usually settles FIRST because its requests went out first. Its spinner
  // and its errors must not speak for the schedule now on screen.
  it('keeps the spinner up when the abandoned load settles before the current one', async () => {
    let releaseFirst: (() => void) | undefined
    let releaseSecond: (() => void) | undefined
    mockApiClient.get.mockImplementation((url: string) => {
      if (url === '/schedules/1')
        return new Promise((resolve) => {
          releaseFirst = (): void => resolve({ data: mockSchedule })
        })
      if (url === '/schedules/4')
        return new Promise((resolve) => {
          releaseSecond = (): void => resolve({ data: { ...mockSchedule, id: 4 } })
        })
      if (url.startsWith('/schedules/') && url.endsWith('/repos'))
        return Promise.resolve({ data: [{ repo_id: 20, execution_order: 0, required: true }] })
      if (url.endsWith('/targets'))
        return Promise.resolve({ data: [{ agent_id: 10, execution_order: 0 }] })
      if (url.endsWith('/sources'))
        return Promise.resolve({
          data: { backup_sources: ['/data'], backup_sources_per_agent: [] },
        })
      if (url === '/agents') return Promise.resolve({ data: mockAgents })
      if (url === '/repos') return Promise.resolve({ data: mockRepos })
      if (String(url).endsWith('/reports'))
        return Promise.resolve({ data: { reports: [], total: 0 } })
      if (String(url).endsWith('/catch-up'))
        return Promise.resolve({ data: { hosts: [], repository_hosts: [] } })
      return Promise.resolve({ data: [] })
    })

    const wrapper = renderWithPlugins(ScheduleDetailView, { props: { id: '1' } })
    await flushPromises()
    await wrapper.setProps({ id: '4' })
    await flushPromises()

    // Schedule 1's core lands after the user has moved on, and before 4's own.
    releaseFirst?.()
    await flushPromises()

    expect(wrapper.find('.base-spinner').exists()).toBe(true)

    releaseSecond?.()
    await flushPromises()
    expect(wrapper.find('.base-spinner').exists()).toBe(false)
  })

  it("does not raise the abandoned load's error over the current schedule", async () => {
    let failFirst: (() => void) | undefined
    let releaseSecond: (() => void) | undefined
    mockApiClient.get.mockImplementation((url: string) => {
      if (url === '/schedules/1')
        return new Promise((_resolve, reject) => {
          failFirst = (): void => reject(new Error('schedule one is gone'))
        })
      if (url === '/schedules/4')
        return new Promise((resolve) => {
          releaseSecond = (): void => resolve({ data: { ...mockSchedule, id: 4 } })
        })
      if (url.startsWith('/schedules/') && url.endsWith('/repos'))
        return Promise.resolve({ data: [{ repo_id: 20, execution_order: 0, required: true }] })
      if (url.endsWith('/targets'))
        return Promise.resolve({ data: [{ agent_id: 10, execution_order: 0 }] })
      if (url.endsWith('/sources'))
        return Promise.resolve({
          data: { backup_sources: ['/data'], backup_sources_per_agent: [] },
        })
      if (url === '/agents') return Promise.resolve({ data: mockAgents })
      if (url === '/repos') return Promise.resolve({ data: mockRepos })
      if (String(url).endsWith('/reports'))
        return Promise.resolve({ data: { reports: [], total: 0 } })
      if (String(url).endsWith('/catch-up'))
        return Promise.resolve({ data: { hosts: [], repository_hosts: [] } })
      return Promise.resolve({ data: [] })
    })

    const wrapper = renderWithPlugins(ScheduleDetailView, { props: { id: '1' } })
    await flushPromises()
    await wrapper.setProps({ id: '4' })
    await flushPromises()

    failFirst?.()
    await flushPromises()
    expect(wrapper.find('.error-banner').exists()).toBe(false)

    releaseSecond?.()
    await flushPromises()
    expect(wrapper.find('.error-banner').exists()).toBe(false)
    expect(wrapper.find('.base-spinner').exists()).toBe(false)
  })

  // Per-host mode is only ever switched ON by a load, so without a reset the
  // previous schedule's paths ride along and the next save writes them onto a
  // schedule that never had them.
  it('does not carry per-host sources across to the next schedule', async () => {
    mockApiClient.get.mockImplementation((url: string) => {
      if (url === '/schedules/1') return Promise.resolve({ data: mockSchedule })
      if (url === '/schedules/4') return Promise.resolve({ data: { ...mockSchedule, id: 4 } })
      if (url.startsWith('/schedules/') && url.endsWith('/repos'))
        return Promise.resolve({ data: [{ repo_id: 20, execution_order: 0, required: true }] })
      if (url.endsWith('/targets'))
        return Promise.resolve({ data: [{ agent_id: 10, execution_order: 0 }] })
      // Schedule 1 stores its sources per host; schedule 4 shares one list.
      if (url === '/schedules/1/sources')
        return Promise.resolve({
          data: {
            backup_sources: [],
            backup_sources_per_agent: [{ agent_id: 10, paths: ['/only/on/schedule-one'] }],
          },
        })
      if (url === '/schedules/4/sources')
        return Promise.resolve({
          data: { backup_sources: ['/shared'], backup_sources_per_agent: [] },
        })
      if (url === '/agents') return Promise.resolve({ data: mockAgents })
      if (url === '/repos') return Promise.resolve({ data: mockRepos })
      if (String(url).endsWith('/reports'))
        return Promise.resolve({ data: { reports: [], total: 0 } })
      if (String(url).endsWith('/catch-up'))
        return Promise.resolve({ data: { hosts: [], repository_hosts: [] } })
      return Promise.resolve({ data: [] })
    })
    mockApiClient.put.mockResolvedValue({ data: mockSchedule })

    const wrapper = renderWithPlugins(ScheduleDetailView, { props: { id: '1' } })
    await flushPromises()
    await wrapper.setProps({ id: '4' })
    await flushPromises()

    await goToSettings(wrapper)
    await wrapper
      .findAll('button')
      .find((b) => b.text() === 'Save changes')!
      .trigger('click')
    await flushPromises()

    const payload = mockApiClient.put.mock.calls[0][1] as Record<string, unknown>
    expect(payload.backup_sources_per_agent).toBeUndefined()
    expect(payload.backup_sources).toEqual(['/shared'])
  })

  it('drops a slow report list for a schedule the user has navigated away from', async () => {
    let releaseFirstReports: ((rows: unknown[]) => void) | undefined
    mockApiClient.get.mockImplementation((url: string) => {
      if (url === '/schedules/1') return Promise.resolve({ data: mockSchedule })
      if (url === '/schedules/4') return Promise.resolve({ data: { ...mockSchedule, id: 4 } })
      if (url.startsWith('/schedules/') && url.endsWith('/repos'))
        return Promise.resolve({ data: [{ repo_id: 20, execution_order: 0, required: true }] })
      if (url.endsWith('/targets'))
        return Promise.resolve({ data: [{ agent_id: 10, execution_order: 0 }] })
      if (url.endsWith('/sources'))
        return Promise.resolve({
          data: { backup_sources: ['/data'], backup_sources_per_agent: [] },
        })
      if (url === '/agents') return Promise.resolve({ data: mockAgents })
      if (url === '/repos') return Promise.resolve({ data: mockRepos })
      if (url === '/schedules/1/reports')
        return new Promise((resolve) => {
          releaseFirstReports = (rows: unknown[]): void =>
            resolve({ data: { reports: rows, total: rows.length } })
        })
      if (String(url).endsWith('/reports'))
        return Promise.resolve({ data: { reports: [], total: 0 } })
      if (String(url).endsWith('/catch-up'))
        return Promise.resolve({ data: { hosts: [], repository_hosts: [] } })
      return Promise.resolve({ data: [] })
    })

    const wrapper = renderWithPlugins(ScheduleDetailView, { props: { id: '1' } })
    await flushPromises()
    await wrapper.setProps({ id: '4' })
    await flushPromises()

    releaseFirstReports?.([
      {
        id: 99,
        repo_id: 20,
        agent_id: 10,
        status: 'started',
        started_at: '2026-06-01T02:00:00Z',
        archive_name: 'stale-run-from-schedule-one',
      },
    ])
    await flushPromises()

    await wrapper
      .findAll('.tab')
      .find((t) => t.text() === 'Backups')!
      .trigger('click')
    await flushPromises()

    expect(wrapper.text()).not.toContain('stale-run-from-schedule-one')
  })
})

describe('ScheduleDetailView - dependencies', () => {
  const WAIT = {
    schedule_id: 1,
    schedule_name: 'Nightly',
    agent_id: 10,
    hostname: 'web-server-01',
    dependency_host_id: 5,
    dependency_name: 'nas-media',
    pending_for: '2026-05-30T02:00:00Z',
    last_probe_at: null,
    next_probe_at: null,
    give_up_at: null,
    catching_up: false,
  }

  /** setupEditMode, plus a schedule whose run waits for one dependency. */
  function setupWithDependencies(dependencies: unknown = { dependencies: [], waiting: [WAIT] }) {
    setupEditMode()
    const base = mockApiClient.get.getMockImplementation()!
    mockApiClient.get.mockImplementation((url: string) => {
      if (url === '/schedules/1/dependencies') {
        return dependencies instanceof Error
          ? Promise.reject(dependencies)
          : Promise.resolve({ data: dependencies })
      }
      if (url === '/dependency-hosts') return Promise.resolve({ data: [] })
      if (url === '/dependency-hosts/5') {
        return Promise.resolve({ data: dependencyHost({ id: 5, name: 'nas-media' }) })
      }
      if (url === '/schedules/1/machines') return Promise.resolve({ data: { machines: [] } })
      return base(url)
    })
  }

  beforeEach(() => {
    vi.clearAllMocks()
    useToast().toasts.value = []
  })

  it('says in the header which dependency a skipped run waits for', async () => {
    setupWithDependencies()
    const wrapper = renderWithPlugins(ScheduleDetailView, { props: { id: '1' } })
    await flushPromises()

    expect(wrapper.find('.detail-header').text()).toContain('Waiting for nas-media')
    expect(wrapper.find('.attention').text()).toContain('Web Server was skipped at')
  })

  it('shows no waiting badge when nothing waits', async () => {
    setupWithDependencies({ dependencies: [], waiting: [] })
    const wrapper = renderWithPlugins(ScheduleDetailView, { props: { id: '1' } })
    await flushPromises()

    expect(wrapper.text()).not.toContain('Waiting for')
  })

  it('checks a dependency for an admin, reports what it found and reloads the waits', async () => {
    setupWithDependencies()
    mockApiClient.post.mockResolvedValue({
      data: { reachable: false, started: 0, abandoned: 0, dropped: 0 },
    })
    const wrapper = renderWithPlugins(ScheduleDetailView, {
      props: { id: '1' },
      storeState: { auth: { user: { role: 'admin' } } },
    })
    await flushPromises()
    mockApiClient.get.mockClear()

    await wrapper
      .findAll('button')
      .find((b) => b.text() === 'Check now')!
      .trigger('click')
    await flushPromises()

    // Asked through the machine it is on, which the fixture puts at 30.
    expect(mockApiClient.get).toHaveBeenCalledWith('/dependency-hosts/5')
    expect(mockApiClient.post).toHaveBeenCalledWith('/machines/30/check')
    expect(useToast().toasts.value.map((t) => t.message)).toContain(
      'nas-media is still not answering',
    )
    expect(mockApiClient.get).toHaveBeenCalledWith('/schedules/1/dependencies')
  })

  it('reports a failed check as an error and still reloads the waits', async () => {
    setupWithDependencies()
    mockApiClient.post.mockRejectedValue(new Error('dependency check timed out'))
    const wrapper = renderWithPlugins(ScheduleDetailView, {
      props: { id: '1' },
      storeState: { auth: { user: { role: 'admin' } } },
    })
    await flushPromises()
    mockApiClient.get.mockClear()

    await wrapper
      .findAll('button')
      .find((b) => b.text() === 'Check now')!
      .trigger('click')
    await flushPromises()

    expect(mockApiClient.post).toHaveBeenCalledWith('/machines/30/check')
    const toasts = useToast().toasts.value
    expect(toasts.map((t) => t.message)).toContain('dependency check timed out')
    expect(toasts.find((t) => t.message === 'dependency check timed out')?.type).toBe('error')
    expect(mockApiClient.get).toHaveBeenCalledWith('/schedules/1/dependencies')
    // The button is usable again once the check settled.
    expect(
      wrapper
        .findAll('button')
        .find((b) => b.text() === 'Check now')!
        .attributes('disabled'),
    ).toBeUndefined()
  })

  it('offers no Check now to a viewer who is not an admin', async () => {
    setupWithDependencies()
    const wrapper = renderWithPlugins(ScheduleDetailView, { props: { id: '1' } })
    await flushPromises()

    expect(wrapper.findAll('button').some((b) => b.text() === 'Check now')).toBe(false)
  })

  it('keeps the page when the dependencies fail to load', async () => {
    setupWithDependencies(new Error('boom'))
    const wrapper = renderWithPlugins(ScheduleDetailView, { props: { id: '1' } })
    await flushPromises()

    expect(wrapper.find('.error-banner').exists()).toBe(false)
    expect(wrapper.text()).toContain('Schedule info')
    expect(logger.error).toHaveBeenCalledWith(
      'failed to load schedule dependencies',
      expect.any(Error),
    )
  })

  it('edits dependencies from the Power & dependencies section', async () => {
    setupWithDependencies({ dependencies: [], waiting: [] })
    const wrapper = renderWithPlugins(ScheduleDetailView, { props: { id: '1' } })
    await flushPromises()
    await goToSettings(wrapper)
    await goToSection(wrapper, 'Power & dependencies')

    expect(wrapper.find('.accordion-head[aria-controls="acc-body-power"]').text()).toBe(
      'Power & dependencies',
    )
    expect(wrapper.text()).toContain('No dependencies yet.')
    expect(mockApiClient.get).toHaveBeenCalledWith('/schedules/1/machines')
  })

  // The schedule-wide wake setting in that section is saved with the form,
  // so the save bar stays; the cards below it save on their own Edit.
  it('keeps the form save bar on every section', async () => {
    setupWithDependencies({ dependencies: [], waiting: [] })
    const wrapper = renderWithPlugins(ScheduleDetailView, { props: { id: '1' } })
    await flushPromises()
    await goToSettings(wrapper)
    expect(wrapper.find('.save-bar').exists()).toBe(true)

    await goToSection(wrapper, 'Power & dependencies')
    expect(wrapper.find('.save-bar').exists()).toBe(true)

    await goToSection(wrapper, 'Retention')
    expect(wrapper.find('.save-bar').exists()).toBe(true)
  })

  it('reloads the dependencies once they save', async () => {
    setupWithDependencies({ dependencies: [], waiting: [] })
    const base = mockApiClient.get.getMockImplementation()!
    mockApiClient.get.mockImplementation((url: string) => {
      if (url === '/dependency-hosts')
        return Promise.resolve({ data: [dependencyHost({ id: 5, name: 'nas-media' })] })
      return base(url)
    })
    mockApiClient.put.mockResolvedValue({
      data: {
        dependencies: [
          {
            agent_id: 10,
            dependency_host_id: 5,
            dependency_name: 'nas-media',
            source: 'schedule',
            last_check_reachable: true,
          },
        ],
        waiting: [],
      },
    })
    const wrapper = renderWithPlugins(ScheduleDetailView, { props: { id: '1' } })
    await flushPromises()
    await goToSettings(wrapper)
    await goToSection(wrapper, 'Power & dependencies')
    // General stays open above it, so everything here is read inside the section.
    const power = wrapper.get('#acc-body-power')

    await power
      .findAll('button')
      .find((b) => b.text() === 'Edit')!
      .trigger('click')
    await power.find('[role="group"] input[type="checkbox"]').setValue(true)
    mockApiClient.get.mockClear()
    await power
      .findAll('button')
      .find((b) => b.text() === 'Save')!
      .trigger('click')
    await flushPromises()

    expect(mockApiClient.put).toHaveBeenCalledWith('/schedules/1/dependencies', {
      dependencies: [{ agent_id: 10, dependency_host_id: 5 }],
    })
    // The page's own copy (header badge, Overview) is refreshed from the server.
    expect(mockApiClient.get).toHaveBeenCalledWith('/schedules/1/dependencies')
    expect(power.findAll('[role="group"]')).toHaveLength(0)
  })
})

describe('ScheduleDetailView - failed run and cancel requests', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    useToast().toasts.value = []
  })

  function errorToasts(): string[] {
    return useToast()
      .toasts.value.filter((t) => t.type === 'error')
      .map((t) => t.message)
  }

  function buttonTexts(wrapper: ReturnType<typeof renderWithPlugins>): string[] {
    return wrapper.findAll('button').map((b) => b.text())
  }

  it('reports a refused Run now as an error and stays ready to run', async () => {
    mockApiClient.post.mockRejectedValue(new Error('agent is offline'))
    const wrapper = await createEditWrapper()

    await wrapper
      .findAll('button')
      .find((b) => b.text() === 'Run now')!
      .trigger('click')
    await flushPromises()

    expect(mockApiClient.post).toHaveBeenCalledWith('/schedules/1/run', {})
    expect(errorToasts()).toEqual(['agent is offline'])
    expect(buttonTexts(wrapper)).toContain('Run now')
    expect(buttonTexts(wrapper)).not.toContain('Cancel backup')
  })

  it('reports a refused cancel as an error and keeps the run cancellable', async () => {
    setupEditModeWithReport({ id: 1, status: 'pending' })
    mockApiClient.post.mockRejectedValue(new Error('run already finished'))
    const wrapper = renderWithPlugins(ScheduleDetailView, { props: { id: '1' } })
    await flushPromises()

    await wrapper
      .findAll('button')
      .find((b) => b.text() === 'Cancel backup')!
      .trigger('click')
    await flushPromises()

    expect(mockApiClient.post).toHaveBeenCalledWith('/schedules/1/cancel')
    expect(errorToasts()).toEqual(['run already finished'])
    const cancel = wrapper.findAll('button').find((b) => b.text() === 'Cancel backup')
    expect(cancel?.attributes('disabled')).toBeUndefined()
  })
})
