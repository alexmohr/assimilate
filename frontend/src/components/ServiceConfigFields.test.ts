// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { describe, expect, it } from 'vitest'
import { reactive } from 'vue'
import { fieldByLabel, renderWithPlugins } from '../test-utils'
import {
  SERVICE_CHANNEL_TYPES,
  blankServiceDraft,
  type ServiceChannelType,
  type ServiceDraft,
} from '../utils/serviceChannels'
import ServiceConfigFields from './ServiceConfigFields.vue'

function mount(
  type: ServiceChannelType,
  props: Record<string, unknown> = {},
): { wrapper: ReturnType<typeof renderWithPlugins>; draft: ServiceDraft } {
  const draft = reactive({ ...blankServiceDraft(type) })
  const wrapper = renderWithPlugins(ServiceConfigFields, {
    props: { type, modelValue: draft, ...props },
  })
  return { wrapper, draft }
}

function labels(type: ServiceChannelType): string[] {
  const { wrapper } = mount(type, { showRequired: true })
  return wrapper.findAll('.field-label').map((l) => l.text().replace(/\s+/g, ' '))
}

function secretHint(wrapper: ReturnType<typeof renderWithPlugins>): string {
  return wrapper.findAll('.field-hint').at(-1)?.text() ?? ''
}

describe('ServiceConfigFields', () => {
  it('asks for what each service needs, the required ones marked', () => {
    expect(Object.fromEntries(SERVICE_CHANNEL_TYPES.map((t) => [t, labels(t)]))).toEqual({
      ntfy: ['Server *', 'Topic *', 'Tags', 'Priority', 'Access token'],
      gotify: ['Server *', 'Priority', 'App token *'],
      telegram: ['Chat ID *', 'Bot token *'],
      pushover: ['User key *', 'App token *'],
      slack: ['Webhook URL *'],
      discord: ['Webhook URL *'],
    })
  })

  it('writes into the draft it is given', async () => {
    const { wrapper, draft } = mount('ntfy')
    await fieldByLabel(wrapper, 'Server').setValue('https://ntfy.example.com')
    await fieldByLabel(wrapper, 'Topic').setValue('backups')
    await fieldByLabel(wrapper, 'Tags').setValue('ops')
    await fieldByLabel(wrapper, 'Priority').setValue('urgent')
    await fieldByLabel(wrapper, 'Access token').setValue('tk_1')
    expect(draft).toMatchObject({
      serverUrl: 'https://ntfy.example.com',
      topic: 'backups',
      tags: 'ops',
      ntfyPriority: 'urgent',
      secret: 'tk_1',
    })

    const gotify = mount('gotify')
    await fieldByLabel(gotify.wrapper, 'Priority').setValue('9')
    expect(gotify.draft.gotifyPriority).toBe(9)
    const telegram = mount('telegram')
    await fieldByLabel(telegram.wrapper, 'Chat ID').setValue('-1')
    expect(telegram.draft.chatId).toBe('-1')
    const pushover = mount('pushover')
    await fieldByLabel(pushover.wrapper, 'User key').setValue('u')
    expect(pushover.draft.userKey).toBe('u')
  })

  it('says where the secret comes from, or that one is saved', () => {
    const fresh = mount('telegram').wrapper
    expect(secretHint(fresh)).toContain('@BotFather')
    const saved = mount('telegram', { hasStoredSecret: true }).wrapper
    expect(secretHint(saved)).toContain('never shown')
    const input = saved.find<HTMLInputElement>('#service-secret')
    expect(input.attributes('placeholder')).toBe('Saved - leave blank to keep it')
    expect(input.attributes('type')).toBe('password')
    expect(saved.find('.remove-secret').exists()).toBe(false)
  })

  it('asks for the token again when the server changes, unless it is removed', async () => {
    const { wrapper, draft } = mount('ntfy', {
      hasStoredSecret: true,
      savedServerUrl: 'https://ntfy.sh',
    })
    expect(secretHint(wrapper)).toContain('never shown')
    await fieldByLabel(wrapper, 'Server').setValue('https://ntfy.example.com')
    expect(secretHint(wrapper)).toContain('Enter the access token again')

    await fieldByLabel(wrapper, 'Access token').setValue('tk_1')
    await wrapper.find('.remove-secret input').setValue(true)
    expect(draft).toMatchObject({ clearSecret: true, secret: '' })
    expect(secretHint(wrapper)).toContain('never shown')
    expect(wrapper.find('#service-secret').attributes('disabled')).toBeDefined()
  })
})
