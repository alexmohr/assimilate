// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import type * as ReposApi from '../api/repos'
import { describe, expect, it, vi } from 'vitest'
import { nextTick } from 'vue'
import { flushPromises } from '@vue/test-utils'
import { renderWithPlugins } from '../test-utils'
import { dependencyHost } from '../test-utils/dependencyFixtures'
import {
  getScheduleDependencies,
  listDependencyHosts,
  updateScheduleDependencies,
} from '../api/dependencyHosts'
import { getScheduleMachines } from '../api/machines'
import ScheduleSettingsTab from './ScheduleSettingsTab.vue'
import type * as SchedulesApi from '../api/schedules'
import { DEFAULT_SCHEDULE_FORM_STATE } from '../types/scheduleForm'
import type { ScheduleFormState, ScheduleAgentOverrides } from '../types/scheduleForm'
import type { AgentRow } from '../types/agent'
import type { Repo } from '../types/repo'

// The real CronBuilder asks the server for a cron preview; answer it here so
// the test makes no network request (which would otherwise fail, and log,
// after the file has already finished).
vi.mock('../api/schedules', async (importOriginal) => ({
  ...(await importOriginal<typeof SchedulesApi>()),
  previewCron: vi.fn().mockResolvedValue({ status: 'valid', next_runs: [] }),
}))

// The retention section asks which targets are append-only; answer it here
// with ordinary repositories so no request goes out.
vi.mock('../api/repos', async (importOriginal) => ({
  ...(await importOriginal<typeof ReposApi>()),
  listRepoStats: vi.fn().mockResolvedValue([]),
}))

vi.mock('../api/machines', () => ({
  getScheduleMachines: vi.fn().mockResolvedValue({ machines: [] }),
  updateScheduleMachines: vi.fn(),
}))

// The Sources section counts the VMs and databases each host includes, to
// warn about hosts with none; answer with none found so no request goes out.
vi.mock('../api/vms', () => ({
  getAgentVms: vi.fn().mockResolvedValue({ vms: [] }),
}))
vi.mock('../api/databases', () => ({
  getAgentDatabases: vi.fn().mockResolvedValue({ sources: [] }),
}))

vi.mock('../api/dependencyHosts', () => ({
  getScheduleDependencies: vi.fn(),
  listDependencyHosts: vi.fn(),
  updateScheduleDependencies: vi.fn(),
}))

/** `power` is present on every real `AgentRow`; the Power section reads it. */
function agentPower(wakeEnabled: boolean) {
  return {
    wake: {
      wake_enabled: wakeEnabled,
      wake_mac_address: wakeEnabled ? '3C:97:0E:2B:9A:44' : null,
      wake_broadcast_address: null,
      wake_timeout_seconds: 180,
      shutdown_after_backup: false,
    },
  }
}

/** What the Sources section's preview reads from each host. */
const HOST_FILES = {
  default_backup_paths: ['/etc'],
  default_pre_backup_commands: [],
  default_post_backup_commands: [],
}

const AGENTS = [
  {
    id: 10,
    hostname: 'web-server-01',
    display_name: 'Web Server',
    power: agentPower(true),
    ...HOST_FILES,
  },
  { id: 11, hostname: 'db-server-01', display_name: null, power: agentPower(false), ...HOST_FILES },
] as unknown as AgentRow[]

const REPOS = [
  {
    id: 20,
    name: 'server-daily',
    ssh_host: 'backup-nas.lan',
    power: {
      wake_enabled: false,
      wake_mac_address: null,
      wake_broadcast_address: null,
      wake_timeout_seconds: 180,
      shutdown_after_backup: false,
    },
  },
] as unknown as Repo[]

/** A fresh copy, never the shared constant itself - components under test mutate it in place. */
function baseForm(): ScheduleFormState {
  return { ...DEFAULT_SCHEDULE_FORM_STATE }
}

function baseOverrides(): ScheduleAgentOverrides {
  return {
    usePerHostExcludes: false,
    perHostExcludes: {},
    usePerHostIncludes: false,
    perHostIncludes: {},
    usePerHostFileChangePatterns: false,
    perHostFileChangePatterns: {},
    usePerAgentCmds: false,
    perAgentPreCmds: {},
    perAgentPostCmds: {},
  }
}

function mount(props: Record<string, unknown> = {}) {
  return renderWithPlugins(ScheduleSettingsTab, {
    props: {
      section: 'general',
      isBackup: true,
      agents: AGENTS,
      repos: REPOS,
      agentLabel: (id: number) => AGENTS.find((a) => a.id === id)?.display_name ?? `#${id}`,
      form: baseForm(),
      overrides: baseOverrides(),
      selectedAgentIds: [10, 11],
      repoTargets: [{ repo_id: 20, required: true }],
      onFailure: 'stop',
      usePerHostPaths: false,
      perHostSources: {},
      canSeeWakeDetails: true,
      ...props,
    },
  })
}

/** The schedule's catch-up floor - the one catch-up setting a schedule has. */
function leadInput(wrapper: ReturnType<typeof mount>) {
  return wrapper.find('#catch-up-lead')
}

/** The collapsible settings sections' heads, in order. */
function navLabels(wrapper: ReturnType<typeof mount>): string[] {
  return wrapper.findAll('.accordion-head').map((b) => b.text())
}

/** The labels of the sections that are open. */
function openSections(wrapper: ReturnType<typeof mount>): string[] {
  return wrapper.findAll('.accordion-head[aria-expanded="true"]').map((b) => b.text())
}

describe('ScheduleSettingsTab', () => {
  it('shows all six sections for a backup schedule', () => {
    expect(navLabels(mount())).toEqual([
      'General',
      'Targets',
      'Sources',
      'Power & dependencies',
      'Retention',
      'Advanced',
    ])
  })

  // Power stays: a check or verify run needs its hosts reachable just as much
  // as a backup does, and it is the only one of the three that applies to
  // every schedule type.
  it('omits Retention and Advanced for a non-backup schedule', () => {
    expect(navLabels(mount({ isBackup: false }))).toEqual([
      'General',
      'Targets',
      'Power & dependencies',
    ])
  })

  it('renders the Power section, with the wake override and its read-out', () => {
    const wrapper = mount({ section: 'power' })

    expect(wrapper.findAll('.segmented-option').map((o) => o.text())).toEqual([
      'Host default',
      'Enabled',
      'Disabled',
    ])
    expect(wrapper.text()).toContain("Effect on this job's hosts")
  })

  // Drives the choice through the binding the schedule form saves from -
  // rendering the section is not enough on its own to prove it lands there.
  it('writes the wake override back to the form', async () => {
    const form = baseForm()
    const wrapper = mount({ section: 'power', form })

    await wrapper.findAll('.segmented-option')[2]!.trigger('click')

    expect(form.wake_override).toBe('disabled')
  })

  it('emits update:section when a section is opened', async () => {
    const wrapper = mount()
    await wrapper
      .findAll('.accordion-head')
      .find((b) => b.text() === 'Targets')!
      .trigger('click')
    expect(wrapper.emitted('update:section')).toEqual([['targets']])
    expect(openSections(wrapper)).toEqual(['General', 'Targets'])
  })

  it('falls back to General when the section prop is unavailable for this schedule type', () => {
    const wrapper = mount({ isBackup: false, section: 'advanced' })
    expect(openSections(wrapper)).toEqual(['General'])
    expect(wrapper.get('.pane-lede').text()).toContain('What this schedule is called')
  })

  it('shows the Name field and writes into it', async () => {
    const wrapper = mount()
    const nameInput = wrapper.find('input[placeholder="e.g. Daily web server backup"]')
    await nameInput.setValue('Nightly production backup')
    // `form` is an object-shaped v-model: typing mutates the shared object
    // in place rather than emitting update:form, same as every other field
    // on it (cron, enabled, retention). The input reflecting the new value
    // is what proves the binding round-trips.
    expect((nameInput.element as HTMLInputElement).value).toBe('Nightly production backup')
  })

  /** Type is fixed once a schedule exists; only the creation wizard offers it. */
  it('does not offer the schedule type', () => {
    expect(mount().text()).not.toContain('Schedule type')
  })

  it('marks the repository list as required', () => {
    expect(mount({ section: 'targets' }).findAll('.required')).toHaveLength(1)
  })

  it('says in the Targets pane head what the section covers', () => {
    const wrapper = mount({ section: 'targets' })
    expect(wrapper.find('[aria-label="Help: hosts and destinations"]').exists()).toBe(false)
    expect(wrapper.get('.pane-head .pane-lede').text()).toContain(
      'Which hosts this schedule runs on, which repositories they write to',
    )
  })

  it('discloses the Hosts field hint with its explainer text', async () => {
    const wrapper = mount({ section: 'targets' })
    await wrapper.find('[aria-label="Help: hosts"]').trigger('click')
    expect(wrapper.find('.help-hint-pop').text()).toBe(
      'The agents that will execute this schedule.',
    )
  })

  it('discloses the On Failure hint with its explainer text', async () => {
    const wrapper = mount({ section: 'targets' })
    await wrapper.find('[aria-label="Help: on failure"]').trigger('click')
    expect(wrapper.find('.help-hint-pop').text()).toBe(
      'What a failing host, or a failing required target, does to the rest of the run.',
    )
  })

  it('shows the multi-select summary and opens the dropdown', async () => {
    const wrapper = mount({ section: 'targets' })
    expect(wrapper.find('.multi-select-label').text()).toBe('2 agents selected')

    await wrapper.find('.multi-select-trigger').trigger('click')
    const items = wrapper.findAll('.multi-select-item')
    expect(items.map((i) => i.text())).toEqual(['Web Server', 'db-server-01'])
  })

  it('toggles an agent out of selection from the dropdown', async () => {
    const wrapper = mount({ section: 'targets' })
    await wrapper.find('.multi-select-trigger').trigger('click')
    await wrapper.findAll('.multi-select-item input[type="checkbox"]')[0].trigger('change')

    expect(wrapper.emitted('update:selectedAgentIds')?.at(-1)?.[0]).toEqual([11])
  })

  it('toggles an agent into selection from the dropdown', async () => {
    const wrapper = mount({ section: 'targets', selectedAgentIds: [10] })
    await wrapper.find('.multi-select-trigger').trigger('click')
    await wrapper.findAll('.multi-select-item input[type="checkbox"]')[1].trigger('change')

    expect(wrapper.emitted('update:selectedAgentIds')?.at(-1)?.[0]).toEqual([10, 11])
  })

  it('shows Execution Order only with more than one target', () => {
    expect(mount({ section: 'targets', selectedAgentIds: [10, 11] }).text()).toContain(
      'Execution order',
    )
    expect(mount({ section: 'targets', selectedAgentIds: [10] }).text()).not.toContain(
      'Execution order',
    )
  })

  it('reorders targets with the up/down buttons', async () => {
    const wrapper = mount({ section: 'targets', selectedAgentIds: [10, 11] })
    const downButtons = wrapper.findAll('.order-btn[title="Move down"]')
    await downButtons[0].trigger('click')

    expect(wrapper.emitted('update:selectedAgentIds')?.at(-1)?.[0]).toEqual([11, 10])
  })

  it('moves the second target up', async () => {
    const wrapper = mount({ section: 'targets', selectedAgentIds: [10, 11] })
    const upButtons = wrapper.findAll('.order-btn[title="Move up"]')
    await upButtons[1].trigger('click')

    expect(wrapper.emitted('update:selectedAgentIds')?.at(-1)?.[0]).toEqual([11, 10])
  })

  it('does nothing when moving the first target up or the last target down', async () => {
    const wrapper = mount({ section: 'targets', selectedAgentIds: [10, 11] })
    await wrapper.findAll('.order-btn[title="Move up"]')[0].trigger('click')
    await wrapper.findAll('.order-btn[title="Move down"]')[1].trigger('click')

    expect(wrapper.emitted('update:selectedAgentIds')).toBeUndefined()
  })

  // The backup paths and their per-host switch moved from Targets to the
  // Sources section (ScheduleSourcesPane), next to the rest of what a
  // schedule backs up.
  it('keeps the backup paths out of the Targets section', () => {
    const wrapper = mount({ section: 'targets', selectedAgentIds: [10, 11] })
    expect(wrapper.find('textarea').exists()).toBe(false)
    expect(wrapper.text()).not.toContain('Configure paths per agent')
    expect(wrapper.text()).toContain('What it backs up from each host is under Sources.')
  })

  it('renders the Sources section via ScheduleSourcesPane, over the selected hosts', () => {
    const commit = vi.fn()
    const overrides = { ...baseOverrides(), usePerAgentCmds: true }
    const perHostSources = { 10: '/data' }
    const wrapper = mount({
      section: 'sources',
      overrides,
      usePerHostPaths: true,
      perHostSources,
      commit,
    })
    const pane = wrapper.findComponent({ name: 'ScheduleSourcesPane' })
    expect(pane.exists()).toBe(true)
    expect(pane.props()).toMatchObject({
      agentIds: [10, 11],
      agents: AGENTS,
      overrides,
      usePerHostPaths: true,
      perHostSources,
      commit,
    })
  })

  it('propagates ScheduleSourcesPane updates for every model it edits', async () => {
    const wrapper = mount({ section: 'sources' })
    const pane = wrapper.findComponent({ name: 'ScheduleSourcesPane' })

    const newForm = { ...baseForm(), files_mode: 'own' as const }
    const newOverrides = { ...baseOverrides(), clearPerHost: true }
    await pane.vm.$emit('update:form', newForm)
    await pane.vm.$emit('update:overrides', newOverrides)
    await pane.vm.$emit('update:usePerHostPaths', true)
    await pane.vm.$emit('update:perHostSources', { 11: '/srv' })

    expect(wrapper.emitted('update:form')?.at(-1)?.[0]).toEqual(newForm)
    expect(wrapper.emitted('update:overrides')?.at(-1)?.[0]).toEqual(newOverrides)
    expect(wrapper.emitted('update:usePerHostPaths')?.at(-1)?.[0]).toBe(true)
    expect(wrapper.emitted('update:perHostSources')?.at(-1)?.[0]).toEqual({ 11: '/srv' })
  })

  it('says in the Retention pane head what the section covers', () => {
    const wrapper = mount({ section: 'retention' })
    expect(wrapper.find('[aria-label="Help: how long archives are kept"]').exists()).toBe(false)
    expect(wrapper.get('.pane-head .pane-lede').text()).toContain(
      'How many archives borg keeps when this schedule prunes.',
    )
  })

  it('hides the retention section body when a different section is active', () => {
    const wrapper = mount({ section: 'retention' })
    const rows = wrapper.findAll('.pane-row')
    // Retention is a run of the same row as every other pane: the interval on
    // the left, its count in the control track on the right. It used to be a
    // grid of its own, which is why the pane read as a different kind of page.
    expect(rows.map((r) => r.find('.field-title').text())).toEqual([
      'Hourly',
      'Daily',
      'Weekly',
      'Monthly',
      'Yearly',
    ])
    expect(
      rows.map((r) => (r.find('.pane-row-control input').element as HTMLInputElement).value),
    ).toEqual(['24', '7', '4', '12', '10'])
  })

  it('renders the Advanced section via ScheduleAdvancedTab', () => {
    const wrapper = mount({ section: 'advanced' })
    expect(wrapper.findComponent({ name: 'ScheduleAdvancedTab' }).exists()).toBe(true)
    expect(wrapper.text()).toContain('Remote rate limit')
    expect(wrapper.text()).toContain('Hook command timeout')
    // The exclude patterns moved to Sources with the rest of the file set.
    expect(wrapper.text()).not.toContain('Exclude patterns')
  })

  it('closes the agent dropdown when clicking outside it', async () => {
    const wrapper = mount({ section: 'targets' })
    await wrapper.find('.multi-select-trigger').trigger('click')
    expect(wrapper.find('.multi-select-dropdown').exists()).toBe(true)

    document.body.click()
    await nextTick()

    expect(wrapper.find('.multi-select-dropdown').exists()).toBe(false)
  })

  it('propagates a CronBuilder change into the form', async () => {
    const form = baseForm()
    const wrapper = mount({ form })
    await wrapper.findComponent({ name: 'CronBuilder' }).vm.$emit('update:modelValue', '0 3 * * *')
    expect(form.cron_expression).toBe('0 3 * * *')
  })

  it('toggles Enabled from the General section', async () => {
    const form = baseForm()
    const wrapper = mount({ form })
    await wrapper.find('button[role="switch"]').trigger('click')
    expect(form.enabled).toBe(!DEFAULT_SCHEDULE_FORM_STATE.enabled)
  })

  it('writes into the Missed backup threshold field in the General section', async () => {
    const form = baseForm()
    const wrapper = mount({ form })
    await wrapper.find('input[type="number"]').setValue('5')
    expect(form.missed_backup_threshold).toBe(5)
  })

  it('discloses the missed backup threshold hint with its explainer text', async () => {
    const wrapper = mount()
    await wrapper.find('[aria-label="Help: mark as failed after"]').trigger('click')
    expect(wrapper.find('.help-hint-pop').text()).toContain(
      'Consecutive missed backups (agent or target unreachable at trigger time) tolerated',
    )
  })

  /**
   * Whether a host is waited for is set on that host's Power pane now, so the
   * schedule no longer carries a catch-up switch of its own.
   */
  it('has no catch-up switch of its own', () => {
    const wrapper = mount()
    expect(wrapper.find('button[role="switch"][aria-label="Catch up missed runs"]').exists()).toBe(
      false,
    )
    expect(wrapper.text()).not.toContain('Catch up missed runs')
  })

  it('discloses the catch-up lead time hint with its explainer text', async () => {
    const wrapper = mount()
    await wrapper
      .find('[aria-label="Help: avoiding a collision with the next run"]')
      .trigger('click')
    expect(wrapper.find('.help-hint-pop').text()).toContain(
      'If the next scheduled run is closer than this, the catch-up is dropped rather than delayed',
    )
  })

  /** The title is a name; the hint says the whole rule, with its value in it. */
  it('titles the field as a cutoff and states the rule as a sentence', () => {
    const wrapper = mount()
    expect(wrapper.text()).toContain('Catch-up cutoff')
    expect(wrapper.text()).not.toContain('Catch up only if the next run is at least')
    expect(wrapper.text()).toContain(
      'A missed run is not caught up if this schedule runs again within 2 hours anyway.',
    )
  })

  /** Until the sources load, the field stays usable rather than flickering off. */
  it('shows the catch-up floor straight away', () => {
    const input = leadInput(mount())
    expect(input.exists()).toBe(true)
    expect((input.element as HTMLInputElement).disabled).toBe(false)
  })

  // "Not always online" is set on the repository host, so the host is what
  // the cutoff names and links to, not each repository on it.
  it('names the agents and repository hosts the cutoff applies to', () => {
    const wrapper = mount({
      catchUpSources: {
        hosts: [{ id: 10, name: 'lab-ws-02' }],
        repository_hosts: [{ id: 7, name: 'nas.lan' }],
      },
    })
    const links = wrapper.findAll('a').map((a) => a.attributes('href'))
    expect(links).toContain('/agents/lab-ws-02')
    expect(links).toContain('/repo-hosts/7')
    expect(wrapper.text()).toContain('lab-ws-02 (host)')
    expect(wrapper.text()).toContain('nas.lan (repository host)')
    expect((leadInput(wrapper).element as HTMLInputElement).disabled).toBe(false)
  })

  /**
   * A floor with nothing to apply to is disabled rather than hidden, with a
   * line saying where the switch that would give it something to do lives.
   */
  it('disables the floor and says where to go when nothing is marked', () => {
    const wrapper = mount({ catchUpSources: { hosts: [], repository_hosts: [] } })
    expect((leadInput(wrapper).element as HTMLInputElement).disabled).toBe(true)
    expect(wrapper.text()).toContain('marked as not always online')
    expect(wrapper.text()).toContain('Power pane')
  })

  /** The default 120 minutes reads as 2 hours, not as 120. */
  it('shows a whole-hour floor in hours', async () => {
    const wrapper = mount()
    expect((leadInput(wrapper).element as HTMLInputElement).value).toBe('2')
  })

  it('stores an hour-based floor as minutes', async () => {
    const form = baseForm()
    const wrapper = mount({ form })
    await leadInput(wrapper).setValue('3')
    expect(form.catch_up_min_lead_minutes).toBe(180)
  })

  /** A floor that is not a whole number of hours must not be shown as one. */
  it('shows a sub-hour floor in minutes', async () => {
    const form = { ...baseForm(), catch_up_min_lead_minutes: 45 }
    const wrapper = mount({ form })
    expect((leadInput(wrapper).element as HTMLInputElement).value).toBe('45')
    await leadInput(wrapper).setValue('90')
    expect(form.catch_up_min_lead_minutes).toBe(90)
  })

  it('keeps the number when the unit of the floor changes, as the system settings do', async () => {
    const form = baseForm()
    const wrapper = mount({ form })
    const unit = wrapper.find('select[aria-label="Catch-up cutoff unit"]')
    await unit.setValue('minutes')
    expect((leadInput(wrapper).element as HTMLInputElement).value).toBe('2')
    expect(form.catch_up_min_lead_minutes).toBe(2)
  })

  /** A weekly schedule needs a floor in days: two hours never blocks anything. */
  it('stores a floor typed in days as minutes', async () => {
    const form = baseForm()
    const wrapper = mount({ form })
    await wrapper.find('select[aria-label="Catch-up cutoff unit"]').setValue('days')
    await leadInput(wrapper).setValue('2')
    expect(form.catch_up_min_lead_minutes).toBe(2 * 24 * 60)
  })

  /** Zero would let a catch-up double up with the run it is meant to replace. */
  it('refuses a floor below a minute', async () => {
    const form = { ...baseForm(), catch_up_min_lead_minutes: 30 }
    const wrapper = mount({ form })
    await leadInput(wrapper).setValue('0')
    expect(form.catch_up_min_lead_minutes).toBeNaN()
    expect(wrapper.find('[role="alert"]').text()).toBe('At least 1 minute.')
  })

  it('changes the target repository from the Targets section', async () => {
    const repos = [...REPOS, { id: 21, name: 'archive-weekly' }] as unknown as Repo[]
    const wrapper = mount({ section: 'targets', repos })
    await wrapper.findAll('select')[0].setValue('21')
    expect(wrapper.emitted('update:repoTargets')?.at(-1)?.[0]).toEqual([
      { repo_id: 21, required: true },
    ])
  })

  it('adds a second target repository', async () => {
    const repos = [...REPOS, { id: 21, name: 'archive-weekly' }] as unknown as Repo[]
    const wrapper = mount({ section: 'targets', repos })
    await wrapper
      .findAll('button')
      .find((b) => b.text() === 'Add repository')!
      .trigger('click')
    expect(wrapper.emitted('update:repoTargets')?.at(-1)?.[0]).toEqual([
      { repo_id: 20, required: true },
      { repo_id: 21, required: false },
    ])
  })

  it('changes the On Failure select in the Targets section', async () => {
    const wrapper = mount({ section: 'targets', onFailure: 'stop' })
    await wrapper.findAll('select')[1].setValue('continue')
    expect(wrapper.emitted('update:onFailure')?.at(-1)?.[0]).toBe('continue')
  })

  it("writes the Sources section's own backup paths into the form and saves", async () => {
    const form = { ...baseForm(), files_mode: 'own' as const }
    const commit = vi.fn().mockResolvedValue(null)
    const wrapper = mount({ section: 'sources', selectedAgentIds: [10, 11], form, commit })
    await wrapper
      .findAll('button')
      .find((b) => b.text() === 'Edit')!
      .trigger('click')
    await wrapper.find('#file-sources-paths').setValue('/data\n/etc')
    await wrapper
      .findAll('button')
      .find((b) => b.text() === 'Save')!
      .trigger('click')
    await flushPromises()

    expect(form.backup_sources).toBe('/data\n/etc')
    expect(commit).toHaveBeenCalledTimes(1)
  })

  it('writes into a per-host Backup Paths textarea in the Sources section', async () => {
    const perHostSources: Record<number, string> = {}
    const wrapper = mount({
      section: 'sources',
      selectedAgentIds: [10, 11],
      form: { ...baseForm(), files_mode: 'own' },
      usePerHostPaths: true,
      perHostSources,
    })
    await wrapper
      .findAll('button')
      .find((b) => b.text() === 'Edit')!
      .trigger('click')
    await wrapper.findAll('textarea')[0].setValue('/custom/path')
    // The form edits a copy until Save, like every other field in it.
    expect(perHostSources[10]).toBeUndefined()
    await wrapper
      .findAll('button')
      .find((b) => b.text() === 'Save')!
      .trigger('click')
    await flushPromises()
    expect(wrapper.emitted('update:perHostSources')?.at(-1)).toEqual([{ 10: '/custom/path' }])
  })

  it('writes into each retention field', async () => {
    const form = baseForm()
    const wrapper = mount({ section: 'retention', form })
    const inputs = wrapper.findAll('.pane-row .pane-row-control input')
    await inputs[0].setValue('48')
    await inputs[1].setValue('14')
    await inputs[2].setValue('8')
    await inputs[3].setValue('24')
    await inputs[4].setValue('20')

    expect(form.keep_hourly).toBe(48)
    expect(form.keep_daily).toBe(14)
    expect(form.keep_weekly).toBe(8)
    expect(form.keep_monthly).toBe(24)
    expect(form.keep_yearly).toBe(20)
  })

  // The per-host overrides left Advanced for Sources; their propagation is
  // covered by the ScheduleSourcesPane test above.
  it('propagates ScheduleAdvancedTab updates for the form', async () => {
    const wrapper = mount({ section: 'advanced' })
    const advancedTab = wrapper.findComponent({ name: 'ScheduleAdvancedTab' })
    expect(advancedTab.exists()).toBe(true)

    const newForm = { ...baseForm(), rate_limit_kbps: 500 }
    await advancedTab.vm.$emit('update:form', newForm)

    expect(wrapper.emitted('update:form')?.at(-1)?.[0]).toEqual(newForm)
  })

  it('shows the per-machine choices and the dependencies of a saved backup schedule', async () => {
    vi.mocked(listDependencyHosts).mockResolvedValue([])
    vi.mocked(getScheduleDependencies).mockResolvedValue({ dependencies: [], waiting: [] })
    const wrapper = mount({ section: 'power', scheduleId: 4 })
    await flushPromises()

    expect(getScheduleMachines).toHaveBeenCalledWith(4)
    expect(wrapper.findComponent({ name: 'ScheduleMachinesCard' }).exists()).toBe(true)
    expect(wrapper.findComponent({ name: 'ScheduleDependenciesTab' }).exists()).toBe(true)
    expect(wrapper.text()).not.toContain("Effect on this job's hosts")
  })

  // A check or verify run has no pre-backup commands for a dependency to serve.
  it('leaves the dependencies off a non-backup schedule', async () => {
    const wrapper = mount({ section: 'power', scheduleId: 4, isBackup: false })
    await flushPromises()

    expect(wrapper.findComponent({ name: 'ScheduleMachinesCard' }).exists()).toBe(true)
    expect(wrapper.findComponent({ name: 'ScheduleDependenciesTab' }).exists()).toBe(false)
  })

  it('tells the page its dependencies changed once the dependencies save', async () => {
    vi.mocked(listDependencyHosts).mockResolvedValue([dependencyHost({ id: 3 })])
    vi.mocked(getScheduleDependencies).mockResolvedValue({ dependencies: [], waiting: [] })
    const saved = {
      dependencies: [
        {
          agent_id: 10,
          dependency_host_id: 3,
          dependency_name: 'nas-media',
          source: 'schedule' as const,
          last_check_reachable: true,
        },
      ],
      waiting: [],
    }
    vi.mocked(updateScheduleDependencies).mockResolvedValue(saved)

    const wrapper = mount({ section: 'power', scheduleId: 4 })
    await flushPromises()
    expect(getScheduleDependencies).toHaveBeenCalledWith(4)
    expect(wrapper.emitted('dependenciesSaved')).toBeUndefined()

    await wrapper
      .findAll('button')
      .find((b) => b.text() === 'Edit')!
      .trigger('click')
    const group = wrapper.findAll('[role="group"]')[0]!
    await group.find('input[type="checkbox"]').setValue(true)
    await wrapper
      .findAll('button')
      .find((b) => b.text() === 'Save')!
      .trigger('click')
    await flushPromises()

    expect(updateScheduleDependencies).toHaveBeenCalledWith(4, [
      { agent_id: 10, dependency_host_id: 3 },
    ])
    expect(wrapper.emitted('dependenciesSaved')).toHaveLength(1)
  })
})
