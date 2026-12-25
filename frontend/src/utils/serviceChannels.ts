// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import type {
  ChannelConfig,
  ChannelType,
  MessageTemplates,
  NtfyPriority,
  UpdateChannelRequest,
} from '../types/generated'

/**
 * The transports that are messaging services. Each takes one secret, which
 * travels beside the configuration and never comes back from the server.
 */
export type ServiceChannelType = Exclude<ChannelType, 'email' | 'webhook' | 'web_push'>

/** A messaging service's transport and configuration, as stored and as submitted. */
export type ServiceConfig = Extract<ChannelConfig, { channel_type: ServiceChannelType }>

/** The services in the order the type list offers them. */
export const SERVICE_CHANNEL_TYPES: readonly ServiceChannelType[] = [
  'ntfy',
  'gotify',
  'telegram',
  'pushover',
  'slack',
  'discord',
]

interface ServiceInfo {
  label: string
  /** What the service itself calls its secret. */
  secretLabel: string
  /** The secret as a step still missing it names it. */
  secretMissing: string
  /** Where the secret comes from. */
  secretHint: string
}

const SERVICES: Record<ServiceChannelType, ServiceInfo> = {
  ntfy: {
    label: 'ntfy',
    secretLabel: 'Access token',
    secretMissing: 'an access token',
    secretHint: 'Only for a topic that needs one',
  },
  gotify: {
    label: 'Gotify',
    secretLabel: 'App token',
    secretMissing: 'an app token',
    secretHint: 'From the Apps page of your Gotify server',
  },
  telegram: {
    label: 'Telegram',
    secretLabel: 'Bot token',
    secretMissing: 'a bot token',
    secretHint: 'From @BotFather, when you create the bot',
  },
  pushover: {
    label: 'Pushover',
    secretLabel: 'App token',
    secretMissing: 'an app token',
    secretHint: 'From the application you registered with Pushover',
  },
  slack: {
    label: 'Slack',
    secretLabel: 'Webhook URL',
    secretMissing: 'a webhook URL',
    secretHint: 'From Incoming Webhooks in your Slack app',
  },
  discord: {
    label: 'Discord',
    secretLabel: 'Webhook URL',
    secretMissing: 'a webhook URL',
    secretHint: 'From Integrations in the settings of the Discord channel',
  },
}

export const NTFY_PRIORITIES: readonly { value: NtfyPriority; label: string }[] = [
  { value: 'min', label: 'Min' },
  { value: 'low', label: 'Low' },
  { value: 'default', label: 'Default' },
  { value: 'high', label: 'High' },
  { value: 'urgent', label: 'Urgent' },
]

export function isServiceChannelType(type: ChannelType): type is ServiceChannelType {
  return type in SERVICES
}

export function isServiceConfig<T extends { channel_type: ChannelType }>(
  config: T,
): config is Extract<T, { channel_type: ServiceChannelType }> {
  return isServiceChannelType(config.channel_type)
}

export function serviceInfo(type: ServiceChannelType): ServiceInfo {
  return SERVICES[type]
}

/** What the form for a messaging service holds; each service uses its own few. */
export interface ServiceDraft {
  serverUrl: string
  topic: string
  ntfyPriority: NtfyPriority
  /** Comma-separated, parsed into a list on submit. */
  tags: string
  gotifyPriority: number
  chatId: string
  userKey: string
  /** The newly typed secret. Blank keeps a saved one. */
  secret: string
  /** Whether to remove the saved secret, which only ntfy works without. */
  clearSecret: boolean
}

/** An empty form for `type`, with the defaults that service starts with. */
export function blankServiceDraft(type: ChannelType): ServiceDraft {
  return {
    serverUrl: type === 'ntfy' ? 'https://ntfy.sh' : '',
    topic: '',
    ntfyPriority: 'default',
    tags: '',
    gotifyPriority: 5,
    chatId: '',
    userKey: '',
    secret: '',
    clearSecret: false,
  }
}

/** The form for a saved channel. Its secret is not known here, so that stays blank. */
export function serviceDraftFrom(saved: ServiceConfig): ServiceDraft {
  const draft = blankServiceDraft(saved.channel_type)
  switch (saved.channel_type) {
    case 'ntfy':
      return {
        ...draft,
        serverUrl: saved.config.server_url,
        topic: saved.config.topic,
        ntfyPriority: saved.config.priority,
        tags: saved.config.tags.join(', '),
      }
    case 'gotify':
      return {
        ...draft,
        serverUrl: saved.config.server_url,
        gotifyPriority: saved.config.priority,
      }
    case 'telegram':
      return { ...draft, chatId: saved.config.chat_id }
    case 'pushover':
      return { ...draft, userKey: saved.config.user_key }
    case 'slack':
    case 'discord':
      return draft
  }
}

/** The configuration a draft describes, keeping a saved channel's own templates. */
export function serviceConfigFrom(
  type: ServiceChannelType,
  draft: ServiceDraft,
  saved: MessageTemplates = {},
): ServiceConfig {
  const templates: MessageTemplates = {
    title_template: saved.title_template,
    body_template: saved.body_template,
  }
  switch (type) {
    case 'ntfy':
      return {
        channel_type: type,
        config: {
          ...templates,
          server_url: draft.serverUrl.trim(),
          topic: draft.topic.trim(),
          priority: draft.ntfyPriority,
          tags: draft.tags
            .split(',')
            .map((tag) => tag.trim())
            .filter((tag) => tag.length > 0),
        },
      }
    case 'gotify':
      return {
        channel_type: type,
        config: {
          ...templates,
          server_url: draft.serverUrl.trim(),
          priority: draft.gotifyPriority,
        },
      }
    case 'telegram':
      return { channel_type: type, config: { ...templates, chat_id: draft.chatId.trim() } }
    case 'pushover':
      return { channel_type: type, config: { ...templates, user_key: draft.userKey.trim() } }
    case 'slack':
    case 'discord':
      return { channel_type: type, config: templates }
  }
}

/** The secret's part of an update: a typed one replaces the saved one, blank keeps it. */
export function secretChange(
  draft: ServiceDraft,
): Pick<UpdateChannelRequest, 'secret' | 'clear_secret'> {
  const secret = draft.secret.trim()
  if (secret) return { secret }
  return draft.clearSecret ? { clear_secret: true } : {}
}

/** What the form still needs, worded to follow "Needs". */
export function serviceDraftProblems(
  type: ServiceChannelType,
  draft: ServiceDraft,
  hasSavedSecret = false,
): string[] {
  const missing: string[] = []
  if ((type === 'ntfy' || type === 'gotify') && !draft.serverUrl.trim()) {
    missing.push('a server address')
  }
  if (type === 'ntfy' && !draft.topic.trim()) missing.push('a topic')
  if (type === 'gotify') {
    const priority = draft.gotifyPriority
    if (!Number.isInteger(priority) || priority < 0 || priority > 10) {
      missing.push('a priority from 0 to 10')
    }
  }
  if (type === 'telegram' && !draft.chatId.trim()) missing.push('a chat ID')
  if (type === 'pushover' && !draft.userKey.trim()) missing.push('a user key')
  if (type !== 'ntfy' && !hasSavedSecret && !draft.secret.trim()) {
    missing.push(SERVICES[type].secretMissing)
  }
  return missing
}

/** The settings a channel's page and the wizard's review show, without the secret. */
export function serviceSettings(current: ServiceConfig): { label: string; value: string }[] {
  switch (current.channel_type) {
    case 'ntfy':
      return [
        { label: 'Server', value: current.config.server_url },
        { label: 'Topic', value: current.config.topic },
        {
          label: 'Priority',
          value: NTFY_PRIORITIES.find((p) => p.value === current.config.priority)?.label ?? '',
        },
        { label: 'Tags', value: current.config.tags.join(', ') || 'None' },
      ]
    case 'gotify':
      return [
        { label: 'Server', value: current.config.server_url },
        { label: 'Priority', value: String(current.config.priority) },
      ]
    case 'telegram':
      return [{ label: 'Chat ID', value: current.config.chat_id }]
    case 'pushover':
      return [{ label: 'User key', value: current.config.user_key }]
    case 'slack':
    case 'discord':
      return []
  }
}

function serverHost(url: string): string {
  try {
    return new URL(url).host
  } catch {
    return 'Invalid URL'
  }
}

/** Where a messaging service channel delivers, in a few words for the channel list. */
export function serviceTarget(current: ServiceConfig): string {
  switch (current.channel_type) {
    case 'ntfy':
      return `${serverHost(current.config.server_url)}/${current.config.topic}`
    case 'gotify':
      return serverHost(current.config.server_url)
    case 'telegram':
      return `Chat ${current.config.chat_id}`
    case 'pushover':
      return 'One user or group'
    case 'slack':
    case 'discord':
      return 'Incoming webhook'
  }
}

/** Whether the saved token would have to follow the channel to another server. */
export function serverMoved(savedUrl: string | undefined, url: string): boolean {
  if (savedUrl === undefined) return false
  try {
    return new URL(savedUrl).origin !== new URL(url).origin
  } catch {
    return true
  }
}
