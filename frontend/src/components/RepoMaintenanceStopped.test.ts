// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, type VueWrapper } from '@vue/test-utils'

vi.mock('../api/appendOnly', () => ({
  planUndoDeletes: vi.fn(),
  resumeMaintenance: vi.fn(),
  undoDeletes: vi.fn(),
}))

import { planUndoDeletes, undoDeletes } from '../api/appendOnly'
import { renderWithPlugins } from '../test-utils'
import { clickButton, dialogButton } from '../test-utils/dom'
import RepoMaintenanceStopped from './RepoMaintenanceStopped.vue'
import type { MaintenanceStoppedResponse, UndoPlanResponse } from '../types/generated'

const PLAN: UndoPlanResponse = {
  target_transaction: 9,
  target_time: '2026-10-18T02:01:00Z',
  last_transaction: 13,
  restored_archives: ['nas-1'],
  lost_archives: ['nas-3'],
  missing_archives: ['nas-0'],
}

function mount(stopped: Partial<MaintenanceStoppedResponse> = {}): VueWrapper {
  return renderWithPlugins(RepoMaintenanceStopped, {
    props: {
      repoId: 7,
      busy: false,
      stopped: {
        since: '2026-10-19T04:31:00Z',
        vanished_archives: ['nas-1'],
        unreported_archives: [],
        deleted_data: null,
        ...stopped,
      },
    },
  })
}

function dialogText(): string {
  return document.body.querySelector('.modal-dialog')?.textContent ?? ''
}

describe('RepoMaintenanceStopped', () => {
  beforeEach(() => {
    document.body.innerHTML = ''
    vi.mocked(planUndoDeletes).mockReset().mockResolvedValue(PLAN)
    vi.mocked(undoDeletes).mockReset().mockResolvedValue(undefined)
  })

  it('says so when data is gone from archives still listed', () => {
    const wrapper = mount({
      vanished_archives: [],
      deleted_data: { objects: 12, found_at: '2026-10-19T04:31:00Z' },
    })
    expect(wrapper.text()).toContain('Data was deleted from archives that are still listed (12')
    expect(wrapper.text()).not.toContain('These archives are gone')
  })

  it('names archives no run wrote, which there is nothing to undo about', async () => {
    const wrapper = mount({ vanished_archives: [], unreported_archives: ['web-s3-x'] })
    expect(wrapper.text()).toContain('no backup run wrote them')
    expect(wrapper.text()).toContain('web-s3-x')
    expect(wrapper.text()).not.toContain('Undo deletes')
    expect(wrapper.text()).not.toContain('Nothing was written')

    await clickButton(wrapper, 'Accept and resume')
    expect(dialogText()).toContain('count as backups from now on')
    expect(dialogText()).not.toContain('what is missing is gone')
  })

  it('shows what an undo would do before anything changes', async () => {
    const wrapper = mount()
    await clickButton(wrapper, 'Undo deletes')

    expect(planUndoDeletes).toHaveBeenCalledWith(7)
    expect(undoDeletes).not.toHaveBeenCalled()
    expect(dialogText()).toContain('goes back to transaction 9')
    expect(dialogText()).toContain('It is at transaction 13 now')
    expect(dialogText()).toMatch(/Archives that come back\s*nas-1/)
    expect(dialogText()).toMatch(/Archives that stay gone\s*nas-0/)
    expect(dialogText()).toMatch(/Later backups that are lost\s*nas-3/)
  })

  it('says so when nothing is lost and only data comes back', async () => {
    vi.mocked(planUndoDeletes).mockResolvedValue({
      ...PLAN,
      target_time: null,
      restored_archives: [],
      lost_archives: [],
      missing_archives: [],
    })
    await clickButton(mount(), 'Undo deletes')

    expect(dialogText()).toContain('goes back to transaction 9.')
    expect(dialogText()).toContain('archives that are still listed comes back')
    expect(dialogText()).toContain('No later backup is lost.')
    expect(dialogText()).not.toContain('Archives that stay gone')
  })

  it('closes the plan with the button in its header too', async () => {
    const wrapper = mount()
    await clickButton(wrapper, 'Undo deletes')
    document.body.querySelector<HTMLButtonElement>('.modal-dialog [aria-label="Close"]')?.click()
    await flushPromises()
    expect(dialogText()).toBe('')
    expect(undoDeletes).not.toHaveBeenCalled()
  })

  it('starts the undo that was shown', async () => {
    const wrapper = mount()
    await clickButton(wrapper, 'Undo deletes')
    dialogButton('Undo deletes').click()
    await flushPromises()

    expect(undoDeletes).toHaveBeenCalledWith(7, { target_transaction: 9, last_transaction: 13 })
    expect(wrapper.emitted('changed')).toHaveLength(1)
    expect(dialogText()).toBe('')
  })

  it('says why the deletes cannot be undone', async () => {
    vi.mocked(planUndoDeletes).mockRejectedValue(new Error('written with full access since'))
    const wrapper = mount()
    await clickButton(wrapper, 'Undo deletes')

    expect(dialogText()).toContain('written with full access since')
    expect(() => dialogButton('Undo deletes')).toThrow()
    dialogButton('Cancel').click()
    await flushPromises()
    expect(dialogText()).toBe('')
  })

  it('asks to look again when the repository changed in the meantime', async () => {
    vi.mocked(undoDeletes).mockRejectedValue(new Error('the repository has changed'))
    const wrapper = mount()
    await clickButton(wrapper, 'Undo deletes')
    dialogButton('Undo deletes').click()
    await flushPromises()

    expect(dialogText()).toContain('the repository has changed')
    expect(wrapper.emitted('changed')).toBeUndefined()

    dialogButton('Look again').click()
    await flushPromises()
    expect(planUndoDeletes).toHaveBeenCalledTimes(2)
    expect(dialogText()).not.toContain('the repository has changed')
    dialogButton('Undo deletes')
  })

  it('ignores a plan from before the dialog was opened again', async () => {
    let answerFirst: (plan: UndoPlanResponse) => void = () => undefined
    let failSecond: (reason: Error) => void = () => undefined
    vi.mocked(planUndoDeletes)
      .mockReturnValueOnce(new Promise((resolve) => (answerFirst = resolve)))
      .mockReturnValueOnce(new Promise((_, reject) => (failSecond = reject)))
      .mockResolvedValueOnce({ ...PLAN, target_transaction: 11 })
    const wrapper = mount()
    for (let i = 0; i < 2; i++) {
      await clickButton(wrapper, 'Undo deletes')
      expect(dialogText()).toContain('Nothing is changed')
      dialogButton('Cancel').click()
      await flushPromises()
    }
    await clickButton(wrapper, 'Undo deletes')
    answerFirst(PLAN)
    failSecond(new Error('late'))
    await flushPromises()

    expect(dialogText()).toContain('goes back to transaction 11')
    expect(dialogText()).not.toContain('late')
  })
})
