// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount, RouterLinkStub, type VueWrapper } from '@vue/test-utils'
import { makeArchiveMount } from '../test-utils/archiveMount'

import { pushWs, resetWsMock, setWsStatus } from '../test-utils/wsMock'
vi.mock('../composables/useWebSocket', () => import('../test-utils/wsMock'))
vi.mock('../api/mounts', () => ({ listMounts: vi.fn(), unmountArchive: vi.fn() }))
vi.mock('../utils/logger', () => ({ logger: { warn: vi.fn(), error: vi.fn() } }))
const toastError = vi.fn()
vi.mock('../composables/useToast', () => ({ useToast: () => ({ error: toastError }) }))

import { listMounts, unmountArchive } from '../api/mounts'
import { logger } from '../utils/logger'
import type { ArchiveMount } from '../types/generated'
import MountsPanel from './MountsPanel.vue'

async function mountPanel(
  mounts: ArchiveMount[],
  props: { repoId?: number; repoIds?: number[]; agentId?: number; isAdmin?: boolean } = {},
): Promise<VueWrapper> {
  vi.mocked(listMounts).mockResolvedValue(mounts)
  const wrapper = mount(MountsPanel, {
    props: { isAdmin: true, ...props },
    global: { stubs: { RouterLink: RouterLinkStub } },
  })
  await flushPromises()
  return wrapper
}

function rows(wrapper: VueWrapper): string[] {
  return wrapper.findAll('.mount-row').map((row) => row.text())
}

describe('MountsPanel', () => {
  beforeEach(() => {
    vi.resetAllMocks()
    resetWsMock()
  })

  it('shows nothing while nothing is mounted here', async () => {
    const wrapper = await mountPanel([makeArchiveMount({ repo_id: 6 })], { repoId: 5 })
    expect(wrapper.find('[data-testid="mounts-panel"]').exists()).toBe(false)
  })

  it('shows on a repository what is mounted where, and what it holds up', async () => {
    const wrapper = await mountPanel([makeArchiveMount()], { repoId: 5 })
    const [row] = rows(wrapper)
    expect(row).toContain('web-01-2026-05-30')
    expect(row).toContain('Mounted')
    expect(row).toContain('/run/assimilate/mounts/5/web-01-2026-05-30')
    expect(row).toContain('on web-01')
    expect(row).toContain('by admin')
    expect(row).toContain('unmounts after 30 min unused')
    expect(row).not.toContain('nas-daily')
    expect(wrapper.text()).toContain('Backups and maintenance of the repository wait')
  })

  it('shows on an agent which repository a mount is from', async () => {
    const other = makeArchiveMount({ id: 'other', agent_id: 4 })
    const whole = makeArchiveMount({ archive_name: null, requested_by: null })
    const wrapper = await mountPanel([other, whole], { agentId: 3 })
    expect(rows(wrapper)).toHaveLength(1)
    const [row] = rows(wrapper)
    expect(row).toContain('All archives')
    expect(row).not.toContain(' by ')
    expect(row).not.toContain('on web-01')
    const link = wrapper.getComponent(RouterLinkStub)
    expect(link.props('to')).toBe('/repos/5')
    expect(link.text()).toBe('nas-daily')
  })

  it('shows on a schedule the mounts of each of its repositories, and names them', async () => {
    const wrapper = await mountPanel(
      [
        makeArchiveMount({ id: 'a', repo_id: 5 }),
        makeArchiveMount({ id: 'b', repo_id: 6, repo_name: 'offsite' }),
        makeArchiveMount({ id: 'c', repo_id: 7, repo_name: 'unrelated' }),
      ],
      { repoIds: [5, 6] },
    )
    expect(wrapper.findAllComponents(RouterLinkStub).map((link) => link.text())).toEqual([
      'nas-daily',
      'offsite',
    ])
    expect(rows(wrapper)[0]).toContain('on web-01')
  })

  it('unmounts, and reads the list again', async () => {
    const wrapper = await mountPanel([makeArchiveMount()])
    vi.mocked(unmountArchive).mockResolvedValue()
    vi.mocked(listMounts).mockResolvedValue([makeArchiveMount({ status: 'unmounting' })])
    const button = wrapper.get('button')
    expect(button.text()).toBe('Unmount')

    await button.trigger('click')
    expect(button.text()).toBe('Unmounting...')
    await flushPromises()

    expect(unmountArchive).toHaveBeenCalledWith(makeArchiveMount().id)
    expect(button.text()).toBe('Unmounting...')
    expect(button.attributes('disabled')).toBeDefined()
  })

  it('says why an unmount was refused and offers it again', async () => {
    const wrapper = await mountPanel([makeArchiveMount()])
    vi.mocked(unmountArchive).mockRejectedValue(new Error('the agent is not connected'))
    await wrapper.get('button').trigger('click')
    await flushPromises()

    expect(toastError).toHaveBeenCalledWith('the agent is not connected')
    expect(wrapper.get('button').text()).toBe('Unmount')
  })

  it('shows why a mount failed and lets it be dismissed', async () => {
    const wrapper = await mountPanel([
      makeArchiveMount({ status: 'failed', mount_point: null, error_message: 'no /dev/fuse' }),
    ])
    expect(rows(wrapper)[0]).toContain('no /dev/fuse')
    expect(rows(wrapper)[0]).not.toContain('unused')
    expect(wrapper.get('button').text()).toBe('Dismiss')
    // Nothing waits for a mount that never came about.
    expect(wrapper.text()).not.toContain('Backups and maintenance')
  })

  it('leaves unmounting to admins', async () => {
    const wrapper = await mountPanel([makeArchiveMount()], { isAdmin: false })
    expect(wrapper.find('button').exists()).toBe(false)
  })

  it('follows the server, also after a lost connection', async () => {
    const wrapper = await mountPanel([])
    vi.mocked(listMounts).mockResolvedValue([makeArchiveMount()])
    pushWs('MountsChanged', { repo_id: 5 })
    await flushPromises()
    expect(rows(wrapper)).toHaveLength(1)

    vi.mocked(listMounts).mockResolvedValue([])
    setWsStatus('disconnected')
    await flushPromises()
    expect(rows(wrapper)).toHaveLength(1)
    setWsStatus('connected')
    await flushPromises()
    expect(rows(wrapper)).toHaveLength(0)
  })

  it('shows the newest of two answers that cross', async () => {
    const wrapper = await mountPanel([])
    let answerFirst: (mounts: ArchiveMount[]) => void = () => undefined
    vi.mocked(listMounts).mockReturnValueOnce(
      new Promise((resolve) => {
        answerFirst = resolve
      }),
    )
    pushWs('MountsChanged', { repo_id: 5 })
    vi.mocked(listMounts).mockResolvedValue([makeArchiveMount()])
    pushWs('MountsChanged', { repo_id: 5 })
    await flushPromises()
    answerFirst([])
    await flushPromises()
    expect(rows(wrapper)).toHaveLength(1)
  })

  it('keeps what it shows when the list cannot be read', async () => {
    const wrapper = await mountPanel([makeArchiveMount()])
    vi.mocked(listMounts).mockRejectedValue(new Error('offline'))
    pushWs('MountsChanged', { repo_id: 5 })
    await flushPromises()
    expect(rows(wrapper)).toHaveLength(1)
    expect(logger.warn).toHaveBeenCalled()
  })
})
