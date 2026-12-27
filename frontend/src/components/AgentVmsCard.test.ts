// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises } from '@vue/test-utils'
import { clickSectionButton, renderWithPlugins, startEditingSection } from '../test-utils'
import { apiClient } from '../api/client'
import AgentVmsCard from './AgentVmsCard.vue'
import VmRestoreWizard from './VmRestoreWizard.vue'
import type { AgentRow } from '../types/agent'
import type { ScheduleRow } from '../types/schedule'
import type { AgentVmResponse, AgentVmSnapshotResponse, VmSelectionMode } from '../types/generated'

vi.mock('../api/client', () => ({
  apiClient: { get: vi.fn(), put: vi.fn(), post: vi.fn() },
}))

const GIB = 1024 * 1024 * 1024

const AGENT = { hostname: 'virt-host-01', domain: null } as unknown as AgentRow

function vm(overrides: Partial<AgentVmResponse> = {}): AgentVmResponse {
  return {
    name: 'web01',
    included: true,
    limit_bytes: null,
    effective_limit_bytes: 200 * GIB,
    state: 'running',
    mode: 'incremental',
    disk_count: 1,
    disk_bytes: 40 * GIB,
    staged_bytes: 42 * GIB,
    chain_length: 4,
    last_error: null,
    last_scanned_at: '2026-09-03T02:00:00Z',
    last_staged_at: '2026-09-03T02:04:00Z',
    ...overrides,
  }
}

function response(
  vms: AgentVmResponse[] = [vm()],
  selection: VmSelectionMode = 'all',
): AgentVmSnapshotResponse {
  return {
    settings: {
      staging_dir: '/srv/vm-staging',
      full_interval: 7,
      timeout_seconds: 1800,
      default_limit_bytes: 200 * GIB,
      selection,
    },
    vms,
  }
}

async function mount(props: Record<string, unknown> = {}) {
  const wrapper = renderWithPlugins(AgentVmsCard, {
    props: { agent: AGENT, canEdit: true, ...props },
  })
  await flushPromises()
  return wrapper
}

describe('AgentVmsCard', () => {
  beforeEach(() => {
    vi.mocked(apiClient.get).mockReset()
    vi.mocked(apiClient.put).mockReset()
    vi.mocked(apiClient.post).mockReset()
    // The card loads the VM table; the restore wizard it opens loads this
    // host's reports, so the two are answered by URL rather than by one
    // blanket response.
    vi.mocked(apiClient.get).mockImplementation(((url: string) =>
      Promise.resolve({
        data: url.endsWith('/reports') ? { reports: [], total: 0 } : response(),
      })) as never)
    vi.mocked(apiClient.put).mockResolvedValue({ data: response() } as never)
    vi.mocked(apiClient.post).mockResolvedValue({ data: response() } as never)
  })

  it('summarizes the host settings it loaded', async () => {
    const text = (await mount()).text()
    expect(text).toContain('/srv/vm-staging')
    expect(text).toContain('7 increments')
    expect(text).toContain('30 minutes per domain')
    expect(text).toContain('200 GiB')
  })

  it('lists each domain with its state, mode and staged size', async () => {
    const text = (await mount()).text()
    expect(text).toContain('web01')
    expect(text).toContain('Running')
    expect(text).toContain('Incremental')
    expect(text).toContain('full + 4 increments')
    expect(text).toContain('42.0 GB of 200.0 GB')
  })

  // The limit box says "Host default" once, as its placeholder, while the
  // domain inherits; an override fills the box with its own figure instead.
  it('folds the staging settings and counts the domains backed up', async () => {
    vi.mocked(apiClient.get).mockResolvedValue({
      data: response([vm(), vm({ name: 'win11', included: false })]),
    } as never)
    const wrapper = await mount()
    expect(wrapper.find('.disclosure-title').text()).toBe('Staging')
    expect(wrapper.find('.disclosure-preview').text()).toBe('/srv/vm-staging, 200 GiB per domain')
    expect(wrapper.find('.disclosure-body').isVisible()).toBe(false)
    expect(wrapper.find('.flush-caption').text()).toContain('Domains, 1 of 2 backed up')
  })

  it('says in the folded staging settings when domains have no limit', async () => {
    const data = response()
    data.settings.default_limit_bytes = 0
    vi.mocked(apiClient.get).mockResolvedValue({ data } as never)
    expect((await mount()).find('.disclosure-preview').text()).toBe(
      '/srv/vm-staging, no limit per domain',
    )
  })

  it('opens and folds one domain at a time, previewing its state and size', async () => {
    vi.mocked(apiClient.get).mockResolvedValue({
      data: response([vm(), vm({ name: 'win11', state: 'crashed', effective_limit_bytes: 0 })]),
    } as never)
    const wrapper = await mount()
    const previews = wrapper.findAll('.fold-preview')
    expect(previews.map((p) => p.text())).toEqual([
      'Running, 42.0 GB of 200.0 GB',
      'Crashed, 42.0 GB',
    ])
    expect(previews[1].find('.status-dot').classes()).toContain('status-dot--danger')

    const toggle = wrapper.find('[aria-label="Details of web01"]')
    const rows = wrapper.findAll('tbody tr')
    expect(toggle.attributes('aria-expanded')).toBe('false')
    await toggle.trigger('click')
    expect(toggle.attributes('aria-expanded')).toBe('true')
    expect(rows.map((r) => r.classes('fold-open'))).toEqual([true, false])
    await toggle.trigger('click')
    expect(rows[0].classes('fold-open')).toBe(false)
  })

  it('says a domain inherits the host default until it is overridden', async () => {
    const wrapper = await mount()
    const inherited = wrapper.get<HTMLInputElement>('input.vm-limit')
    expect(inherited.element.value).toBe('')
    expect(inherited.attributes('placeholder')).toBe('Host default')

    vi.mocked(apiClient.get).mockResolvedValue({
      data: response([vm({ limit_bytes: 500 * GIB, effective_limit_bytes: 500 * GIB })]),
    } as never)
    const overridden = await mount()
    expect(overridden.get<HTMLInputElement>('input.vm-limit').element.value).toBe('500')
  })

  it('shows the reason a domain failed its last run', async () => {
    vi.mocked(apiClient.get).mockResolvedValue({
      data: response([vm({ last_error: 'a full backup needs about 21.0 GiB' })]),
    } as never)
    expect((await mount()).text()).toContain('a full backup needs about 21.0 GiB')
  })

  it('offers a rescan when the host has never been scanned', async () => {
    vi.mocked(apiClient.get).mockResolvedValue({ data: response([]) } as never)
    const wrapper = await mount()
    expect(wrapper.text()).toContain('No domains reported')
  })

  it('asks the agent to rescan its host', async () => {
    const wrapper = await mount()
    const rescan = wrapper.findAll('button').find((b) => b.text().includes('Rescan host'))
    await rescan?.trigger('click')
    await flushPromises()

    expect(apiClient.post).toHaveBeenCalledWith('/agents/virt-host-01/vms/scan', {}, { params: {} })
  })

  it('reports a scan the agent could not run', async () => {
    vi.mocked(apiClient.post).mockRejectedValue(new Error('agent is not connected'))
    const wrapper = await mount()
    const rescan = wrapper.findAll('button').find((b) => b.text().includes('Rescan host'))
    await rescan?.trigger('click')
    await flushPromises()

    expect(wrapper.text()).toContain('agent is not connected')
  })

  it('discloses the staging directory explanation behind its HelpHint', async () => {
    const wrapper = await mount()
    await startEditingSection(wrapper)

    await wrapper.find('[aria-label="Help: where domains are staged"]').trigger('click')
    expect(wrapper.find('.help-hint-pop').text()).toContain('one subdirectory per domain')
  })

  it('saves the host settings in bytes, from the GiB the operator typed', async () => {
    const wrapper = await mount()
    await startEditingSection(wrapper)

    await wrapper.find<HTMLInputElement>('#vm-staging-dir').setValue('/data/vm-staging')
    await wrapper.find<HTMLInputElement>('#vm-full-interval').setValue('14')
    await wrapper.find<HTMLInputElement>('#vm-default-limit').setValue('500')
    await clickSectionButton(wrapper, 'Save')

    expect(apiClient.put).toHaveBeenCalledWith(
      '/agents/virt-host-01/vm-snapshot',
      {
        staging_dir: '/data/vm-staging',
        full_interval: 14,
        timeout_seconds: 1800,
        default_limit_bytes: 500 * GIB,
        selection: 'all',
      },
      { params: {} },
    )
  })

  it('refuses a negative host default limit instead of uncapping every domain', async () => {
    const wrapper = await mount()
    await startEditingSection(wrapper)

    // The same trap as the per-domain field, one level up: clamping to 0
    // would save "no limit" as the default every domain without its own
    // inherits.
    await wrapper.find<HTMLInputElement>('#vm-default-limit').setValue('-5')
    await clickSectionButton(wrapper, 'Save')

    expect(apiClient.put, 'nothing may be saved for a negative default').not.toHaveBeenCalled()
    expect(wrapper.text()).toContain('A limit must be zero or more GiB')
  })

  it('saves a per-domain limit as soon as it is entered', async () => {
    const wrapper = await mount()
    const limit = wrapper.find<HTMLInputElement>('input.vm-limit')
    limit.element.value = '50'
    await limit.trigger('change')
    await flushPromises()

    // No `included` in the payload: the flag the table shows for an undecided
    // domain is the host's mode resolved, so sending it back would turn
    // setting a budget into an opt-in.
    expect(apiClient.put).toHaveBeenCalledWith(
      '/agents/virt-host-01/vms/web01',
      { limit_bytes: 50 * GIB },
      { params: {} },
    )
  })

  it('refuses a negative per-domain limit instead of removing the cap', async () => {
    const wrapper = await mount()
    const limit = wrapper.find<HTMLInputElement>('input.vm-limit')
    // `min="0"` does not stop this reaching the change handler. Clamping it to
    // 0 would be saved as "no limit", so a typo would silently uncap the
    // domain rather than being rejected.
    limit.element.value = '-5'
    await limit.trigger('change')
    await flushPromises()

    expect(apiClient.put, 'nothing may be saved for a negative limit').not.toHaveBeenCalled()
    expect(wrapper.text()).toContain('A limit must be zero or more GiB')
  })

  it('clears a per-domain limit back to the host default', async () => {
    vi.mocked(apiClient.get).mockResolvedValue({
      data: response([vm({ limit_bytes: 500 * GIB, effective_limit_bytes: 500 * GIB })]),
    } as never)
    const wrapper = await mount()
    const limit = wrapper.find<HTMLInputElement>('input.vm-limit')
    limit.element.value = ''
    await limit.trigger('change')
    await flushPromises()

    expect(apiClient.put).toHaveBeenCalledWith(
      '/agents/virt-host-01/vms/web01',
      { limit_bytes: null },
      { params: {} },
    )
  })

  it('leaves an imported host read only', async () => {
    const wrapper = await mount({ canEdit: false })
    expect(wrapper.text()).not.toContain('Rescan host')
    expect(wrapper.find<HTMLInputElement>('input.vm-limit').element.disabled).toBe(true)
  })

  it('says a domain with no budget is unlimited', async () => {
    vi.mocked(apiClient.get).mockResolvedValue({
      data: response([vm({ limit_bytes: 0, effective_limit_bytes: 0 })]),
    } as never)
    const wrapper = await mount()

    // The staged size stands alone: there is no budget to be "of".
    const staged = wrapper.get('td[data-label="Staged size"]').text()
    expect(staged).toContain('42.0 GB')
    expect(staged).not.toContain(' of ')
    expect(wrapper.get<HTMLInputElement>('input.vm-limit').element.value).toBe('0')
    // Nothing to be a share of, so there is no bar to fill.
    expect(wrapper.find('.progress-track').exists()).toBe(false)
  })

  // The bar is the warning a domain is about to blow its budget, so which
  // tone it takes at which share is the behaviour, not decoration.
  it.each([
    [42, ''],
    [160, 'progress-bar--warning'],
    [195, 'progress-bar--danger'],
  ])('marks a domain staging %i GiB of its 200 GiB budget', async (stagedGib, tone) => {
    vi.mocked(apiClient.get).mockResolvedValue({
      data: response([vm({ staged_bytes: stagedGib * GIB })]),
    } as never)
    const wrapper = await mount()

    const bar = wrapper.find('.progress-bar')
    expect(bar.classes().includes('progress-bar--warning')).toBe(tone === 'progress-bar--warning')
    expect(bar.classes().includes('progress-bar--danger')).toBe(tone === 'progress-bar--danger')
  })

  it('reports a host whose settings could not be loaded', async () => {
    vi.mocked(apiClient.get).mockRejectedValue(new Error('agent is not connected'))
    const wrapper = await mount()

    expect(wrapper.text()).toContain('agent is not connected')
    // The table is what failed to load, so none of it is claimed to be there.
    expect(wrapper.find('input.vm-limit').exists()).toBe(false)
  })

  it('keeps the operator in the form when the host settings fail to save', async () => {
    const wrapper = await mount()
    await startEditingSection(wrapper)
    vi.mocked(apiClient.put).mockRejectedValue(new Error('staging_dir must be absolute'))

    await wrapper.find<HTMLInputElement>('#vm-staging-dir').setValue('relative/path')
    await clickSectionButton(wrapper, 'Save')

    expect(wrapper.text()).toContain('staging_dir must be absolute')
    // Still editing: the value the operator typed is not thrown away.
    expect(wrapper.find<HTMLInputElement>('#vm-staging-dir').element.value).toBe('relative/path')
  })

  it('abandons an edit on cancel, keeping what the host had', async () => {
    const wrapper = await mount()
    await startEditingSection(wrapper)
    await wrapper.find<HTMLInputElement>('#vm-staging-dir').setValue('/data/vm-staging')
    await clickSectionButton(wrapper, 'Cancel')

    expect(apiClient.put).not.toHaveBeenCalled()
    expect(wrapper.text()).toContain('/srv/vm-staging')
  })

  it('saves the timeout the operator set', async () => {
    const wrapper = await mount()
    await startEditingSection(wrapper)

    // Stored as 1800 seconds, so it is edited in minutes.
    await wrapper.find<HTMLInputElement>('#vm-timeout').setValue('15')
    await clickSectionButton(wrapper, 'Save')

    expect(apiClient.put).toHaveBeenCalledWith(
      '/agents/virt-host-01/vm-snapshot',
      expect.objectContaining({ timeout_seconds: 900 }),
      { params: {} },
    )
  })

  // The host no longer turns VM backups off as a whole: it stages what it
  // includes, and each schedule takes that or opts out. So the form has no
  // host-wide switch, and the request carries no on/off flag.
  it('offers no host-wide switch for VM backups', async () => {
    const wrapper = await mount()
    expect(wrapper.text()).not.toContain('Allow schedules to back up virtual machines')
    await startEditingSection(wrapper)

    expect(wrapper.find('.pane-rows [role="switch"]').exists()).toBe(false)
    expect(wrapper.find('[aria-label="Help: allow VM backups"]').exists()).toBe(false)
    await clickSectionButton(wrapper, 'Save')

    const payload = vi.mocked(apiClient.put).mock.calls[0][1] as Record<string, unknown>
    expect('enabled' in payload).toBe(false)
  })

  // The other half of a schedule's "no virtual machines will be backed up"
  // warning: the host names the schedules that take VMs while it includes none.
  describe('schedules taking VMs a host includes none of', () => {
    function schedule(id: number, name: string, vms = true): ScheduleRow {
      return { id, name, vm_snapshot_enabled: vms } as unknown as ScheduleRow
    }

    function noneIncluded(): void {
      vi.mocked(apiClient.get).mockResolvedValue({
        data: response([vm({ included: false })]),
      } as never)
    }

    function notice(wrapper: Awaited<ReturnType<typeof mount>>): string {
      return wrapper.get('[data-testid="vm-backup-asked"]').text().replace(/\s+/g, ' ')
    }

    it('names the one schedule taking VMs and links to it', async () => {
      noneIncluded()
      const wrapper = await mount({
        schedules: [schedule(4, 'Nightly'), schedule(5, 'Files', false)],
      })

      expect(notice(wrapper)).toContain('1 schedule takes virtual machines here')
      expect(notice(wrapper)).toContain(
        'Nightly takes virtual machines, but this host has no domain included',
      )
      expect(notice(wrapper)).not.toContain('Files')
      const links = wrapper.findAll('[data-testid="vm-backup-asked"] a')
      expect(links.map((l) => l.attributes('href'))).toEqual(['/schedules/4'])
    })

    it('counts and joins several schedules', async () => {
      noneIncluded()
      const wrapper = await mount({
        schedules: [schedule(4, 'Nightly'), schedule(5, 'Weekly'), schedule(6, 'Monthly')],
      })

      expect(notice(wrapper)).toContain('3 schedules take virtual machines here')
      expect(notice(wrapper)).toContain('Nightly, Weekly and Monthly take virtual machines')
    })

    it('names an unnamed schedule by its number', async () => {
      noneIncluded()
      const wrapper = await mount({ schedules: [schedule(9, '')] })
      expect(notice(wrapper)).toContain('Schedule #9 takes virtual machines')
    })

    it('stays quiet once the host includes a domain', async () => {
      const wrapper = await mount({ schedules: [schedule(4, 'Nightly')] })
      expect(wrapper.find('[data-testid="vm-backup-asked"]').exists()).toBe(false)
    })

    it('stays quiet when no schedule takes VMs', async () => {
      noneIncluded()
      const wrapper = await mount({ schedules: [schedule(5, 'Files', false)] })
      expect(wrapper.find('[data-testid="vm-backup-asked"]').exists()).toBe(false)
    })

    // A host never scanned has no domain included either.
    it('also warns a host that has never been scanned', async () => {
      vi.mocked(apiClient.get).mockResolvedValue({ data: response([]) } as never)
      const wrapper = await mount({ schedules: [schedule(4, 'Nightly')] })
      expect(notice(wrapper)).toContain('Scan for domains below and include at least one.')
    })
  })

  it('excludes a domain from staging when its include switch is turned off', async () => {
    const wrapper = await mount()
    const rowSwitch = wrapper.find('tbody tr [role="switch"]')
    await rowSwitch.trigger('click')
    await flushPromises()

    expect(apiClient.put).toHaveBeenCalledWith(
      '/agents/virt-host-01/vms/web01',
      { included: false, limit_bytes: null },
      { params: {} },
    )
  })

  it('sends the include flag only when the operator decided it', async () => {
    const wrapper = await mount()

    const limit = wrapper.find<HTMLInputElement>('input.vm-limit')
    limit.element.value = '50'
    await limit.trigger('change')
    await flushPromises()
    const limitPayload = vi.mocked(apiClient.put).mock.calls[0][1] as Record<string, unknown>
    expect(
      'included' in limitPayload,
      'a budget is a cap, not consent - the flag must be absent',
    ).toBe(false)

    await wrapper.find('tbody tr [role="switch"]').trigger('click')
    await flushPromises()
    const togglePayload = vi.mocked(apiClient.put).mock.calls[1][1] as Record<string, unknown>
    expect(togglePayload).toHaveProperty('included', false)
  })

  it('reports a per-domain change the agent rejected', async () => {
    vi.mocked(apiClient.put).mockRejectedValue(new Error('domain is unknown to this host'))
    const wrapper = await mount()
    await wrapper.find('tbody tr [role="switch"]').trigger('click')
    await flushPromises()

    expect(wrapper.text()).toContain('domain is unknown to this host')
  })

  it('summarizes which domains the host stages', async () => {
    expect((await mount()).text()).toContain('Every domain except the ones excluded below')
  })

  it('summarizes an opt-in host as staging only what was selected', async () => {
    vi.mocked(apiClient.get).mockImplementation(((url: string) =>
      Promise.resolve({
        data: url.endsWith('/reports') ? { reports: [], total: 0 } : response([vm()], 'selected'),
      })) as never)

    expect((await mount()).text()).toContain('Only the domains selected below')
  })

  it('heads the domain switches with what they decide', async () => {
    const headers = (await mount()).findAll('th').map((th) => th.text())
    expect(headers).toContain('Backed up')
  })

  it('tells the operator what the backed-up switch decides, per mode', async () => {
    const including = await mount()
    expect(including.text()).toContain('Turn a domain off to leave it out of the backup')

    vi.mocked(apiClient.get).mockImplementation(((url: string) =>
      Promise.resolve({
        data: url.endsWith('/reports') ? { reports: [], total: 0 } : response([vm()], 'selected'),
      })) as never)
    const selecting = await mount()
    expect(selecting.text()).toContain('Turn a domain on to back it up')
  })

  it('states the rule once, editing the settings or not', async () => {
    const wrapper = await mount()
    const rule = (): number =>
      wrapper.findAll('.field-hint').filter((hint) => hint.text().startsWith('Turn a domain'))
        .length
    expect(rule()).toBe(1)

    await startEditingSection(wrapper)
    expect(rule(), 'the editor must not repeat the hint the domain table carries').toBe(1)
  })

  it('switches the host to staging only the domains that were selected', async () => {
    const wrapper = await mount()
    await startEditingSection(wrapper)

    const onlySelected = wrapper
      .findAll('[role="radio"]')
      .find((option) => option.text() === 'Only selected')
    await onlySelected?.trigger('click')
    await clickSectionButton(wrapper, 'Save')

    expect(apiClient.put).toHaveBeenCalledWith(
      '/agents/virt-host-01/vm-snapshot',
      expect.objectContaining({ selection: 'selected' }),
      { params: {} },
    )
  })

  it('abandons a change of mode on cancel', async () => {
    const wrapper = await mount()
    await startEditingSection(wrapper)

    const onlySelected = wrapper
      .findAll('[role="radio"]')
      .find((option) => option.text() === 'Only selected')
    await onlySelected?.trigger('click')
    await clickSectionButton(wrapper, 'Cancel')

    expect(wrapper.text()).toContain('Every domain except the ones excluded below')
    expect(apiClient.put).not.toHaveBeenCalled()
  })

  it('snapshots one domain right now', async () => {
    const wrapper = await mount()
    const snapshot = wrapper.findAll('button').find((b) => b.text() === 'Snapshot')
    await snapshot?.trigger('click')
    await flushPromises()

    expect(apiClient.post).toHaveBeenCalledWith(
      '/agents/virt-host-01/vms/web01/snapshot',
      {},
      { params: {} },
    )
  })

  it('reports a domain a manual snapshot could not stage', async () => {
    vi.mocked(apiClient.post).mockRejectedValue(new Error('the domain is unknown to this host'))
    const wrapper = await mount()
    const snapshot = wrapper.findAll('button').find((b) => b.text() === 'Snapshot')
    await snapshot?.trigger('click')
    await flushPromises()

    expect(wrapper.text()).toContain('the domain is unknown to this host')
  })

  it('disables the snapshot button for a domain that is not backed up', async () => {
    vi.mocked(apiClient.get).mockResolvedValue({
      data: response([vm({ included: false })]),
    } as never)
    const wrapper = await mount()

    const snapshot = wrapper.findAll('button').find((b) => b.text() === 'Snapshot')
    expect(snapshot?.attributes('disabled')).toBeDefined()
  })

  it('locks the limit and backed-up controls for a row while its snapshot is in flight', async () => {
    let resolveSnapshot: (value: { data: AgentVmSnapshotResponse }) => void = () => {}
    vi.mocked(apiClient.post).mockReturnValue(
      new Promise((resolve) => {
        resolveSnapshot = resolve
      }) as never,
    )
    const wrapper = await mount()

    const snapshot = wrapper.findAll('button').find((b) => b.text() === 'Snapshot')
    await snapshot?.trigger('click')
    await flushPromises()

    expect(wrapper.find<HTMLInputElement>('input.vm-limit').element.disabled).toBe(true)
    expect(wrapper.find<HTMLButtonElement>('tbody tr [role="switch"]').element.disabled).toBe(true)

    resolveSnapshot({ data: response() })
    await flushPromises()
    expect(wrapper.find<HTMLInputElement>('input.vm-limit').element.disabled).toBe(false)
  })

  it('locks the snapshot button for a row while its limit edit is in flight', async () => {
    let resolveSave: (value: { data: AgentVmSnapshotResponse }) => void = () => {}
    vi.mocked(apiClient.put).mockReturnValue(
      new Promise((resolve) => {
        resolveSave = resolve
      }) as never,
    )
    const wrapper = await mount()

    const limit = wrapper.find<HTMLInputElement>('input.vm-limit')
    limit.element.value = '50'
    await limit.trigger('change')
    await flushPromises()

    const snapshot = wrapper.findAll('button').find((b) => b.text() === 'Snapshot')
    expect(snapshot?.attributes('disabled')).toBeDefined()

    resolveSave({ data: response() })
    await flushPromises()
    expect(
      wrapper
        .findAll('button')
        .find((b) => b.text() === 'Snapshot')
        ?.attributes('disabled'),
    ).toBeUndefined()
  })

  it('opens the restore wizard for one domain and closes it again', async () => {
    const wrapper = await mount()
    const restore = wrapper.findAll('button').find((b) => b.text() === 'Restore')
    await restore?.trigger('click')
    await flushPromises()

    const wizard = wrapper.findComponent(VmRestoreWizard)
    expect(wizard.exists()).toBe(true)
    expect(wizard.props('domainName')).toBe('web01')

    wizard.vm.$emit('close')
    await flushPromises()
    expect(wrapper.findComponent(VmRestoreWizard).exists()).toBe(false)
  })

  it('reloads the domains but keeps the wizard open once a restore finishes', async () => {
    const wrapper = await mount()
    const restore = wrapper.findAll('button').find((b) => b.text() === 'Restore')
    await restore?.trigger('click')
    await flushPromises()
    vi.mocked(apiClient.get).mockClear()
    const wizardUid = wrapper.findComponent(VmRestoreWizard).vm.$.uid

    // The wizard emits this the moment stage two succeeds, not when the
    // operator dismisses it. Closing here would unmount the wizard before its
    // outcome summary and Done button ever render.
    wrapper.findComponent(VmRestoreWizard).vm.$emit('restored')
    await flushPromises()

    expect(apiClient.get, 'the table is re-read so the new staged size shows').toHaveBeenCalled()
    expect(
      wrapper.findComponent(VmRestoreWizard).exists(),
      'the operator still has the outcome to read',
    ).toBe(true)
    // Existing is not enough: the reload's spinner can unmount the whole pane
    // and mount a BRAND NEW wizard, whose `open` watcher fires `reset()` on
    // mount and wipes the outcome. Same instance is what actually proves the
    // dialog - and the result in it - survived the refresh.
    expect(
      wrapper.findComponent(VmRestoreWizard).vm.$.uid,
      'the same wizard instance must survive the reload, not be recreated',
    ).toBe(wizardUid)

    // Dismissing is what closes it.
    wrapper.findComponent(VmRestoreWizard).vm.$emit('close')
    await flushPromises()
    expect(wrapper.findComponent(VmRestoreWizard).exists()).toBe(false)
  })

  // Every answer carries the saved settings, which must not replace what is
  // being typed.
  it.each([
    ['switching a domain', '[aria-label="Back up web01"]', 'put'],
    ['a scan', 'Rescan host', 'post'],
    ['a snapshot', 'Snapshot', 'post'],
  ] as const)('keeps an open edit of the settings through %s', async (_what, target, method) => {
    const wrapper = await mount()
    await startEditingSection(wrapper)
    await wrapper.find('#vm-staging-dir').setValue('/data/vm-staging')
    vi.mocked(apiClient[method]).mockResolvedValue({
      data: response([vm({ name: 'after-the-answer' })]),
    } as never)

    const control = target.startsWith('[')
      ? wrapper.find(target)
      : wrapper.findAll('button').find((b) => b.text() === target)
    await control?.trigger('click')
    await flushPromises()

    expect(wrapper.text()).toContain('after-the-answer')
    expect(wrapper.find<HTMLInputElement>('#vm-staging-dir').element.value).toBe('/data/vm-staging')

    vi.mocked(apiClient.put).mockClear()
    await clickSectionButton(wrapper, 'Save')
    await flushPromises()
    expect(apiClient.put).toHaveBeenCalledWith(
      '/agents/virt-host-01/vm-snapshot',
      expect.objectContaining({ staging_dir: '/data/vm-staging' }),
      { params: {} },
    )
  })
})
