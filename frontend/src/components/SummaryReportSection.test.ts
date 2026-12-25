// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises } from '@vue/test-utils'
import { renderWithPlugins } from '../test-utils'
import { buttonLabelled as button, clickButton as click } from '../test-utils/dom'
import { EMAIL_CHANNEL, WEBHOOK_CHANNEL } from '../test-utils/notificationFixtures'
import { useTimezone } from '../composables/useTimezone'
import { useToast } from '../composables/useToast'
import SummaryReportSection from './SummaryReportSection.vue'

vi.mock('../api/notifications', () => ({
  updateSummaryReport: vi.fn(),
  previewSummaryReport: vi.fn(),
  sendSummaryReport: vi.fn(),
}))

import { previewSummaryReport, sendSummaryReport, updateSummaryReport } from '../api/notifications'
import type { NotificationChannelResponse } from '../types/generated'

const WEEKLY: NotificationChannelResponse = {
  ...EMAIL_CHANNEL,
  report: { frequency: 'weekly', weekday: 'friday', time: '06:30' },
}

type Wrapper = ReturnType<typeof renderWithPlugins>

function mountSection(channel: NotificationChannelResponse): Wrapper {
  return renderWithPlugins(SummaryReportSection, { props: { channel } })
}

function toastLines(): string[] {
  return useToast().toasts.value.map((t) => `${t.type}: ${t.message}`)
}

beforeEach(() => {
  vi.clearAllMocks()
  useToast().toasts.value.splice(0)
  useTimezone().setTimezone(undefined)
})

describe('SummaryReportSection', () => {
  it('says when the report is sent', () => {
    expect(mountSection(EMAIL_CHANNEL).find('dd').text()).toBe('Off')
    expect(mountSection(WEEKLY).find('dd').text()).toBe('Weekly on Friday at 06:30')
  })

  it('switches a weekly report on', async () => {
    useTimezone().setTimezone('Europe/Berlin')
    vi.mocked(updateSummaryReport).mockResolvedValue(WEEKLY)
    const wrapper = mountSection(EMAIL_CHANNEL)
    await click(wrapper, 'Edit')
    expect(wrapper.find('#report-weekday').exists()).toBe(false)
    expect(wrapper.find('#report-time').exists()).toBe(false)

    await wrapper.find('#report-frequency').setValue('weekly')
    await wrapper.find('#report-weekday').setValue('friday')
    await wrapper.find('#report-time').setValue('06:30')
    expect(wrapper.text()).toContain("In the server's timezone (Europe/Berlin).")
    await click(wrapper, 'Save')
    await flushPromises()

    expect(updateSummaryReport).toHaveBeenCalledWith(EMAIL_CHANNEL.id, WEEKLY.report)
    expect(wrapper.emitted('updated')).toEqual([[WEEKLY]])
    expect(wrapper.find('#report-frequency').exists()).toBe(false)
    expect(toastLines()).toEqual(['success: Summary report saved'])
  })

  it('needs a time, and keeps the form open when saving fails', async () => {
    vi.mocked(updateSummaryReport).mockRejectedValue(new Error('server is down'))
    const wrapper = mountSection(WEEKLY)
    await click(wrapper, 'Edit')
    expect(wrapper.text()).toContain("In the server's timezone.")
    await wrapper.find('#report-time').setValue('')
    await click(wrapper, 'Save')
    expect(wrapper.text()).toContain('Needs a time of day.')
    expect(updateSummaryReport).not.toHaveBeenCalled()

    await wrapper.find('#report-time').setValue('08:00')
    await click(wrapper, 'Save')
    await flushPromises()
    expect(wrapper.text()).toContain('server is down')

    await click(wrapper, 'Cancel')
    expect(wrapper.find('dd').text()).toBe('Weekly on Friday at 06:30')
    expect(wrapper.emitted('updated')).toBeUndefined()
  })

  it('shows an email as it will look, with nothing in it allowed to run', async () => {
    vi.mocked(previewSummaryReport).mockResolvedValue({
      subject: 'Daily backup report: no problems',
      html: '<p>All good</p>',
      text: 'All good',
    })
    const wrapper = mountSection(EMAIL_CHANNEL)
    await click(wrapper, 'Preview')
    await flushPromises()

    const dialog = document.querySelector('[role="dialog"]')
    expect(dialog?.textContent).toContain('SubjectDaily backup report: no problems')
    const frame = dialog?.querySelector('iframe')
    expect(frame?.getAttribute('sandbox')).toBe('')
    expect(frame?.getAttribute('srcdoc')).toBe('<p>All good</p>')

    document.querySelector<HTMLButtonElement>('[aria-label="Close"]')?.click()
    await flushPromises()
    expect(document.querySelector('iframe')).toBeNull()
    wrapper.unmount()
  })

  it('shows the text of a message', async () => {
    vi.mocked(previewSummaryReport).mockResolvedValue({
      subject: 'Daily backup report: no problems',
      html: null,
      text: 'Backups: 3 backups run',
    })
    const wrapper = mountSection(WEBHOOK_CHANNEL)
    await click(wrapper, 'Preview')
    await flushPromises()
    const dialog = document.querySelector('[role="dialog"]')
    expect(dialog?.textContent).toContain('TitleDaily backup report')
    expect(dialog?.querySelector('pre')?.textContent).toBe('Backups: 3 backups run')
    expect(dialog?.querySelector('iframe')).toBeNull()
    wrapper.unmount()
  })

  it('says why there is no preview', async () => {
    vi.mocked(previewSummaryReport).mockRejectedValue(new Error('server is down'))
    const wrapper = mountSection(EMAIL_CHANNEL)
    await click(wrapper, 'Preview')
    await flushPromises()
    expect(toastLines()).toEqual(['error: Could not preview the report: server is down'])
    expect(button(wrapper, 'Preview').attributes('disabled')).toBeUndefined()
  })

  it('sends one now and says how it went', async () => {
    vi.mocked(sendSummaryReport).mockResolvedValueOnce()
    const wrapper = mountSection(EMAIL_CHANNEL)
    await click(wrapper, 'Send now')
    await flushPromises()
    expect(sendSummaryReport).toHaveBeenCalledWith(EMAIL_CHANNEL.id)

    vi.mocked(sendSummaryReport).mockRejectedValueOnce(new Error('refused'))
    await click(wrapper, 'Send now')
    await flushPromises()
    expect(toastLines()).toEqual([
      'success: Summary report sent to Ops Email',
      'error: Summary report to Ops Email failed: refused',
    ])
  })
})
