// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises } from '@vue/test-utils'

vi.mock('../api/repoCopy', () => ({
  deleteRepoCopy: vi.fn(),
  getRepoCopy: vi.fn(),
  runRepoCopy: vi.fn(),
  updateRepoCopy: vi.fn(),
}))
vi.mock('../api/repos', () => ({ listRepos: vi.fn() }))
vi.mock('../composables/useWebSocket', () => import('../test-utils/wsMock'))
vi.mock('./CronBuilder.vue', () => ({
  default: {
    emits: ['update:modelValue'],
    template: `<div class="cron-stub" @click="$emit('update:modelValue', '0 7 * * *')" />`,
  },
}))

import { deleteRepoCopy, getRepoCopy, runRepoCopy, updateRepoCopy } from '../api/repoCopy'
import { listRepos } from '../api/repos'
import { renderWithPlugins } from '../test-utils'
import { findButton } from '../test-utils/dom'
import { repoCopyFixture } from '../test-utils/repoCopyFixtures'
import { repoFixture } from '../test-utils/repoFixtures'
import { pushWs, resetWsMock } from '../test-utils/wsMock'
import ConfirmDeleteDialog from './ConfirmDeleteDialog.vue'
import RepoCopyPane from './RepoCopyPane.vue'
import type { RepoCopyResponse } from '../types/generated'

async function mount(copy: RepoCopyResponse | null) {
  vi.mocked(getRepoCopy).mockResolvedValue(copy)
  const wrapper = renderWithPlugins(RepoCopyPane, { props: { repo: repoFixture({ id: 12 }) } })
  await flushPromises()
  return wrapper
}

type Pane = Awaited<ReturnType<typeof mount>>

const labels = (wrapper: Pane): string[] => wrapper.findAll('button').map((b) => b.text())
const target = (wrapper: Pane) => wrapper.find<HTMLSelectElement>('#repo-copy-target')

async function press(wrapper: Pane, label: RegExp): Promise<void> {
  await findButton(wrapper, label).trigger('click')
  await flushPromises()
}

async function submit(wrapper: Pane): Promise<void> {
  await wrapper.find('form').trigger('submit')
  await flushPromises()
}

describe('RepoCopyPane', () => {
  beforeEach(() => {
    resetWsMock()
    vi.clearAllMocks()
    vi.mocked(listRepos).mockResolvedValue([
      repoFixture({ id: 12, name: 'web' }),
      repoFixture({ id: 20, name: 'second-site' }),
      repoFixture({ id: 21, name: 'third-site' }),
    ])
  })

  it('sets up a copy to another repository', async () => {
    const wrapper = await mount(null)
    expect(labels(wrapper)).not.toContain('Copy now')
    expect(
      target(wrapper)
        .findAll('option')
        .map((option) => option.text()),
    ).toEqual(['Choose a repository', 'second-site', 'third-site'])

    await submit(wrapper)
    expect(updateRepoCopy).not.toHaveBeenCalled()

    await target(wrapper).setValue('20')
    await wrapper.find('#repo-copy-lag').setValue('')
    vi.mocked(updateRepoCopy).mockResolvedValue(
      repoCopyFixture({
        max_lag_hours: null,
        last_synced_at: null,
        copied_archives: 1,
        target_bytes: null,
      }),
    )
    await submit(wrapper)

    expect(updateRepoCopy).toHaveBeenCalledWith(12, {
      target_repo_id: 20,
      enabled: true,
      after_backup: true,
      cron_expression: '0 5 * * *',
      max_lag_hours: null,
    })
    expect(wrapper.text()).toContain('Never')
    expect(wrapper.text()).toMatch(/1\s+archive\s+to\s+second-site/)
    expect(wrapper.text()).not.toContain('Size of the target')
    expect(labels(wrapper)).toContain('Copy now')
  })

  it('shows where the copy stands', async () => {
    const wrapper = await mount(
      repoCopyFixture({ behind: true, last_error: 'the target is away', next_run_at: null }),
    )
    const text = wrapper.text()
    expect(text).toContain('Behind')
    expect(text).toContain('Not scheduled')
    expect(text).toContain('Size of the target')
    expect(text).toMatch(/12\s+archives\s+to\s+second-site/)
    expect(wrapper.find('.error-banner').text()).toContain('the target is away')
    expect(wrapper.find('a[href="/repos/20"]').exists()).toBe(true)
  })

  it('changes the settings, and keeps an edit when saving fails', async () => {
    const wrapper = await mount(repoCopyFixture({ max_lag_hours: 48 }))
    await wrapper.find('[role="switch"][aria-label="Copy by itself"]').trigger('click')
    await wrapper.find('[role="switch"][aria-label="Copy after each backup"]').trigger('click')
    await wrapper.find('.cron-stub').trigger('click')
    await wrapper.find('#repo-copy-lag').setValue('6')
    await target(wrapper).setValue('21')
    expect(wrapper.text()).toContain('Every archive is copied again')
    vi.mocked(updateRepoCopy).mockRejectedValueOnce(new Error('in circles'))
    await submit(wrapper)

    expect(updateRepoCopy).toHaveBeenCalledWith(
      12,
      expect.objectContaining({
        target_repo_id: 21,
        enabled: false,
        after_backup: false,
        cron_expression: '0 7 * * *',
        max_lag_hours: 6,
      }),
    )
    expect(wrapper.find('.form-error').text()).toContain('in circles')

    vi.mocked(getRepoCopy).mockResolvedValue(repoCopyFixture({ max_lag_hours: 6 }))
    pushWs('DataChanged', {})
    await flushPromises()
    expect(target(wrapper).element.value).toBe('21')

    await press(wrapper, /^Cancel$/)
    expect(target(wrapper).element.value).toBe('20')
    expect(wrapper.find('.form-error').exists()).toBe(false)
    vi.mocked(getRepoCopy).mockResolvedValue(repoCopyFixture({ max_lag_hours: 7 }))
    pushWs('DataChanged', {})
    await flushPromises()
    expect(wrapper.find<HTMLInputElement>('#repo-copy-lag').element.value).toBe('7')
  })

  it('starts copying and says when it cannot', async () => {
    const wrapper = await mount(repoCopyFixture())
    vi.mocked(getRepoCopy).mockResolvedValue(repoCopyFixture({ activity: 'running' }))
    await press(wrapper, /^Copy now$/)
    expect(runRepoCopy).toHaveBeenCalledWith(12)
    expect(findButton(wrapper, /^Copying\.\.\.$/).attributes('disabled')).toBeDefined()

    const other = await mount(repoCopyFixture())
    vi.mocked(runRepoCopy).mockRejectedValueOnce(new Error('already copied'))
    await press(other, /^Copy now$/)
    expect(other.find('.form-error').text()).toContain('already copied')
  })

  it('removes the copy after a confirmation', async () => {
    const wrapper = await mount(repoCopyFixture())
    const dialog = () => wrapper.findComponent(ConfirmDeleteDialog)
    await press(wrapper, /^Remove$/)
    dialog().vm.$emit('cancel')
    await flushPromises()
    expect(dialog().props('show')).toBe(false)

    await press(wrapper, /^Remove$/)
    vi.mocked(deleteRepoCopy).mockRejectedValueOnce(new Error('busy'))
    dialog().vm.$emit('confirm')
    await flushPromises()
    expect(dialog().props('error')).toBe('busy')
    dialog().vm.$emit('confirm')
    await flushPromises()
    expect(dialog().props('show')).toBe(false)
    expect(labels(wrapper)).not.toContain('Copy now')
  })

  it('reports what could not be loaded and follows the repository', async () => {
    vi.mocked(getRepoCopy).mockRejectedValueOnce(new Error('no way'))
    const wrapper = renderWithPlugins(RepoCopyPane, { props: { repo: repoFixture({ id: 12 }) } })
    expect(wrapper.text()).toContain('Loading repository copy...')
    await flushPromises()
    expect(wrapper.find('.error-banner').text()).toContain('no way')
    expect(wrapper.find('form').exists()).toBe(false)

    vi.mocked(listRepos).mockRejectedValueOnce(new Error('no list'))
    let first: (value: RepoCopyResponse) => void = () => {}
    vi.mocked(getRepoCopy).mockImplementationOnce(() => new Promise((done) => (first = done)))
    await wrapper.setProps({ repo: repoFixture({ id: 13 }) })
    vi.mocked(getRepoCopy).mockResolvedValue(null)
    await wrapper.setProps({ repo: repoFixture({ id: 14 }) })
    await flushPromises()
    first(repoCopyFixture())
    await flushPromises()
    expect(getRepoCopy).toHaveBeenLastCalledWith(14)
    expect(labels(wrapper)).not.toContain('Copy now')
    expect(wrapper.find('.form-error').text()).toContain('no list')
  })

  it('explains what switching it off means', async () => {
    const wrapper = await mount(repoCopyFixture())
    await wrapper.find('[aria-label="Help: copying by itself"]').trigger('click')
    expect(document.body.textContent + wrapper.text()).toContain('no alert is sent')
  })
})
