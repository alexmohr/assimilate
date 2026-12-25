// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { describe, expect, it } from 'vitest'
import { BellRing, Globe, Mail, MessageSquare } from '@lucide/vue'
import { renderWithPlugins } from '../test-utils'
import {
  EMAIL_CHANNEL,
  NTFY_CHANNEL,
  PUSH_CHANNEL,
  WEBHOOK_CHANNEL,
} from '../test-utils/notificationFixtures'
import { channelTypeLabel } from '../utils/notificationEvents'
import NotificationChannelList from './NotificationChannelList.vue'

describe('NotificationChannelList', () => {
  it('gives each kind of channel its icon, type and target', () => {
    const wrapper = renderWithPlugins(NotificationChannelList, {
      props: {
        channels: [EMAIL_CHANNEL, WEBHOOK_CHANNEL, PUSH_CHANNEL, NTFY_CHANNEL],
        deliveries: [],
        eventsLabel: () => 'No events',
        scopeLabel: () => 'All',
        channelTypeLabel,
      },
    })
    const rows = wrapper.findAll('.list-row')
    const icons = [Mail, Globe, BellRing, MessageSquare]
    expect(rows.map((row, i) => row.findComponent(icons[i]).exists())).toEqual(Array(4).fill(true))
    expect(rows[3].find('.list-row-sub').text()).toBe('ntfy · ntfy.example.com/backups')
  })
})
