// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount, RouterLinkStub, type VueWrapper } from '@vue/test-utils'
import { makeJobQueue, makeQueuedJob } from '../test-utils/jobQueue'
import { pushWs, resetWsMock } from '../test-utils/wsMock'

vi.mock('../composables/useWebSocket', () => import('../test-utils/wsMock'))
vi.mock('../api/jobs', () => ({ getJobQueue: vi.fn(), cancelJob: vi.fn() }))
const toastSuccess = vi.fn()
const toastError = vi.fn()
vi.mock('../composables/useToast', () => ({
  useToast: () => ({ success: toastSuccess, error: toastError }),
}))

import { cancelJob, getJobQueue } from '../api/jobs'
import type { JobQueueResponse } from '../types/generated'
import QueueView from './QueueView.vue'

const NOW = '2026-05-31T10:02:05Z'

let wrapper: VueWrapper

async function mountView(queue: JobQueueResponse): Promise<void> {
  vi.mocked(getJobQueue).mockResolvedValue(queue)
  wrapper = mount(QueueView, { global: { stubs: { RouterLink: RouterLinkStub } } })
  await flushPromises()
}

function section(title: string): string {
  return wrapper.get(`section[aria-label="${title}"]`).text()
}

describe('QueueView', () => {
  beforeEach(() => {
    vi.resetAllMocks()
    resetWsMock()
    vi.useFakeTimers({ now: Date.parse(NOW) })
  })

  afterEach(() => {
    wrapper.unmount()
    vi.useRealTimers()
  })

  it('shows what waits, for what and how long, apart from what runs', async () => {
    const running = makeQueuedJob({
      id: 'running',
      state: 'running',
      waiting_for: [],
      hostname: 'db-01',
      started_at: '2026-05-31T10:01:05Z',
    })
    const starting = makeQueuedJob({
      id: 'starting',
      state: 'starting',
      waiting_for: [],
      schedule_name: null,
    })
    const maintenance = makeQueuedJob({
      id: 'maintenance',
      kind: 'maintenance',
      agent_id: null,
      hostname: null,
      schedule_id: null,
      schedule_name: null,
      can_cancel: false,
    })
    await mountView(makeJobQueue([running, starting, makeQueuedJob(), maintenance], { overall: 2 }))

    expect(section('Waiting')).toContain('Waiting (2)')
    expect(section('Waiting')).toContain('Waits for the limit of jobs on this server')
    expect(section('Waiting')).toContain('2m 5s')
    const own = wrapper.get('[data-job-id="maintenance"]')
    expect(own.text()).toContain('Server')
    expect(own.find('button').exists()).toBe(false)

    expect(section('Running')).toContain('Running (2)')
    expect(wrapper.get('[data-job-id="running"]').text()).toContain('1m 0s')
    expect(wrapper.get('[data-job-id="starting"]').text()).toContain('Checks and wakes the hosts')
    expect(wrapper.get('[data-job-id="starting"]').text()).toContain('Schedule 7')
    expect(wrapper.get('[data-testid="job-limits"]').text()).toContain('2 on this server')
  })

  it('says when nothing runs or waits', async () => {
    await mountView(makeJobQueue())
    expect(wrapper.text()).toContain('Nothing runs or waits')
  })

  it('says when only one of the two is empty', async () => {
    await mountView(makeJobQueue([makeQueuedJob()]))
    expect(section('Running')).toContain('No job runs.')
  })

  it('shows why the queue could not be read, and recovers', async () => {
    vi.mocked(getJobQueue).mockRejectedValueOnce(new Error('offline'))
    await mountView(makeJobQueue([makeQueuedJob()]))
    expect(wrapper.get('.error-banner').text()).not.toBe('')

    await vi.advanceTimersByTimeAsync(5_000)
    expect(wrapper.find('.error-banner').exists()).toBe(false)
    expect(section('Waiting')).toContain('web-01')
  })

  it.each(['DataChanged', 'BackupStarted', 'BackupCompleted', 'BackupStopped'])(
    'reads the queue again on %s',
    async (event) => {
      await mountView(makeJobQueue())
      pushWs(event, undefined)
      expect(getJobQueue).toHaveBeenCalledTimes(2)
    },
  )

  it('keeps the newest of two overlapping reads', async () => {
    await mountView(makeJobQueue())
    const answers: ((queue: JobQueueResponse) => void)[] = []
    vi.mocked(getJobQueue).mockImplementation(() => new Promise((resolve) => answers.push(resolve)))
    pushWs('DataChanged', undefined)
    pushWs('DataChanged', undefined)
    answers[1](makeJobQueue([makeQueuedJob({ hostname: 'newer' })]))
    answers[0](makeJobQueue([makeQueuedJob({ hostname: 'older' })]))
    await flushPromises()
    expect(section('Waiting')).toContain('newer')
  })

  it('takes a waiting job out of the queue', async () => {
    await mountView(makeJobQueue([makeQueuedJob({ id: 'one' })]))
    let answer: () => void = () => {}
    vi.mocked(cancelJob).mockReturnValue(
      new Promise((resolve) => {
        answer = resolve
      }),
    )
    const button = wrapper.get('[data-job-id="one"] button')
    await button.trigger('click')
    expect(cancelJob).toHaveBeenCalledWith('one')
    expect(button.text()).toBe('Cancelling...')
    expect(button.attributes('disabled')).toBeDefined()

    vi.mocked(getJobQueue).mockResolvedValue(makeJobQueue())
    answer()
    await flushPromises()
    expect(toastSuccess).toHaveBeenCalledWith('Job taken out of the queue')
    expect(wrapper.text()).toContain('Nothing runs or waits')
  })

  it('stops a running backup, and says when it cannot', async () => {
    const running = makeQueuedJob({ id: 'one', state: 'running', waiting_for: [] })
    await mountView(makeJobQueue([running]))
    vi.mocked(cancelJob).mockResolvedValueOnce()
    await wrapper.get('[data-job-id="one"] button').trigger('click')
    await flushPromises()
    expect(toastSuccess).toHaveBeenCalledWith('Stopping the backup')

    vi.mocked(cancelJob).mockRejectedValueOnce(new Error('gone'))
    await wrapper.get('[data-job-id="one"] button').trigger('click')
    await flushPromises()
    expect(toastError).toHaveBeenCalledOnce()
    expect(wrapper.get('[data-job-id="one"] button').text()).toBe('Cancel')
  })
})
