// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { describe, expect, it } from 'vitest'
import {
  SERVICE_CHANNEL_TYPES,
  blankServiceDraft,
  isServiceChannelType,
  secretChange,
  serverMoved,
  serviceConfigFrom,
  serviceDraftFrom,
  serviceDraftProblems,
  serviceSettings,
  serviceTarget,
  type ServiceConfig,
} from './serviceChannels'

const templates = { title_template: 't', body_template: 'b' }
const CONFIGS: ServiceConfig[] = [
  {
    channel_type: 'ntfy',
    config: {
      ...templates,
      server_url: 'https://ntfy.example.com',
      topic: 'backups',
      priority: 'high',
      tags: ['a', 'b'],
    },
  },
  {
    channel_type: 'gotify',
    config: { ...templates, server_url: 'https://gotify.example.com:8443/g', priority: 7 },
  },
  { channel_type: 'telegram', config: { ...templates, chat_id: '-100' } },
  { channel_type: 'pushover', config: { ...templates, user_key: 'ukey' } },
  { channel_type: 'slack', config: templates },
  { channel_type: 'discord', config: templates },
]

describe('service channel forms', () => {
  it('covers every messaging service and no other transport', () => {
    expect(CONFIGS.map((c) => c.channel_type)).toEqual(SERVICE_CHANNEL_TYPES)
    expect(SERVICE_CHANNEL_TYPES.every(isServiceChannelType)).toBe(true)
    expect(isServiceChannelType('web_push')).toBe(false)
  })

  it.each(CONFIGS)('saves an unchanged $channel_type channel as it was', (saved) => {
    const draft = serviceDraftFrom(saved)
    expect(serviceConfigFrom(saved.channel_type, draft, saved.config)).toEqual(saved)
    expect(secretChange(draft)).toEqual({})
  })

  it('trims what was typed and leaves out empty tags', () => {
    const draft = {
      ...blankServiceDraft('ntfy'),
      serverUrl: ' https://ntfy.sh ',
      topic: ' t ',
      tags: 'a, ,b,',
    }
    expect(serviceConfigFrom('ntfy', draft).config).toMatchObject({
      server_url: 'https://ntfy.sh',
      topic: 't',
      tags: ['a', 'b'],
      priority: 'default',
    })
  })

  it('sends a typed secret, else a removal, else nothing', () => {
    const draft = blankServiceDraft('ntfy')
    expect(secretChange({ ...draft, secret: ' tk_1 ' })).toEqual({ secret: 'tk_1' })
    expect(secretChange({ ...draft, clearSecret: true })).toEqual({ clear_secret: true })
    expect(secretChange({ ...draft, secret: ' ' })).toEqual({})
  })

  it('names what each empty form still needs', () => {
    const needs = SERVICE_CHANNEL_TYPES.map((type) =>
      serviceDraftProblems(type, blankServiceDraft(type)),
    )
    expect(needs).toEqual([
      ['a topic'],
      ['a server address', 'an app token'],
      ['a chat ID', 'a bot token'],
      ['a user key', 'an app token'],
      ['a webhook URL'],
      ['a webhook URL'],
    ])
  })

  it('needs no secret while one is saved, and a Gotify priority Gotify knows', () => {
    expect(serviceDraftProblems('slack', blankServiceDraft('slack'), true)).toEqual([])
    const draft = { ...blankServiceDraft('gotify'), serverUrl: 'https://g.example.com' }
    for (const gotifyPriority of [-1, 11, 1.5]) {
      expect(serviceDraftProblems('gotify', { ...draft, gotifyPriority }, true)).toEqual([
        'a priority from 0 to 10',
      ])
    }
  })

  it('shows each service’s settings and where it delivers', () => {
    expect(CONFIGS.map((c) => serviceSettings(c).map((s) => `${s.label}=${s.value}`))).toEqual([
      ['Server=https://ntfy.example.com', 'Topic=backups', 'Priority=High', 'Tags=a, b'],
      ['Server=https://gotify.example.com:8443/g', 'Priority=7'],
      ['Chat ID=-100'],
      ['User key=ukey'],
      [],
      [],
    ])
    expect(CONFIGS.map(serviceTarget)).toEqual([
      'ntfy.example.com/backups',
      'gotify.example.com:8443',
      'Chat -100',
      'One user or group',
      'Incoming webhook',
      'Incoming webhook',
    ])
  })

  it('does not break on a server address it cannot read', () => {
    const config = { server_url: 'nowhere', priority: 1 }
    expect(serviceTarget({ channel_type: 'gotify', config })).toBe('Invalid URL')
  })

  it('knows when a saved token would go to another server', () => {
    const saved = 'https://ntfy.example.com/a'
    expect(serverMoved(undefined, 'https://other.example')).toBe(false)
    expect(serverMoved(saved, 'https://ntfy.example.com:443/b')).toBe(false)
    expect(serverMoved(saved, 'http://ntfy.example.com')).toBe(true)
    expect(serverMoved(saved, '')).toBe(true)
  })
})
