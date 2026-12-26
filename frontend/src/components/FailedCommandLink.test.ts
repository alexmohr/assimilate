// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { beforeEach, describe, expect, it } from 'vitest'
import { createPinia, setActivePinia } from 'pinia'
import { mount, RouterLinkStub } from '@vue/test-utils'
import FailedCommandLink from './FailedCommandLink.vue'
import { useAuthStore } from '../stores/auth'
import type { ReportRow } from '../types/report'

function link(report: Partial<ReportRow>): { to: string; text: string } | null {
  const wrapper = mount(FailedCommandLink, {
    props: {
      report: { schedule_id: 10, hostname: 'dragon', ...report } as ReportRow,
    },
    global: { stubs: { RouterLink: RouterLinkStub } },
  })
  const found = wrapper.findComponent(RouterLinkStub)
  return found.exists() ? { to: String(found.props('to')), text: found.text() } : null
}

describe('FailedCommandLink', () => {
  beforeEach(() => {
    setActivePinia(createPinia())
  })

  it('leads to the files of the schedule that defines the command', () => {
    expect(link({ failed_command_source: 'schedule' })?.to).toBe(
      '/schedules/10?tab=settings&section=sources&open=commands',
    )
  })

  it('leads to the files of the host that defines the command', () => {
    expect(link({ failed_command_source: 'host', hostname: 'dragon/1' })?.to).toBe(
      '/agents/dragon%2F1?tab=sources&open=commands',
    )
  })

  it.each<[string, Partial<ReportRow>]>([
    ['no command failed the run', {}],
    ['the schedule is gone', { failed_command_source: 'schedule', schedule_id: null }],
    ['the host is unknown', { failed_command_source: 'host', hostname: null }],
  ])('shows nothing when %s', (_, report) => {
    expect(link(report)).toBeNull()
  })

  it('offers to edit only to someone who can', () => {
    expect(link({ failed_command_source: 'host' })?.text).toBe('View command')
    useAuthStore().$patch({ user: { role: 'admin' } as never })
    expect(link({ failed_command_source: 'host' })?.text).toBe('Edit command')
  })
})
