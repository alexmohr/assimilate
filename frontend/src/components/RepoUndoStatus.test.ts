// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, type VueWrapper } from '@vue/test-utils'

vi.mock('../api/appendOnly', () => ({
  putBackUndoneDeletes: vi.fn(),
  removeUndoneDeletes: vi.fn(),
}))

import { putBackUndoneDeletes, removeUndoneDeletes } from '../api/appendOnly'
import { renderWithPlugins } from '../test-utils'
import { clickButton, dialogButton } from '../test-utils/dom'
import RepoUndoStatus from './RepoUndoStatus.vue'
import type { UndoRunResponse } from '../types/generated'

function mount(undo: Partial<UndoRunResponse> = {}): VueWrapper {
  return renderWithPlugins(RepoUndoStatus, {
    props: {
      repoId: 7,
      undo: {
        id: 3,
        started_at: '2026-10-20T08:00:00Z',
        finished_at: '2026-10-20T08:01:00Z',
        requested_by: 'admin',
        state: 'done',
        target_transaction: 9,
        restored_archives: ['nas-1'],
        lost_archives: ['nas-3'],
        detail: null,
        files_set_aside: true,
        ...undo,
      },
    },
  })
}

describe('RepoUndoStatus', () => {
  beforeEach(() => {
    document.body.innerHTML = ''
    vi.mocked(putBackUndoneDeletes).mockReset().mockResolvedValue(undefined)
    vi.mocked(removeUndoneDeletes).mockReset().mockResolvedValue(undefined)
  })

  it('offers nothing once the files are gone', () => {
    const wrapper = mount({ state: 'put_back', files_set_aside: false })
    expect(wrapper.text()).toContain('Put back')
    expect(wrapper.findAll('button')).toHaveLength(0)
  })

  it('says why an undo failed', () => {
    const wrapper = mount({ state: 'failed', detail: 'The repository was put back as it was' })
    expect(wrapper.find('[role="alert"]').text()).toBe('The repository was put back as it was')
  })

  it.each([
    ['Put back', putBackUndoneDeletes],
    ['Remove files', removeUndoneDeletes],
  ])('asks before "%s"', async (label, call) => {
    const wrapper = mount()
    await clickButton(wrapper, label)
    expect(call).not.toHaveBeenCalled()
    dialogButton('Cancel').click()
    await flushPromises()
    expect(document.body.querySelector('.modal-dialog')).toBeNull()

    await clickButton(wrapper, label)
    dialogButton(label).click()
    await flushPromises()
    expect(call).toHaveBeenCalledWith(7)
    expect(wrapper.emitted('changed')).toHaveLength(1)
    expect(document.body.querySelector('.modal-dialog')).toBeNull()
  })

  it('shows why putting back was refused', async () => {
    vi.mocked(putBackUndoneDeletes).mockRejectedValue(new Error('the repository is busy'))
    const wrapper = mount()
    await clickButton(wrapper, 'Put back')
    dialogButton('Put back').click()
    await flushPromises()

    expect(document.body.querySelector('.form-error')?.textContent).toContain('is busy')
    expect(wrapper.emitted('changed')).toBeUndefined()
  })
})
