// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises } from '@vue/test-utils'
import { renderWithPlugins } from '../test-utils'
import { apiClient } from '../api/client'
import VmRestoreWizard from './VmRestoreWizard.vue'
import BaseModal from './BaseModal.vue'
import type { AgentRow } from '../types/agent'
import type { RestoreRun } from '../types/generated'
import { makeRestoreRun } from '../test-utils/restoreRun'
import { policyReport } from '../test-utils/hostPolicyFixtures'

vi.mock('../api/client', () => ({
  apiClient: { get: vi.fn(), post: vi.fn() },
}))

vi.mock('../composables/useWebSocket', async () => {
  const { ref } = await import('vue')
  return { useWebSocket: () => ({ onMessage: (): void => undefined, status: ref('connected') }) }
})

/** The restore the server records for stage one; it starts out running. */
function restoreRun(overrides: Partial<RestoreRun> = {}): RestoreRun {
  return makeRestoreRun({
    hostname: 'virt-host-01',
    repo_id: 7,
    archive_name: 'virt-host-01-2026-09-03T02:00',
    paths: ['srv/vm-staging/web01'],
    target_path: '/var/tmp/assimilate-restore',
    ...overrides,
  })
}

/** How the agent ends the restore; the wizard reads it back once it has started. */
let restoreOutcome: RestoreRun

const AGENT = { hostname: 'virt-host-01', domain: null } as unknown as AgentRow

const REPORTS = [
  {
    id: 2,
    repo_id: 7,
    repo_name: 'nas-daily',
    archive_name: 'virt-host-01-2026-09-03T02:00',
    started_at: '2026-09-03T02:00:00Z',
    status: 'success',
  },
  {
    id: 1,
    repo_id: 7,
    repo_name: 'nas-daily',
    archive_name: null,
    started_at: '2026-09-02T02:00:00Z',
    status: 'failed',
  },
]

const OUTCOME = {
  name: 'web01-restored',
  images: ['/var/lib/libvirt/images/web01-restored-vda.qcow2'],
  merged_increments: 4,
  defined: true,
  started: false,
}

async function mount(agent: AgentRow = AGENT) {
  const wrapper = renderWithPlugins(VmRestoreWizard, {
    props: {
      open: true,
      agent,
      domainName: 'web01',
      stagingDir: '/srv/vm-staging',
    },
  })
  await flushPromises()
  return wrapper
}

function button(wrapper: Awaited<ReturnType<typeof mount>>, label: string) {
  return wrapper.findAll('button').find((b) => b.text() === label)
}

/** Picks the first archive, walks to the last step and starts the restore. */
async function startRestore(wrapper: Awaited<ReturnType<typeof mount>>): Promise<void> {
  await wrapper.find('input[name="vm-restore-archive"]').trigger('change')
  await button(wrapper, 'Next')?.trigger('click')
  await button(wrapper, 'Next')?.trigger('click')
  await button(wrapper, 'Restore')?.trigger('click')
}

describe('VmRestoreWizard', () => {
  beforeEach(() => {
    vi.mocked(apiClient.get).mockReset()
    vi.mocked(apiClient.post).mockReset()
    restoreOutcome = restoreRun({ status: 'success', files_restored: 5 })
    vi.mocked(apiClient.get).mockImplementation((url: string) =>
      Promise.resolve({
        data: url.startsWith('/restores/')
          ? restoreOutcome
          : { reports: REPORTS, total: REPORTS.length },
      } as never),
    )
    vi.mocked(apiClient.post).mockImplementation((url: string) =>
      Promise.resolve({
        data: url.endsWith('/build') ? OUTCOME : restoreRun(),
      } as never),
    )
  })

  it('offers only the runs that produced an archive', async () => {
    const wrapper = await mount()
    expect(wrapper.text()).toContain('virt-host-01-2026-09-03T02:00')
    expect(wrapper.findAll('input[name="vm-restore-archive"]')).toHaveLength(1)
  })

  it('says where stage one will leave the domain', async () => {
    const wrapper = await mount()
    await wrapper.find('input[name="vm-restore-archive"]').trigger('change')
    await button(wrapper, 'Next')?.trigger('click')

    expect(wrapper.text()).toContain('/var/tmp/assimilate-restore/srv/vm-staging/web01')
  })

  it('defaults the restored domain to a new name', async () => {
    const wrapper = await mount()
    await wrapper.find('input[name="vm-restore-archive"]').trigger('change')
    await button(wrapper, 'Next')?.trigger('click')
    await button(wrapper, 'Next')?.trigger('click')

    expect(wrapper.find<HTMLInputElement>('#vm-restore-name').element.value).toBe('web01-restored')
  })

  it('restores the files and then builds the domain', async () => {
    const wrapper = await mount()
    await wrapper.find('input[name="vm-restore-archive"]').trigger('change')
    await button(wrapper, 'Next')?.trigger('click')
    await button(wrapper, 'Next')?.trigger('click')
    await button(wrapper, 'Restore')?.trigger('click')
    await flushPromises()

    // Stage one: the staged domain's path out of the archive, into the working
    // directory, on the host that owns it.
    expect(apiClient.post).toHaveBeenNthCalledWith(
      1,
      '/repos/7/archives/virt-host-01-2026-09-03T02%3A00/restore',
      {
        paths: ['srv/vm-staging/web01'],
        target_path: '/var/tmp/assimilate-restore',
        hostname: 'virt-host-01',
      },
    )

    // Stage two: build from exactly where stage one put it.
    expect(apiClient.post).toHaveBeenNthCalledWith(
      2,
      '/agents/virt-host-01/vms/build',
      {
        source_dir: '/var/tmp/assimilate-restore/srv/vm-staging/web01',
        name: 'web01-restored',
        image_dir: '/var/lib/libvirt/images',
        action: 'define',
      },
      { params: {} },
    )

    expect(wrapper.text()).toContain('4')
    expect(wrapper.text()).toContain('Defined, shut off')
    expect(wrapper.emitted('restored')).toBeTruthy()
  })

  it('skips borg when the files are already on disk', async () => {
    const wrapper = await mount()
    await wrapper.find('button[role="switch"]').trigger('click')
    await button(wrapper, 'Next')?.trigger('click')
    await wrapper.find<HTMLInputElement>('#vm-restore-source').setValue('/data/restored/web01')
    await button(wrapper, 'Next')?.trigger('click')
    await button(wrapper, 'Restore')?.trigger('click')
    await flushPromises()

    expect(apiClient.post).toHaveBeenCalledTimes(1)
    expect(apiClient.post).toHaveBeenCalledWith(
      '/agents/virt-host-01/vms/build',
      expect.objectContaining({ source_dir: '/data/restored/web01' }),
      { params: {} },
    )
    expect(wrapper.text()).toContain('Skipped, the files are already on disk')
  })

  it('stops at the failed stage and says why', async () => {
    restoreOutcome = restoreRun({ status: 'failed', error_message: 'no such path in archive' })
    const wrapper = await mount()
    await wrapper.find('input[name="vm-restore-archive"]').trigger('change')
    await button(wrapper, 'Next')?.trigger('click')
    await button(wrapper, 'Next')?.trigger('click')
    await button(wrapper, 'Restore')?.trigger('click')
    await flushPromises()

    expect(wrapper.text()).toContain('no such path in archive')
    // The build never ran, so nothing was defined.
    expect(apiClient.post).toHaveBeenCalledTimes(1)
    expect(wrapper.emitted('restored')).toBeFalsy()
  })

  it('reports a build the agent refused', async () => {
    vi.mocked(apiClient.post).mockImplementation((url: string) =>
      url.endsWith('/build')
        ? Promise.reject(new Error('the chain of vda is incomplete'))
        : Promise.resolve({ data: restoreRun() } as never),
    )
    const wrapper = await mount()
    await wrapper.find('input[name="vm-restore-archive"]').trigger('change')
    await button(wrapper, 'Next')?.trigger('click')
    await button(wrapper, 'Next')?.trigger('click')
    await button(wrapper, 'Restore')?.trigger('click')
    await flushPromises()

    expect(wrapper.text()).toContain('the chain of vda is incomplete')
  })

  it('does not fetch from borg again when a failed build is retried', async () => {
    let builds = 0
    vi.mocked(apiClient.post).mockImplementation((url: string) => {
      if (!url.endsWith('/build')) return Promise.resolve({ data: restoreRun() } as never)
      builds += 1
      // The first build fails, the second succeeds.
      return builds === 1
        ? Promise.reject(new Error('the chain of vda is incomplete'))
        : Promise.resolve({
            data: {
              name: 'web01-restored',
              images: [],
              merged_increments: 0,
              defined: true,
              started: false,
            },
          } as never)
    })
    const wrapper = await mount()
    await wrapper.find('input[name="vm-restore-archive"]').trigger('change')
    await button(wrapper, 'Next')?.trigger('click')
    await button(wrapper, 'Next')?.trigger('click')
    await button(wrapper, 'Restore')?.trigger('click')
    await flushPromises()
    expect(wrapper.text()).toContain('the chain of vda is incomplete')

    const restoreCalls = () =>
      vi.mocked(apiClient.post).mock.calls.filter(([url]) => !String(url).endsWith('/build')).length
    const afterFirst = restoreCalls()

    await button(wrapper, 'Restore')?.trigger('click')
    await flushPromises()

    // Stage two only reads what stage one wrote, which is what the step's own
    // copy promises - re-fetching a multi-gigabyte domain to re-run the fast
    // half is exactly what that promise rules out.
    expect(restoreCalls(), 'the retry must build from the files already on disk').toBe(afterFirst)
    expect(builds, 'but it must build again').toBe(2)
  })

  describe('on a host whose agent is not root', () => {
    const agent = {
      ...AGENT,
      host_policy: policyReport({ runs_as_root: false, user: 'assimilate', vm_helper: 'ready' }),
    } as AgentRow

    it('restores the files, then shows the command that builds the machine', async () => {
      const wrapper = await mount(agent)
      await startRestore(wrapper)
      await flushPromises()

      const posts = vi.mocked(apiClient.post).mock.calls
      expect(posts, 'the files are restored and nothing is built').toHaveLength(1)
      expect(posts[0]?.[1]).toMatchObject({ target_path: '/var/lib/assimilate/restore' })
      expect(wrapper.find('[data-testid="vm-build-command"]').text()).toContain(
        'sudo assimilate-agent build-vm' +
          ' --source /var/lib/assimilate/restore/srv/vm-staging/web01' +
          ' --name web01-restored --image-dir /var/lib/libvirt/images',
      )
      expect(wrapper.text()).toContain('does not run as root')
      expect(wrapper.emitted('restored')).toBeFalsy()

      await button(wrapper, 'Done')?.trigger('click')
      expect(wrapper.emitted('close')).toBeTruthy()
    })

    it('says what leaving during the restore means', async () => {
      restoreOutcome = restoreRun({ status: 'running' })
      const wrapper = await mount(agent)
      await startRestore(wrapper)
      await flushPromises()

      wrapper.findComponent(BaseModal).vm.$emit('close')
      await flushPromises()

      expect(wrapper.text()).toContain('To see the command that builds the virtual machine')
    })
  })

  it('restores to the staging folder on a host that allows no other', async () => {
    const wrapper = await mount({
      ...AGENT,
      host_policy: policyReport({}, { restore: 'staging' }),
    } as AgentRow)
    await wrapper.find('input[name="vm-restore-archive"]').trigger('change')
    await button(wrapper, 'Next')?.trigger('click')

    expect(wrapper.text()).toContain('/var/lib/assimilate/restore/srv/vm-staging/web01')
  })

  it('names the policy, which the agent looks at first, when it does not run as root either', async () => {
    const wrapper = await mount({
      ...AGENT,
      host_policy: policyReport({ runs_as_root: false }, { restore: 'staging' }),
    } as AgentRow)
    await startRestore(wrapper)
    await flushPromises()

    expect(wrapper.text()).toContain('only lets the agent restore into its staging directory')
    expect(wrapper.text()).not.toContain('does not run as root')
  })

  it('leaves the build to an admin on a host that keeps restores in its staging folder', async () => {
    const wrapper = await mount({
      ...AGENT,
      host_policy: policyReport({ runs_as_root: true }, { restore: 'staging' }),
    } as AgentRow)
    await startRestore(wrapper)
    await flushPromises()

    expect(vi.mocked(apiClient.post).mock.calls, 'the server builds nothing').toHaveLength(1)
    expect(wrapper.find('[data-testid="vm-build-command"]').text()).toContain(
      'sudo assimilate-agent build-vm --source /var/lib/assimilate/restore/srv/vm-staging/web01',
    )
    expect(wrapper.text()).toContain('only lets the agent restore into its staging directory')
  })

  it('will not proceed without an archive to restore from', async () => {
    const wrapper = await mount()
    expect(button(wrapper, 'Next')?.attributes('disabled')).toBeDefined()
  })

  it('asks the server for nothing while it is closed', async () => {
    renderWithPlugins(VmRestoreWizard, {
      props: { open: false, agent: AGENT, domainName: 'web01', stagingDir: '/srv/vm-staging' },
    })
    await flushPromises()

    expect(apiClient.get).not.toHaveBeenCalled()
  })

  it('says why the archives could not be listed', async () => {
    vi.mocked(apiClient.get).mockRejectedValue(new Error('repository is unreachable'))
    const wrapper = await mount()

    expect(wrapper.text()).toContain('repository is unreachable')
    expect(wrapper.findAll('input[name="vm-restore-archive"]')).toHaveLength(0)
  })

  it('steps back to the archive it came from', async () => {
    const wrapper = await mount()
    await wrapper.find('input[name="vm-restore-archive"]').trigger('change')
    await button(wrapper, 'Next')?.trigger('click')
    await button(wrapper, 'Next')?.trigger('click')
    expect(wrapper.find('#vm-restore-name').exists()).toBe(true)

    await button(wrapper, 'Back')?.trigger('click')
    await button(wrapper, 'Back')?.trigger('click')

    // Back at stage one, with the chosen archive still chosen.
    expect(wrapper.find<HTMLInputElement>('input[name="vm-restore-archive"]').element.checked).toBe(
      true,
    )
    expect(button(wrapper, 'Back')?.attributes('disabled')).toBeDefined()
  })

  it('builds into the directories and under the name the operator chose', async () => {
    const wrapper = await mount()
    await wrapper.find('input[name="vm-restore-archive"]').trigger('change')
    await button(wrapper, 'Next')?.trigger('click')
    await wrapper.find<HTMLInputElement>('#vm-restore-workdir').setValue('/data/staging')
    await button(wrapper, 'Next')?.trigger('click')

    await wrapper.find<HTMLInputElement>('#vm-restore-name').setValue('web01-clone')
    await wrapper.find<HTMLInputElement>('#vm-restore-image-dir').setValue('/pool/images')
    await wrapper.find('input[type="radio"][value="define_and_start"]').setValue()
    await button(wrapper, 'Restore')?.trigger('click')
    await flushPromises()

    expect(apiClient.post).toHaveBeenNthCalledWith(
      2,
      '/agents/virt-host-01/vms/build',
      {
        source_dir: '/data/staging/srv/vm-staging/web01',
        name: 'web01-clone',
        image_dir: '/pool/images',
        action: 'define_and_start',
      },
      { params: {} },
    )
  })

  it('can be put back to defining the domain after another option', async () => {
    const wrapper = await mount()
    await wrapper.find('input[name="vm-restore-archive"]').trigger('change')
    await button(wrapper, 'Next')?.trigger('click')
    await button(wrapper, 'Next')?.trigger('click')

    await wrapper.find('input[type="radio"][value="files_only"]').setValue()
    await wrapper.find('input[type="radio"][value="define"]').setValue()
    await button(wrapper, 'Restore')?.trigger('click')
    await flushPromises()

    expect(apiClient.post).toHaveBeenNthCalledWith(
      2,
      '/agents/virt-host-01/vms/build',
      expect.objectContaining({ action: 'define' }),
      { params: {} },
    )
  })

  it('leaves the images alone when that is all that was asked for', async () => {
    const wrapper = await mount()
    await wrapper.find('input[name="vm-restore-archive"]').trigger('change')
    await button(wrapper, 'Next')?.trigger('click')
    await button(wrapper, 'Next')?.trigger('click')
    await wrapper.find('input[type="radio"][value="files_only"]').setValue()
    await button(wrapper, 'Restore')?.trigger('click')
    await flushPromises()

    expect(apiClient.post).toHaveBeenNthCalledWith(
      2,
      '/agents/virt-host-01/vms/build',
      expect.objectContaining({ action: 'files_only' }),
      { params: {} },
    )
  })

  it('closes once the operator is done with the outcome', async () => {
    const wrapper = await mount()
    await wrapper.find('input[name="vm-restore-archive"]').trigger('change')
    await button(wrapper, 'Next')?.trigger('click')
    await button(wrapper, 'Next')?.trigger('click')
    await button(wrapper, 'Restore')?.trigger('click')
    await flushPromises()

    await button(wrapper, 'Done')?.trigger('click')
    expect(wrapper.emitted('close')).toBeTruthy()
  })

  it('names the host by its domain too, for a hostname two hosts share', async () => {
    const wrapper = renderWithPlugins(VmRestoreWizard, {
      props: {
        open: true,
        agent: { ...AGENT, domain: 'lab.example' },
        domainName: 'web01',
        stagingDir: '/srv/vm-staging',
      },
    })
    await flushPromises()
    await startRestore(wrapper)
    await flushPromises()

    expect(apiClient.post).toHaveBeenNthCalledWith(
      1,
      expect.stringContaining('/restore'),
      expect.objectContaining({ hostname: 'virt-host-01', domain: 'lab.example' }),
    )
  })

  describe('older archives', () => {
    const runs = Array.from({ length: 60 }, (_, i) => ({
      ...REPORTS[0],
      id: 100 - i,
      archive_name: `archive-${i}`,
    }))

    function answerInPages(all: { archive_name: string | null }[]): void {
      vi.mocked(apiClient.get).mockImplementation(((
        _url: string,
        config: { params: { limit: number; offset: number } },
      ) => {
        const { limit, offset } = config.params
        return Promise.resolve({
          data: { reports: all.slice(offset, offset + limit), total: all.length },
        })
      }) as never)
    }

    it('can be loaded and chosen past the first page', async () => {
      answerInPages(runs)
      const wrapper = await mount()
      expect(wrapper.findAll('input[name="vm-restore-archive"]')).toHaveLength(50)

      await button(wrapper, 'Load 10 more runs')?.trigger('click')
      await flushPromises()

      const archives = wrapper.findAll('input[name="vm-restore-archive"]')
      expect(archives).toHaveLength(60)
      await archives[59].trigger('change')
      expect(button(wrapper, 'Next')?.attributes('disabled')).toBeUndefined()
      expect(button(wrapper, 'Load 10 more runs')).toBeUndefined()
    })

    it('are offered when none of the latest runs has one', async () => {
      answerInPages(runs.map((run, i) => (i < 50 ? { ...run, archive_name: null } : run)))
      const wrapper = await mount()
      expect(wrapper.text()).toContain("None of this host's 50 most recent runs has an archive.")

      await button(wrapper, 'Load 10 more runs')?.trigger('click')
      await flushPromises()
      expect(wrapper.findAll('input[name="vm-restore-archive"]')).toHaveLength(10)
    })
  })

  describe('leaving while it runs', () => {
    const QUESTION = 'Leave the restore?'

    beforeEach(() => {
      restoreOutcome = restoreRun({ status: 'running' })
    })

    async function running(): Promise<Awaited<ReturnType<typeof mount>>> {
      const wrapper = await mount()
      await startRestore(wrapper)
      await flushPromises()
      return wrapper
    }

    it('asks before the dialog closes, saying the machine will not be built', async () => {
      const wrapper = await running()
      await wrapper.find('.modal-close').trigger('click')

      expect(wrapper.text()).toContain(QUESTION)
      expect(wrapper.text()).toContain('The virtual machine will not be built')
      expect(wrapper.emitted('close')).toBeFalsy()

      await button(wrapper, 'Cancel')?.trigger('click')
      await flushPromises()
      expect(wrapper.text()).not.toContain(QUESTION)
      expect(wrapper.emitted('close')).toBeFalsy()

      wrapper.findComponent(BaseModal).vm.$emit('close')
      await flushPromises()
      await button(wrapper, 'Leave')?.trigger('click')
      await flushPromises()
      expect(wrapper.emitted('close')).toHaveLength(1)
    })

    it('says the build goes on once the files are in place', async () => {
      restoreOutcome = restoreRun({ status: 'success' })
      let build: (value: unknown) => void = () => undefined
      vi.mocked(apiClient.post).mockImplementation(((url: string) =>
        url.endsWith('/build')
          ? new Promise((resolve) => (build = resolve))
          : Promise.resolve({ data: restoreRun() })) as never)
      const wrapper = await running()
      wrapper.findComponent(BaseModal).vm.$emit('close')
      await flushPromises()
      expect(wrapper.text()).toContain('virt-host-01 goes on building the virtual machine')

      // The build ends while the question is open: the outcome is what is left to read.
      build({ data: OUTCOME })
      await flushPromises()
      expect(wrapper.text()).not.toContain(QUESTION)
      expect(wrapper.text()).toContain('Defined, shut off')
      expect(wrapper.emitted('close')).toBeFalsy()
    })

    it('holds a navigation until it is answered', async () => {
      const wrapper = await running()
      const router = wrapper.vm.$router
      const here = router.currentRoute.value.fullPath

      const stayed = router.push('/schedules')
      await flushPromises()
      expect(wrapper.text()).toContain(QUESTION)
      await button(wrapper, 'Cancel')?.trigger('click')
      await stayed
      expect(router.currentRoute.value.fullPath).toBe(here)

      const left = router.push('/schedules')
      await flushPromises()
      await button(wrapper, 'Leave')?.trigger('click')
      await left
      expect(router.currentRoute.value.fullPath).toBe('/schedules')
    })

    it('has the browser ask before the tab closes, only while it runs', async () => {
      const closeTab = (): boolean => {
        const event = new Event('beforeunload', { cancelable: true })
        window.dispatchEvent(event)
        return event.defaultPrevented
      }
      const idle = await mount()
      expect(closeTab()).toBe(false)
      idle.unmount()

      const wrapper = await running()
      expect(closeTab()).toBe(true)
      wrapper.unmount()
      expect(closeTab()).toBe(false)
    })
  })

  it('closes when the dialog itself is dismissed', async () => {
    const wrapper = await mount()
    wrapper.findComponent(BaseModal).vm.$emit('close')
    await flushPromises()

    expect(wrapper.emitted('close')).toBeTruthy()
  })
})
