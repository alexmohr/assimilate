// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises } from '@vue/test-utils'

vi.mock('../api/offsite', () => ({
  deleteOffsiteCopy: vi.fn(),
  getOffsiteCopy: vi.fn(),
  runOffsiteCopy: vi.fn(),
  updateOffsiteCopy: vi.fn(),
}))
vi.mock('../utils/logger', () => ({ logger: { error: vi.fn() } }))
vi.mock('../composables/useWebSocket', () => import('../test-utils/wsMock'))
vi.mock('./CronBuilder.vue', () => ({ default: { template: '<div class="cron-stub" />' } }))

import {
  deleteOffsiteCopy,
  getOffsiteCopy,
  runOffsiteCopy,
  updateOffsiteCopy,
} from '../api/offsite'
import { logger } from '../utils/logger'
import { renderWithPlugins } from '../test-utils'
import { findButton } from '../test-utils/dom'
import { offsiteCopyFixture } from '../test-utils/offsiteFixtures'
import { repoFixture } from '../test-utils/repoFixtures'
import { pushWs, resetWsMock } from '../test-utils/wsMock'
import ConfirmDeleteDialog from './ConfirmDeleteDialog.vue'
import RepoOffsitePane from './RepoOffsitePane.vue'
import type { ActiveRepoOp } from '../types/repo'
import type { OffsiteCopyResponse } from '../types/generated'

async function mount(copy: OffsiteCopyResponse | null, currentOp: ActiveRepoOp | null = null) {
  vi.mocked(getOffsiteCopy).mockResolvedValue(copy)
  const wrapper = renderWithPlugins(RepoOffsitePane, {
    props: { repo: repoFixture({ id: 12 }), currentOp },
  })
  await flushPromises()
  return wrapper
}

type Pane = Awaited<ReturnType<typeof mount>>

/** The dialog titled `title`, whether or not it is open. */
function dialog(wrapper: Pane, title: string) {
  const found = wrapper
    .findAllComponents(ConfirmDeleteDialog)
    .find((candidate) => candidate.props('title') === title)
  if (!found) throw new Error(`no dialog ${title}`)
  return found
}

function hasButton(wrapper: Pane, label: string): boolean {
  return wrapper.findAll('button').some((button) => button.text() === label)
}

async function type(wrapper: Pane, id: string, value: string): Promise<void> {
  await wrapper.find(`#offsite-${id}`).setValue(value)
}

async function submit(wrapper: Pane): Promise<void> {
  await wrapper.find('form').trigger('submit')
  await flushPromises()
}

describe('RepoOffsitePane', () => {
  beforeEach(() => {
    resetWsMock()
    vi.clearAllMocks()
  })

  it('shows a load failure instead of the pane', async () => {
    vi.mocked(getOffsiteCopy).mockRejectedValueOnce(new Error('no way'))
    const wrapper = renderWithPlugins(RepoOffsitePane, {
      props: { repo: repoFixture({ id: 12 }), currentOp: null },
    })
    await flushPromises()
    expect(wrapper.find('.error-banner').text()).toContain('no way')
    expect(wrapper.find('form').exists()).toBe(false)

    await wrapper.setProps({ repo: repoFixture({ id: 13 }) })
    await flushPromises()
    expect(getOffsiteCopy).toHaveBeenLastCalledWith(13)
  })

  it('offers only the settings until a copy is set up', async () => {
    const wrapper = await mount(null)

    expect(hasButton(wrapper, 'Copy now')).toBe(false)
    expect(hasButton(wrapper, 'Remove')).toBe(false)
    expect(wrapper.find('#offsite-secret').attributes('required')).toBeDefined()

    await type(wrapper, 'endpoint', 'https://s3.example.com')
    await type(wrapper, 'bucket', 'backups')
    await type(wrapper, 'key-id', 'AKID')
    await type(wrapper, 'secret', 'hunter2')
    vi.mocked(updateOffsiteCopy).mockResolvedValue(
      offsiteCopyFixture({ last_synced_at: null, synced_bytes: null, uploaded_bytes: null }),
    )
    await submit(wrapper)

    expect(updateOffsiteCopy).toHaveBeenCalledWith(12, {
      enabled: true,
      endpoint: 'https://s3.example.com',
      region: 'us-east-1',
      bucket: 'backups',
      prefix: 'assimilate/repo-12',
      access_key_id: 'AKID',
      secret_access_key: 'hunter2',
      cron_expression: '0 5 * * *',
      after_maintenance: true,
      max_lag_hours: 48,
    })
    expect(wrapper.text()).toContain('Never')
    expect(wrapper.text()).not.toContain('Size in the bucket')
    expect(wrapper.find<HTMLInputElement>('#offsite-secret').element.value).toBe('')
    expect(hasButton(wrapper, 'Copy now')).toBe(true)
  })

  it('shows where the copy stands', async () => {
    const wrapper = await mount(offsiteCopyFixture({ behind: true }))
    const text = wrapper.text()
    expect(text).toContain('Behind')
    expect(text).toContain('12 files')
    expect(text).toContain('Uploaded last time')

    const paused = await mount(offsiteCopyFixture({ enabled: false, next_run_at: null }))
    expect(paused.text()).toContain('Not scheduled')
    expect(paused.text()).not.toContain('Behind')
  })

  it('starts a copy and says when it cannot', async () => {
    const wrapper = await mount(offsiteCopyFixture({ last_outcome: 'failed', last_error: 'down' }))
    expect(wrapper.find('.error-banner').text()).toContain('down')

    await findButton(wrapper, /^Copy now$/).trigger('click')
    await flushPromises()
    expect(runOffsiteCopy).toHaveBeenCalledWith(12, { accept_changes: false })

    vi.mocked(runOffsiteCopy).mockRejectedValueOnce(new Error('already running'))
    await findButton(wrapper, /^Copy now$/).trigger('click')
    await flushPromises()
    expect(wrapper.find('.form-error').text()).toContain('already running')
  })

  it('is busy while a copy runs', async () => {
    const op: ActiveRepoOp = {
      kind: 'offsite_copy',
      actor: 'admin',
      started_at: '2026-12-25T05:00:00Z',
    }
    const wrapper = await mount(offsiteCopyFixture(), op)
    expect(findButton(wrapper, /^Copying\.\.\.$/).attributes('disabled')).toBeDefined()
  })

  it('copies a repository that lost data only after a confirmation', async () => {
    const wrapper = await mount(
      offsiteCopyFixture({ last_outcome: 'needs_confirmation', last_error: 'it shrank' }),
    )
    expect(wrapper.find('.callout--warning').text()).toContain('it shrank')
    const title = 'Copy a repository that lost data'

    await findButton(wrapper, /^Copy it anyway$/).trigger('click')
    expect(dialog(wrapper, title).props('show')).toBe(true)
    dialog(wrapper, title).vm.$emit('cancel')
    await flushPromises()
    expect(dialog(wrapper, title).props('show')).toBe(false)
    expect(runOffsiteCopy).not.toHaveBeenCalled()

    await findButton(wrapper, /^Copy it anyway$/).trigger('click')
    dialog(wrapper, title).vm.$emit('confirm')
    await flushPromises()
    expect(runOffsiteCopy).toHaveBeenCalledWith(12, { accept_changes: true })
    expect(dialog(wrapper, title).props('show')).toBe(false)
  })

  it('keeps the stored secret unless a new one or another endpoint is entered', async () => {
    const wrapper = await mount(offsiteCopyFixture())
    expect(wrapper.find('#offsite-secret').attributes('required')).toBeUndefined()
    await wrapper.find('[role="switch"][aria-label="Scheduled copies"]').trigger('click')
    await wrapper.find('[role="switch"][aria-label="Copy after maintenance"]').trigger('click')
    await type(wrapper, 'region', 'us-west-1')
    await type(wrapper, 'prefix', 'other')
    await type(wrapper, 'lag', '')
    vi.mocked(updateOffsiteCopy).mockRejectedValueOnce(new Error('bad region'))
    await submit(wrapper)

    expect(updateOffsiteCopy).toHaveBeenCalledWith(
      12,
      expect.objectContaining({
        enabled: false,
        after_maintenance: false,
        region: 'us-west-1',
        prefix: 'other',
        secret_access_key: null,
        max_lag_hours: null,
      }),
    )
    expect(wrapper.find('.form-error').text()).toContain('bad region')

    await type(wrapper, 'endpoint', 'https://s3.elsewhere.example')
    expect(wrapper.find('#offsite-secret').attributes('required')).toBeDefined()
    await findButton(wrapper, /^Cancel$/).trigger('click')
    expect(wrapper.find<HTMLInputElement>('#offsite-region').element.value).toBe('eu-central-1')
    expect(wrapper.find('.form-error').exists()).toBe(false)
  })

  it('takes over changes from the server, but not over an edit', async () => {
    const wrapper = await mount(offsiteCopyFixture())
    const bucket = () => wrapper.find<HTMLInputElement>('#offsite-bucket').element.value

    vi.mocked(getOffsiteCopy).mockResolvedValue(offsiteCopyFixture({ bucket: 'second' }))
    pushWs('DataChanged', {})
    await flushPromises()
    expect(bucket()).toBe('second')

    await type(wrapper, 'bucket', 'mine')
    vi.mocked(getOffsiteCopy).mockResolvedValue(offsiteCopyFixture({ bucket: 'third' }))
    pushWs('DataChanged', {})
    await flushPromises()
    expect(bucket()).toBe('mine')

    vi.mocked(getOffsiteCopy).mockRejectedValue(new Error('gone'))
    pushWs('DataChanged', {})
    await flushPromises()
    expect(logger.error).toHaveBeenCalled()
    expect(wrapper.find('.error-banner').exists()).toBe(false)
  })

  it('explains the settings whose effect is not obvious', async () => {
    const wrapper = await mount(offsiteCopyFixture())
    for (const [label, text] of [
      ['scheduled copies', 'only copied when you press Copy now'],
      ['folder in the bucket', 'must be empty before the first copy'],
      ['copying after maintenance', 'maintenance of an append-only repository'],
    ]) {
      await wrapper.find(`[aria-label="Help: ${label}"]`).trigger('click')
      expect(document.body.textContent + wrapper.text()).toContain(text)
    }
  })

  it('removes the copy after a confirmation', async () => {
    const wrapper = await mount(offsiteCopyFixture())
    const remove = () => dialog(wrapper, 'Remove offsite copy')
    await findButton(wrapper, /^Remove$/).trigger('click')
    expect(remove().props('show')).toBe(true)
    remove().vm.$emit('cancel')
    await flushPromises()
    expect(remove().props('show')).toBe(false)

    await findButton(wrapper, /^Remove$/).trigger('click')
    vi.mocked(deleteOffsiteCopy).mockRejectedValueOnce(new Error('busy'))
    remove().vm.$emit('confirm')
    await flushPromises()
    expect(remove().props('error')).toBe('busy')

    remove().vm.$emit('confirm')
    await flushPromises()
    expect(remove().props('show')).toBe(false)
    expect(hasButton(wrapper, 'Copy now')).toBe(false)
  })
})
