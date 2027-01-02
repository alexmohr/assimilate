// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises } from '@vue/test-utils'

vi.mock('../api/appendOnly', () => ({
  deleteArchiveNow: vi.fn(),
  keepArchive: vi.fn(),
  planUndoDeletes: vi.fn(),
  putBackUndoneDeletes: vi.fn(),
  removeUndoneDeletes: vi.fn(),
  undoDeletes: vi.fn(),
  resumeMaintenance: vi.fn(),
  runMaintenance: vi.fn(),
  setMaintenanceSnapshot: vi.fn(),
  takeSnapshotNow: vi.fn(),
  updateMaintenance: vi.fn(),
}))
// The real builder talks to the server's cron preview; the panel only needs
// its v-model.
vi.mock('./CronBuilder.vue', () => import('../test-utils/cronBuilderStub'))

import {
  keepArchive,
  putBackUndoneDeletes,
  resumeMaintenance,
  runMaintenance,
  setMaintenanceSnapshot,
  updateMaintenance,
} from '../api/appendOnly'
import { useToast } from '../composables/useToast'
import { renderWithPlugins } from '../test-utils'
import { appendOnlyStatusFixture, pendingDeletionFixture } from '../test-utils/appendOnlyFixtures'
import { dialogButton, findButton } from '../test-utils/dom'
import { useSystemModeStore } from '../stores/systemMode'
import RepoMaintenancePanel from './RepoMaintenancePanel.vue'
import type { AppendOnlyStatusResponse } from '../types/generated'

function mount(status: AppendOnlyStatusResponse = appendOnlyStatusFixture(), running = false) {
  return renderWithPlugins(RepoMaintenancePanel, {
    props: { repoId: 7, status, maintenance: status.maintenance, running },
  })
}

const STOPPED = appendOnlyStatusFixture({
  maintenance: {
    cron_expression: '30 4 * * 0',
    check_before_prune: true,
    snapshot: null,
    deletion_delay_days: 7,
    next_run_at: null,
    last_run_at: '2026-10-19T04:30:00Z',
    stopped: {
      since: '2026-10-19T04:31:00Z',
      vanished_archives: ['nas-2026-10-17T02:00', 'nas-2026-10-18T02:00'],
      unreported_archives: [],
      deleted_data: null,
    },
  },
})

describe('RepoMaintenancePanel', () => {
  beforeEach(() => {
    document.body.innerHTML = ''
    vi.mocked(keepArchive).mockReset().mockResolvedValue(undefined)
    vi.mocked(runMaintenance).mockReset().mockResolvedValue(undefined)
    vi.mocked(resumeMaintenance).mockReset()
    vi.mocked(updateMaintenance).mockReset()
  })

  it('shows the schedule and the last run', () => {
    const wrapper = mount()
    expect((wrapper.find('.cron-stub').element as HTMLInputElement).value).toBe('30 4 * * 0')
    expect(wrapper.text()).toContain('Next run')
    expect(wrapper.text()).toContain('Last run')
    expect(wrapper.find('.callout--warning').exists()).toBe(false)
  })

  it('shows a schedule it has no words for as the expression', async () => {
    const wrapper = mount()
    await wrapper.find('.cron-stub').setValue('0 2 * 6 *')
    expect(wrapper.find('.field-hint').text()).toBe('0 2 * 6 *')
  })

  it('starts a run in the background', async () => {
    const wrapper = mount()
    await findButton(wrapper, /Run maintenance now/).trigger('click')
    await flushPromises()

    expect(runMaintenance).toHaveBeenCalledWith(7)
    expect(wrapper.emitted('changed')).toHaveLength(1)
  })

  it('cannot start a second run while one is in progress', () => {
    const button = findButton(mount(appendOnlyStatusFixture(), true), /Running/)
    expect(button.attributes('disabled')).toBeDefined()
  })

  it('offers saving only after the schedule changed, and sends both fields', async () => {
    const next = appendOnlyStatusFixture()
    vi.mocked(updateMaintenance).mockResolvedValue(next)
    const wrapper = mount()
    expect(wrapper.text()).not.toContain('Save schedule')

    await wrapper.find('.cron-stub').setValue('0 3 * * *')
    await wrapper.find('[role="switch"]').trigger('click')
    await findButton(wrapper, /Save schedule/).trigger('click')
    await flushPromises()

    expect(updateMaintenance).toHaveBeenCalledWith(7, {
      cron_expression: '0 3 * * *',
      check_before_prune: false,
      deletion_delay_days: 7,
      current_password: null,
    })
    expect(wrapper.emitted('status')).toEqual([[next]])
  })

  it('hands on the status after the snapshot login is changed', async () => {
    const next = appendOnlyStatusFixture()
    vi.mocked(setMaintenanceSnapshot).mockResolvedValue(next)
    const status = appendOnlyStatusFixture()
    const wrapper = renderWithPlugins(RepoMaintenancePanel, {
      props: {
        repoId: 7,
        status,
        maintenance: {
          ...status.maintenance!,
          snapshot: { ssh_host: 'nas.lan', ssh_port: 22, ssh_user: 'snap' },
        },
        running: false,
      },
    })
    await wrapper.find('[role="switch"][aria-label="Take a snapshot first"]').trigger('click')
    await findButton(wrapper, /Save snapshot settings/).trigger('click')
    await flushPromises()

    expect(setMaintenanceSnapshot).toHaveBeenCalledWith(7, { login: null })
    expect(wrapper.emitted('status')).toEqual([[next]])
  })

  it('shows the server error for a bad cron expression', async () => {
    vi.mocked(updateMaintenance).mockRejectedValue(new Error('invalid cron expression'))
    const wrapper = mount()
    await wrapper.find('.cron-stub').setValue('nonsense')
    await findButton(wrapper, /Save schedule/).trigger('click')
    await flushPromises()

    expect(wrapper.find('.form-error').text()).toContain('invalid cron expression')
  })

  it('puts the schedule back on cancel', async () => {
    const wrapper = mount()
    await wrapper.find('.cron-stub').setValue('0 3 * * *')
    await findButton(wrapper, /Cancel/).trigger('click')
    expect((wrapper.find('.cron-stub').element as HTMLInputElement).value).toBe('30 4 * * 0')
  })

  it('shows how the latest undo of deletes went, and waits while one runs', () => {
    const undo = {
      id: 3,
      started_at: '2026-10-20T08:00:00Z',
      finished_at: null,
      requested_by: 'admin',
      state: 'running' as const,
      target_transaction: 9,
      restored_archives: ['nas-1'],
      lost_archives: [],
      detail: null,
      files_set_aside: false,
    }
    const wrapper = mount({ ...STOPPED, undo })
    expect(wrapper.text()).toContain('Back to transaction 9, by admin')
    for (const label of [/Undo deletes/, /Accept and resume/]) {
      expect(findButton(wrapper, label).attributes('disabled')).toBeDefined()
    }
  })

  it('tells the pane when an undo is put back', async () => {
    vi.mocked(putBackUndoneDeletes).mockResolvedValue(undefined)
    const wrapper = mount(
      appendOnlyStatusFixture({
        undo: {
          id: 3,
          started_at: '2026-10-20T08:00:00Z',
          finished_at: '2026-10-20T08:01:00Z',
          requested_by: 'admin',
          state: 'done',
          target_transaction: 9,
          restored_archives: ['nas-1'],
          lost_archives: [],
          detail: null,
          files_set_aside: true,
        },
      }),
    )
    await findButton(wrapper, /Put back/).trigger('click')
    dialogButton('Put back').click()
    await flushPromises()

    expect(putBackUndoneDeletes).toHaveBeenCalledWith(7)
    expect(wrapper.emitted('changed')).toHaveLength(1)
  })

  describe('how long deleted archives are kept', () => {
    const DAYS = '#deletion-delay-days'
    const PASSWORD = '#deletion-delay-password'

    function saved(): unknown {
      return vi.mocked(updateMaintenance).mock.calls[0]?.[1]
    }

    beforeEach(() => {
      vi.mocked(updateMaintenance).mockResolvedValue(appendOnlyStatusFixture())
    })

    it('can be made longer without a password', async () => {
      const wrapper = mount()
      await wrapper.find(DAYS).setValue('30')
      expect(wrapper.find(PASSWORD).exists()).toBe(false)
      await findButton(wrapper, /Save schedule/).trigger('click')
      await flushPromises()

      expect(saved()).toMatchObject({ deletion_delay_days: 30, current_password: null })
    })

    it('takes the password to be made shorter', async () => {
      const wrapper = mount()
      await wrapper.find(DAYS).setValue('0')
      const save = findButton(wrapper, /Save schedule/)
      expect(save.attributes('disabled')).toBeDefined()

      await wrapper.find(PASSWORD).setValue('secret')
      await save.trigger('click')
      await flushPromises()

      expect(saved()).toMatchObject({ deletion_delay_days: 0, current_password: 'secret' })
      expect((wrapper.find(PASSWORD).element as HTMLInputElement).value).toBe('')
    })

    it('asks for no password in the desktop app', async () => {
      const wrapper = mount()
      useSystemModeStore().mode = 'desktop'
      await wrapper.find(DAYS).setValue('1')
      expect(wrapper.find(PASSWORD).exists()).toBe(false)
    })

    it.each(['', '-1', '91', '1.5'])('refuses %j days', async (days) => {
      const wrapper = mount()
      await wrapper.find(DAYS).setValue(days)
      expect(findButton(wrapper, /Save schedule/).attributes('disabled')).toBeDefined()
    })

    it('is explained behind its help hint', async () => {
      const wrapper = mount()
      await wrapper.find('[aria-label="Help: keeping deleted archives"]').trigger('click')
      expect(wrapper.find('.help-hint-pop').text()).toContain('0 deletes right away')
    })

    it('opens the dialog to delete a waiting archive now', async () => {
      const wrapper = mount(
        appendOnlyStatusFixture({ pending_deletions: [pendingDeletionFixture()] }),
      )
      await wrapper.find('[aria-label="Delete old now"]').trigger('click')
      const dialog = wrapper.findComponent({ name: 'DeleteArchiveNowDialog' })
      expect(dialog.props()).toMatchObject({ repoId: 7, archiveName: 'old' })

      dialog.vm.$emit('started')
      dialog.vm.$emit('close')
      await flushPromises()
      expect(wrapper.emitted('changed')).toHaveLength(1)
      expect(dialog.props('archiveName')).toBeNull()
    })
  })

  describe('when maintenance stopped', () => {
    it('names the archives that vanished and blocks a manual run', () => {
      const wrapper = mount(STOPPED)
      const callout = wrapper.find('.callout--warning')
      expect(callout.text()).toContain('Maintenance stopped')
      expect(callout.text()).toContain('nas-2026-10-17T02:00')
      expect(callout.text()).toContain('nas-2026-10-18T02:00')
      expect(callout.text()).toContain('Nothing was written')
      expect(findButton(wrapper, /Run maintenance now/).attributes('disabled')).toBeDefined()
    })

    it('explains the consequence before resuming', async () => {
      const wrapper = mount(STOPPED)
      await findButton(wrapper, /Accept and resume/).trigger('click')

      expect(document.body.textContent).toContain('only really gone once maintenance next writes')
      expect(document.body.textContent).toContain('roll the repository back on the host first')
      expect(resumeMaintenance).not.toHaveBeenCalled()
    })

    it('resumes once confirmed', async () => {
      const resumed = appendOnlyStatusFixture()
      vi.mocked(resumeMaintenance).mockResolvedValue(resumed)
      const wrapper = mount(STOPPED)
      await findButton(wrapper, /Accept and resume/).trigger('click')
      dialogButton('Accept and resume').click()
      await flushPromises()

      expect(resumeMaintenance).toHaveBeenCalledWith(7)
      expect(wrapper.emitted('status')).toEqual([[resumed]])
    })

    it('shows why resuming failed and stays open', async () => {
      vi.mocked(resumeMaintenance).mockRejectedValue(new Error('not stopped'))
      const wrapper = mount(STOPPED)
      await findButton(wrapper, /Accept and resume/).trigger('click')
      dialogButton('Accept and resume').click()
      await flushPromises()

      expect(document.body.querySelector('.modal-dialog .form-error')?.textContent).toContain(
        'not stopped',
      )
    })
  })

  it('keeps a queued archive through the pending deletions table', async () => {
    const status = appendOnlyStatusFixture({
      pending_deletions: [pendingDeletionFixture({ archive_name: 'photos-import-test' })],
    })
    const wrapper = mount(status)
    await wrapper.find('tbody button').trigger('click')
    await flushPromises()

    expect(keepArchive).toHaveBeenCalledWith(7, 'photos-import-test')
    expect(wrapper.emitted('changed')).toHaveLength(1)
  })

  function toastMessages(): string[] {
    return useToast().toasts.value.map((t) => t.message)
  }

  it('reports a run that could not be started', async () => {
    useToast().toasts.value = []
    vi.mocked(runMaintenance).mockRejectedValue(new Error('already running'))
    const wrapper = mount()
    await findButton(wrapper, /Run maintenance now/).trigger('click')
    await flushPromises()

    expect(toastMessages()).toContain('already running')
    expect(wrapper.emitted('changed')).toBeUndefined()
  })

  it('reports an archive that could not be kept', async () => {
    useToast().toasts.value = []
    vi.mocked(keepArchive).mockRejectedValue(new Error('gone already'))
    const wrapper = mount(
      appendOnlyStatusFixture({
        pending_deletions: [pendingDeletionFixture({ archive_name: 'photos-import-test' })],
      }),
    )
    await wrapper.find('tbody button').trigger('click')
    await flushPromises()

    expect(toastMessages()).toContain('gone already')
    expect(wrapper.emitted('changed')).toBeUndefined()
  })

  it('follows a schedule change from the server when the form is untouched', async () => {
    const wrapper = mount()
    const changed = appendOnlyStatusFixture()
    await wrapper.setProps({
      maintenance: { ...changed.maintenance!, cron_expression: '0 5 * * 1' },
    })
    expect((wrapper.find('.cron-stub').element as HTMLInputElement).value).toBe('0 5 * * 1')
  })

  it('keeps unsaved edits when the server schedule changes underneath', async () => {
    const wrapper = mount()
    await wrapper.find('.cron-stub').setValue('0 3 * * *')
    await wrapper.setProps({
      maintenance: { ...appendOnlyStatusFixture().maintenance!, cron_expression: '0 5 * * 1' },
    })
    expect((wrapper.find('.cron-stub').element as HTMLInputElement).value).toBe('0 3 * * *')
  })

  it('explains what the schedule covers behind its help hint', async () => {
    const wrapper = mount()
    await wrapper.find('[aria-label="Help: maintenance schedule"]').trigger('click')
    expect(wrapper.find('.help-hint-pop').text()).toContain('prunes, compacts')
  })

  it('closes the resume dialog without resuming on cancel', async () => {
    const wrapper = mount(STOPPED)
    await findButton(wrapper, /Accept and resume/).trigger('click')
    dialogButton('Cancel').click()
    await flushPromises()

    expect(resumeMaintenance).not.toHaveBeenCalled()
    expect(document.body.querySelector('.modal-dialog')).toBeNull()
  })
})
