// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { describe, it, expect, vi, beforeEach } from 'vitest'
import { flushPromises, type VueWrapper } from '@vue/test-utils'
import { dismissModal, openModal, openModals, renderWithPlugins } from '../test-utils'
import SystemView from './SystemView.vue'
import DurationSetting from '../components/DurationSetting.vue'
import TimezoneSelect from '../components/TimezoneSelect.vue'
import { LICENSES_FILE } from '../utils/licensesFile'

vi.mock('../api/client', () => ({
  apiClient: {
    get: vi.fn(),
    put: vi.fn(),
    post: vi.fn(),
  },
}))

const { mockCopy } = vi.hoisted(() => ({ mockCopy: vi.fn() }))

vi.mock('../composables/useClipboard', () => ({
  useClipboard: () => ({
    copied: false,
    copy: mockCopy,
  }),
}))

vi.mock('../composables/useTimezone', () => ({
  useTimezone: () => ({
    setTimezone: vi.fn(),
  }),
}))

vi.mock('../utils/error', () => ({
  extractError: (_e: unknown, fallback: string) => fallback,
  extractBlobError: async (_e: unknown, fallback: string): Promise<string> => fallback,
}))

import { apiClient } from '../api/client'

const mockGet = vi.mocked(apiClient.get)
const mockPut = vi.mocked(apiClient.put)
const mockPost = vi.mocked(apiClient.post)

const SSH_KEY = 'ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAA test-key'
const ADMIN_KEY = 'ssh-ed25519 AAAAC3NzaC1lZDI1NTE5BBBB assimilate-admin'
const CHANNEL_KEY = 'q1Wn8tOrbTCQ3nG1Q2s2jrSyJYk3bHHZq5c8nUo9t0g='

function setupSuccessMocks(): void {
  mockGet.mockImplementation((url: string) => {
    if (url === '/system/ssh-public-key') {
      return Promise.resolve({ data: { public_key: SSH_KEY, admin_public_key: ADMIN_KEY } })
    }
    if (url === '/system/agent-channel-key') {
      return Promise.resolve({
        data: { public_key: CHANNEL_KEY, fingerprint: 'SHA256:3v6dS8a7oD8bTn0w1Y0mUA' },
      })
    }
    if (url === '/system/settings') {
      return Promise.resolve({
        data: {
          timezone: 'Europe/Berlin',
          retention_days: 30,
          report_retention_days: 365,
          failed_report_retention_days: 365,
          system_event_retention_days: 90,
          notification_delivery_retention_days: 30,
          run_event_retention_days: 90,
          archive_index_retention_days: 0,
          borg_query_timeout_secs: 600,
          backup_stall_timeout_secs: 3600,
          started_run_limit_hours: 48,
          session_idle_timeout_minutes: 480,
        },
      })
    }
    if (url === '/system/version') {
      return Promise.resolve({
        data: {
          server_version: '0.1.0',
          server_git_sha: '',
          build_timestamp: '2026-06-06T10:00:00Z',
          agent_version: '0.1.0',
        },
      })
    }
    if (url === '/system/database-storage') {
      return Promise.resolve({
        data: {
          database_bytes: 1073741824,
          other_bytes: 268435456,
          relations: [
            {
              table_name: 'archive_files',
              table_bytes: 536870912,
              index_bytes: 134217728,
              toast_bytes: 0,
              total_bytes: 671088640,
            },
            {
              table_name: 'backup_reports',
              table_bytes: 67108864,
              index_bytes: 67108864,
              toast_bytes: 0,
              total_bytes: 134217728,
            },
          ],
        },
      })
    }
    return Promise.reject(new Error(`Unexpected GET ${url}`))
  })
}

/**
 * Mounts the page and opens every section: they are collapsible cards now,
 * with only the first one open to begin with.
 */
async function mountAll(): Promise<VueWrapper> {
  const wrapper = renderWithPlugins(SystemView)
  await flushPromises()
  const expand = wrapper.findAll('button').find((b) => b.text() === 'Expand all')
  if (!expand) throw new Error('no Expand all button')
  await expand.trigger('click')
  await flushPromises()
  return wrapper
}

/** A settings group's row labels, in order. */
function groupLabels(wrapper: VueWrapper, labelledBy: string): string[] {
  return wrapper
    .find(`[role="group"][aria-labelledby="${labelledBy}"]`)
    .findAll('label')
    .map((l) => l.text())
}

/** The row a duration setting is on, by its label. */
function settingRow(wrapper: VueWrapper, label: string): VueWrapper {
  const row = wrapper.findAllComponents(DurationSetting).find((r) => r.props('label') === label)
  if (!row) throw new Error(`no setting labelled "${label}"`)
  return row
}

/** What a duration setting shows: "30 days", or "Forever". */
function shown(wrapper: VueWrapper, label: string): string {
  const row = settingRow(wrapper, label)
  const select = row.find('select').element as HTMLSelectElement
  const unit = select.selectedOptions[0]?.text.trim() ?? ''
  const input = row.find('input')
  return input.exists() ? `${(input.element as HTMLInputElement).value} ${unit}` : unit
}

async function setDuration(
  wrapper: VueWrapper,
  label: string,
  amount: string,
  unit: string,
): Promise<void> {
  const row = settingRow(wrapper, label)
  await row.find('select').setValue(unit)
  await row.find('input').setValue(amount)
}

/** Opens a setting's `?` and returns what it says. */
async function helpFor(wrapper: VueWrapper, label: string): Promise<string> {
  const row = settingRow(wrapper, label)
  await row.find('.help-hint-btn').trigger('click')
  return row.find('.help-hint-pop').text()
}

function buttonNamed(wrapper: VueWrapper, name: string) {
  return wrapper.findAll('button').find((b) => b.text() === name)
}

describe('SystemView', () => {
  beforeEach(() => {
    vi.clearAllMocks()
  })

  it('renders page title', async () => {
    setupSuccessMocks()
    const wrapper = await mountAll()
    expect(wrapper.text()).toContain('System')
  })

  it('renders SSH Public Key section heading', async () => {
    setupSuccessMocks()
    const wrapper = await mountAll()
    expect(wrapper.text()).toContain('SSH public key')
  })

  it('displays the SSH public key after loading', async () => {
    setupSuccessMocks()
    const wrapper = await mountAll()
    expect(wrapper.text()).toContain(SSH_KEY)
  })

  it('renders Copy button for the key', async () => {
    setupSuccessMocks()
    const wrapper = await mountAll()
    expect(wrapper.text()).toContain('Copy')
  })

  it('copies the public key to the clipboard on Copy click', async () => {
    setupSuccessMocks()
    const wrapper = await mountAll()
    await wrapper
      .findAll('button')
      .find((b) => b.text() === 'Copy')!
      .trigger('click')
    expect(mockCopy).toHaveBeenCalledWith(SSH_KEY)
  })

  it('renders Regenerate button', async () => {
    setupSuccessMocks()
    const wrapper = await mountAll()
    expect(wrapper.text()).toContain('Regenerate')
  })

  it('renders Settings section heading', async () => {
    setupSuccessMocks()
    const wrapper = await mountAll()
    expect(wrapper.text()).toContain('Settings')
  })

  it('links the third-party notices the build writes', async () => {
    setupSuccessMocks()
    const wrapper = await mountAll()
    const link = wrapper.findAll('a').find((a) => a.text() === 'Third-party notices')
    expect(link?.attributes('href')).toBe(`/${LICENSES_FILE}`)
  })

  it('opens only the first section to begin with, and every section on Expand all', async () => {
    setupSuccessMocks()
    const wrapper = renderWithPlugins(SystemView)
    await flushPromises()

    const heads = wrapper.findAll('.accordion-head')
    expect(heads.map((h) => h.text())).toEqual([
      'Version',
      'SSH public key',
      'Agent channel key',
      'Settings',
      'Deployment',
      'Prometheus metrics',
      'Single sign-on',
      'BorgBase',
      'Configuration export / import',
      'Danger zone',
    ])
    expect(heads.map((h) => h.attributes('aria-expanded'))).toEqual([
      'true',
      'false',
      'false',
      'false',
      'false',
      'false',
      'false',
      'false',
      'false',
      'false',
    ])
    expect(wrapper.text()).toContain('0.1.0')
    expect(wrapper.text()).not.toContain(SSH_KEY)

    const expanded = await mountAll()
    expect(
      expanded.findAll('.accordion-head').every((h) => h.attributes('aria-expanded') === 'true'),
    ).toBe(true)
    expect(expanded.text()).toContain(SSH_KEY)
  })

  it('opens a single section from its heading', async () => {
    setupSuccessMocks()
    const wrapper = renderWithPlugins(SystemView)
    await flushPromises()
    await wrapper
      .findAll('.accordion-head')
      .find((h) => h.text() === 'SSH public key')!
      .trigger('click')
    expect(wrapper.text()).toContain(SSH_KEY)
    expect(wrapper.find('form.form-stack').exists()).toBe(false)
  })

  it('tones the Danger zone heading as destructive', async () => {
    setupSuccessMocks()
    const wrapper = renderWithPlugins(SystemView)
    await flushPromises()
    const danger = wrapper.findAll('.accordion-title').find((t) => t.text() === 'Danger zone')!
    expect(danger.classes()).toContain('accordion-title--danger')
  })

  it('lists every retention setting in one group, without the legacy catch-all', async () => {
    setupSuccessMocks()
    const wrapper = await mountAll()
    expect(wrapper.find('#settings-retention-label').text()).toBe('Keep history for')
    expect(groupLabels(wrapper, 'settings-retention-label')).toEqual([
      'Reports',
      'Failed reports',
      'System events',
      'Notification deliveries',
      'Run timelines',
      'Archive browse indexes',
    ])
    // The old retention_days box changed nothing once every setting is saved.
    expect(wrapper.find('#settings-retention').exists()).toBe(false)
    expect(wrapper.find('#settings-retention_days').exists()).toBe(false)
  })

  it('folds the settings to a line each, naming one that cannot be saved', async () => {
    const wrapper = await mountAll()
    const form = wrapper.find('form.form-stack')
    const line = (title: string) =>
      form
        .findAll('.disclosure-head')
        .find((head) => head.find('.disclosure-title').text() === title)
        ?.find('.disclosure-preview')
        .text()
    expect(form.findAll('.disclosure-head[aria-expanded="true"]')).toHaveLength(0)
    expect(line('Public URL')).toBe('Not set')
    await setDuration(wrapper, 'Stalled dump', '12', 'hours')
    expect(line('Database dumps')).toBe('Stalled dump 12 hours')
    await setDuration(wrapper, 'Reports', '3', 'weeks')
    await settingRow(wrapper, 'Reports').find('select').setValue('forever')
    expect(line('Keep history for')).toMatch(/^Reports forever, /)

    await setDuration(wrapper, 'Stalled backup', '1', 'minutes')
    expect(line('Time out after')).toBe('Stalled backup needs a valid value')
  })

  it('opens the public URL when the browser finds it invalid, so it can say so', async () => {
    const wrapper = await mountAll()
    const input = wrapper.find('#settings-public-url')
    expect(input.isVisible()).toBe(false)
    await input.trigger('invalid')
    expect(input.isVisible()).toBe(true)

    await wrapper
      .findAll('.disclosure-head')
      .find((head) => head.text() === 'Public URL')!
      .trigger('click')
    expect(input.isVisible()).toBe(false)
  })

  it('offers every retention setting days, weeks, years and forever, and explains it', async () => {
    setupSuccessMocks()
    const wrapper = await mountAll()
    for (const label of groupLabels(wrapper, 'settings-retention-label')) {
      const row = settingRow(wrapper, label)
      expect(
        row.findAll('option').map((o) => o.element.value),
        label,
      ).toEqual(['days', 'weeks', 'years', 'forever'])
      const control = row.find('label').attributes('for')
      expect(row.find(`#${control}`).exists(), label).toBe(true)
      expect(await helpFor(wrapper, label), label).toBeTruthy()
    }
  })

  it('populates run timeline retention from API response', async () => {
    setupSuccessMocks()
    const wrapper = await mountAll()
    expect(shown(wrapper, 'Run timelines')).toBe('90 days')
  })

  it('lists the four timeouts in a group of their own, each in its natural unit', async () => {
    setupSuccessMocks()
    const wrapper = await mountAll()
    expect(wrapper.find('#settings-timeouts-label').text()).toBe('Time out after')
    expect(groupLabels(wrapper, 'settings-timeouts-label')).toEqual([
      'Borg queries',
      'Stalled backup',
      'Longest backup',
      'Idle session',
    ])
    const limits = (label: string): (string | undefined)[] => {
      const input = settingRow(wrapper, label).find('input')
      return [input.attributes('id'), input.attributes('min'), input.attributes('max')]
    }
    expect(shown(wrapper, 'Borg queries')).toBe('10 minutes')
    expect(limits('Borg queries')[0]).toBe('settings-borg-timeout')
    expect(shown(wrapper, 'Stalled backup')).toBe('1 hour')
    expect(limits('Stalled backup')).toEqual(['settings-stall-timeout', '0.25', '168'])
    expect(shown(wrapper, 'Longest backup')).toBe('2 days')
    expect(limits('Longest backup')[0]).toBe('settings-run-limit')
    expect(limits('Longest backup')[2]).toBe('30')
    expect(shown(wrapper, 'Idle session')).toBe('8 hours')
    expect(limits('Idle session')[0]).toBe('settings-idle-timeout')
    // Only the setting that is off its default says what the default is.
    expect(settingRow(wrapper, 'Borg queries').text()).toContain('Default is 5 minutes.')
    expect(settingRow(wrapper, 'Stalled backup').text()).not.toContain('Default is')
  })

  it('explains what the stalled and longest backup limits stop', async () => {
    setupSuccessMocks()
    const wrapper = await mountAll()
    expect(await helpFor(wrapper, 'Stalled backup')).toContain('no progress')
    expect(await helpFor(wrapper, 'Longest backup')).toContain('marks it failed')
  })

  it('loads the stalled and longest backup limits from the API', async () => {
    setupSuccessMocks()
    withSettings({ backup_stall_timeout_secs: 7200, started_run_limit_hours: 12 })
    const wrapper = await mountAll()
    expect(shown(wrapper, 'Stalled backup')).toBe('2 hours')
    expect(shown(wrapper, 'Longest backup')).toBe('12 hours')
  })

  it('explains the idle session timeout', async () => {
    setupSuccessMocks()
    const wrapper = await mountAll()
    expect(await helpFor(wrapper, 'Idle session')).toContain(
      'Does not apply to Remember me sessions.',
    )
  })

  it('renders Report Retention input', async () => {
    setupSuccessMocks()
    const wrapper = await mountAll()
    expect(settingRow(wrapper, 'Reports').find('input').exists()).toBe(true)
  })

  it('populates report retention from API response', async () => {
    setupSuccessMocks()
    const wrapper = await mountAll()
    expect(shown(wrapper, 'Reports')).toBe('1 year')
  })

  it('renders Failed Report Retention input', async () => {
    setupSuccessMocks()
    const wrapper = await mountAll()
    expect(settingRow(wrapper, 'Failed reports').find('input').exists()).toBe(true)
  })

  it('populates failed report retention from API response', async () => {
    setupSuccessMocks()
    const wrapper = await mountAll()
    expect(shown(wrapper, 'Failed reports')).toBe('1 year')
  })

  it('renders System Event Retention input', async () => {
    setupSuccessMocks()
    const wrapper = await mountAll()
    expect(settingRow(wrapper, 'System events').find('input').exists()).toBe(true)
  })

  it('populates system event retention from API response', async () => {
    setupSuccessMocks()
    const wrapper = await mountAll()
    expect(shown(wrapper, 'System events')).toBe('90 days')
  })

  it('renders Notification Delivery Retention input', async () => {
    setupSuccessMocks()
    const wrapper = await mountAll()
    expect(settingRow(wrapper, 'Notification deliveries').find('input').exists()).toBe(true)
  })

  it('populates notification delivery retention from API response', async () => {
    setupSuccessMocks()
    const wrapper = await mountAll()
    expect(shown(wrapper, 'Notification deliveries')).toBe('30 days')
  })

  it('renders Borg Timeout input', async () => {
    setupSuccessMocks()
    const wrapper = await mountAll()
    expect(wrapper.find('#settings-borg-timeout').exists()).toBe(true)
  })

  it('populates borg timeout from API response', async () => {
    setupSuccessMocks()
    const wrapper = await mountAll()
    expect(shown(wrapper, 'Borg queries')).toBe('10 minutes')
  })

  it('renders Session Idle Timeout input', async () => {
    setupSuccessMocks()
    const wrapper = await mountAll()
    const input = wrapper.find('#settings-idle-timeout')
    expect(input.exists()).toBe(true)
    expect((input.element as HTMLInputElement).value).toBe('8')
  })

  it('populates session idle timeout from API response', async () => {
    setupSuccessMocks()
    const wrapper = await mountAll()
    expect(shown(wrapper, 'Idle session')).toBe('8 hours')
  })

  it('shows the archive index retention, keeping indexes forever by default', async () => {
    setupSuccessMocks()
    const wrapper = await mountAll()
    expect(shown(wrapper, 'Archive browse indexes')).toBe('Forever')
    expect(await helpFor(wrapper, 'Archive browse indexes')).toContain(
      'The next browse rebuilds it.',
    )
  })

  it('updates session idle timeout and persists it via save', async () => {
    setupSuccessMocks()
    mockPut.mockResolvedValue({
      data: {
        timezone: 'Europe/Berlin',
        retention_days: 30,
        report_retention_days: 365,
        failed_report_retention_days: 365,
        system_event_retention_days: 90,
        notification_delivery_retention_days: 30,
        run_event_retention_days: 90,
        borg_query_timeout_secs: 600,
        session_idle_timeout_minutes: 120,
      },
    })
    const wrapper = await mountAll()
    // 8 hours becomes 2: the number is in the unit on screen.
    await wrapper.find('#settings-idle-timeout').setValue('2')
    await wrapper.find('form.form-stack').trigger('submit')
    await flushPromises()
    expect(mockPut).toHaveBeenCalledWith(
      '/system/settings',
      expect.objectContaining({ session_idle_timeout_minutes: 120 }),
    )
  })

  it('loads the public URL and saves an edited one trimmed', async () => {
    setupSuccessMocks()
    const settingsGet = mockGet.getMockImplementation()
    mockGet.mockImplementation(async (url: string) => {
      const res = await settingsGet?.(url)
      if (url === '/system/settings') {
        return { data: { ...res?.data, public_url: 'https://old.example.com' } }
      }
      return res
    })
    mockPut.mockResolvedValue({ data: { public_url: 'https://backups.example.com' } })
    const wrapper = await mountAll()

    const input = wrapper.find<HTMLInputElement>('#settings-public-url')
    expect(input.element.value).toBe('https://old.example.com')
    await input.setValue('  https://backups.example.com/  ')
    await wrapper.find('form.form-stack').trigger('submit')
    await flushPromises()

    expect(mockPut).toHaveBeenCalledWith(
      '/system/settings',
      expect.objectContaining({ public_url: 'https://backups.example.com/' }),
    )
    expect(input.element.value).toBe('https://backups.example.com')
  })

  it('clears the public URL when its field is emptied', async () => {
    setupSuccessMocks()
    mockPut.mockResolvedValue({ data: { public_url: null } })
    const wrapper = await mountAll()

    const input = wrapper.find<HTMLInputElement>('#settings-public-url')
    expect(input.element.value).toBe('')
    await wrapper.find('form.form-stack').trigger('submit')
    await flushPromises()

    expect(mockPut).toHaveBeenCalledWith(
      '/system/settings',
      expect.objectContaining({ public_url: '' }),
    )
  })

  // Every retention field was read back from the API in a test, but nothing
  // typed into one, so the v-model write path each field owns went unexercised
  // - a field wired to the wrong form key would still have passed.
  it('sends every edited retention field on save', async () => {
    setupSuccessMocks()
    mockPut.mockResolvedValue({
      data: {
        timezone: 'Europe/Berlin',
        retention_days: 14,
        report_retention_days: 180,
        failed_report_retention_days: 200,
        system_event_retention_days: 45,
        notification_delivery_retention_days: 15,
        run_event_retention_days: 60,
        archive_index_retention_days: 30,
        borg_query_timeout_secs: 900,
        backup_stall_timeout_secs: 1800,
        started_run_limit_hours: 24,
        session_idle_timeout_minutes: 60,
      },
    })
    const wrapper = await mountAll()

    const edits: [string, string, string, string, number][] = [
      ['Reports', '180', 'days', 'report_retention_days', 180],
      ['Failed reports', '2', 'years', 'failed_report_retention_days', 730],
      ['System events', '45', 'days', 'system_event_retention_days', 45],
      ['Notification deliveries', '15', 'days', 'notification_delivery_retention_days', 15],
      ['Run timelines', '60', 'days', 'run_event_retention_days', 60],
      ['Archive browse indexes', '4', 'weeks', 'archive_index_retention_days', 28],
      ['Borg queries', '900', 'seconds', 'borg_query_timeout_secs', 900],
      ['Stalled backup', '30', 'minutes', 'backup_stall_timeout_secs', 1800],
      ['Longest backup', '24', 'hours', 'started_run_limit_hours', 24],
      ['Idle session', '1', 'hours', 'session_idle_timeout_minutes', 60],
    ]

    for (const [label, amount, unit] of edits) {
      await setDuration(wrapper, label, amount, unit)
    }

    // The timezone is a component rather than an input, so it writes back
    // through its model event.
    await wrapper.findComponent(TimezoneSelect).vm.$emit('update:modelValue', 'Europe/Berlin')
    await flushPromises()

    await wrapper.find('form.form-stack').trigger('submit')
    await flushPromises()

    expect(mockPut).toHaveBeenCalledWith(
      '/system/settings',
      expect.objectContaining({
        ...Object.fromEntries(edits.map(([, , , key, value]) => [key, value])),
        // The legacy catch-all has no box, so the loaded value goes back as it was.
        retention_days: 30,
        timezone: 'Europe/Berlin',
      }),
    )
  })

  function withSettings(overrides: Record<string, unknown>): void {
    const settingsGet = mockGet.getMockImplementation()
    mockGet.mockImplementation(async (url: string) => {
      const res = await settingsGet?.(url)
      if (url === '/system/settings') {
        return { data: { ...res?.data, ...overrides } }
      }
      return res
    })
  }

  it('shows secure cookies as on, read-only, when the server reports them on', async () => {
    setupSuccessMocks()
    withSettings({ secure_cookies: true })
    const wrapper = await mountAll()

    const badge = wrapper.find('#deployment-secure-cookies')
    expect(badge.text()).toBe('On')
    expect(badge.classes()).toContain('badge--success')
    expect(wrapper.text()).toContain('ASSIMILATE_SECURE_COOKIES')
    expect(wrapper.text()).toContain('Session cookies need HTTPS')
    expect(wrapper.find('input[name="secure_cookies"]').exists()).toBe(false)
  })

  it('warns when secure cookies are off', async () => {
    setupSuccessMocks()
    withSettings({ secure_cookies: false })
    const wrapper = await mountAll()

    const badge = wrapper.find('#deployment-secure-cookies')
    expect(badge.text()).toBe('Off')
    expect(badge.classes()).toContain('badge--warning')
    expect(wrapper.text()).toContain('Only use this for local development.')
  })

  it('never sends the read-only secure cookies value back on save', async () => {
    setupSuccessMocks()
    withSettings({ secure_cookies: false })
    mockPut.mockResolvedValue({ data: { secure_cookies: false } })
    const wrapper = await mountAll()

    await wrapper.find('form.form-stack').trigger('submit')
    await flushPromises()

    expect(mockPut).toHaveBeenCalledWith(
      '/system/settings',
      expect.not.objectContaining({ secure_cookies: expect.anything() }),
    )
  })

  it('hides the deployment panel when settings fail to load', async () => {
    setupSuccessMocks()
    const settingsGet = mockGet.getMockImplementation()
    mockGet.mockImplementation(async (url: string) => {
      if (url === '/system/settings') {
        throw new Error('boom')
      }
      return settingsGet?.(url)
    })
    const wrapper = await mountAll()

    expect(wrapper.find('#deployment-secure-cookies').exists()).toBe(false)
    expect(wrapper.text()).toContain('Failed to load settings')
    expect(wrapper.findAll('.accordion-head').map((h) => h.text())).not.toContain('Deployment')
  })

  it('offers no form on defaults when the settings fail to load, but a retry', async () => {
    setupSuccessMocks()
    const settingsGet = mockGet.getMockImplementation()
    mockGet.mockImplementation(async (url: string) => {
      if (url === '/system/settings') throw new Error('boom')
      return settingsGet?.(url)
    })
    const wrapper = await mountAll()
    expect(wrapper.find('#settings-timezone').exists()).toBe(false)

    setupSuccessMocks()
    await wrapper
      .findAll('button')
      .find((b) => b.text() === 'Try again')
      ?.trigger('click')
    await flushPromises()
    expect(wrapper.find('#settings-timezone').exists()).toBe(true)
    expect(wrapper.text()).not.toContain('Failed to load settings')
  })

  it('bounds each retention input to what the server accepts', async () => {
    setupSuccessMocks()
    const wrapper = await mountAll()

    for (const label of groupLabels(wrapper, 'settings-retention-label')) {
      await setDuration(wrapper, label, '1', 'days')
      const input = settingRow(wrapper, label).find('input')
      expect(input.attributes('min'), label).toBe('1')
      expect(input.attributes('max'), label).toBe('36500')
      await input.setValue('36501')
      expect(settingRow(wrapper, label).text(), label).toContain('At most 100 years.')
    }
  })

  it('bounds the borg timeout input to a week', async () => {
    setupSuccessMocks()
    const wrapper = await mountAll()

    await setDuration(wrapper, 'Borg queries', '1', 'seconds')
    const input = settingRow(wrapper, 'Borg queries').find('input')
    expect(input.attributes('min')).toBe('1')
    expect(input.attributes('max')).toBe('604800')
    expect(await helpFor(wrapper, 'Borg queries')).toContain('no restart needed')
  })

  // Until they are saved, these four follow the old catch-all setting, so that
  // is the default to name, not a number of their own.
  it('names the legacy retention as the default of the settings that fall back to it', async () => {
    setupSuccessMocks()
    withSettings({ retention_days: 7, report_retention_days: 30 })
    const wrapper = await mountAll()
    for (const label of [
      'Failed reports',
      'System events',
      'Notification deliveries',
      'Run timelines',
    ]) {
      expect(settingRow(wrapper, label).text(), label).toContain('Default is 1 week.')
    }
    expect(settingRow(wrapper, 'Reports').text()).toContain('Default is forever.')
  })

  it('saves only a change that is valid, and discards one', async () => {
    setupSuccessMocks()
    const wrapper = await mountAll()
    const save = buttonNamed(wrapper, 'Save')!
    expect(save.attributes('disabled')).toBeDefined()
    expect(buttonNamed(wrapper, 'Discard')).toBeUndefined()

    await setDuration(wrapper, 'Stalled backup', '2', 'hours')
    expect(wrapper.text()).toContain('1 unsaved change')
    expect(save.attributes('disabled')).toBeUndefined()

    await setDuration(wrapper, 'Longest backup', '31', 'days')
    expect(wrapper.text()).toContain('2 unsaved changes')
    expect(save.attributes('disabled')).toBeDefined()

    await buttonNamed(wrapper, 'Discard')!.trigger('click')
    expect(shown(wrapper, 'Stalled backup')).toBe('1 hour')
    expect(shown(wrapper, 'Longest backup')).toBe('2 days')
    expect(wrapper.text()).not.toContain('unsaved change')
    expect(save.attributes('disabled')).toBeDefined()
  })

  it('renders Save button for settings', async () => {
    setupSuccessMocks()
    const wrapper = await mountAll()
    const buttons = wrapper.findAll('button')
    const saveBtn = buttons.find((b) => b.text() === 'Save')
    expect(saveBtn).toBeDefined()
  })

  it('leaves database storage to its own page', async () => {
    setupSuccessMocks()
    const wrapper = await mountAll()

    expect(wrapper.text()).not.toContain('Database storage')
    expect(mockGet).not.toHaveBeenCalledWith('/system/database-storage')
  })

  it('shows error message when SSH key API fails', async () => {
    mockGet.mockImplementation((url: string) => {
      if (url === '/system/ssh-public-key') {
        return Promise.reject(new Error('Network error'))
      }
      if (url === '/system/settings') {
        return Promise.resolve({
          data: {
            timezone: 'UTC',
            retention_days: 7,
            report_retention_days: 0,
            failed_report_retention_days: 365,
            system_event_retention_days: 90,
            notification_delivery_retention_days: 30,
            run_event_retention_days: 90,
            borg_query_timeout_secs: 300,
          },
        })
      }
      if (url === '/system/version') {
        return Promise.resolve({
          data: {
            server_version: '0.1.0',
            server_git_sha: '',
            build_timestamp: 'unknown',
            agent_version: null,
          },
        })
      }
      if (url === '/system/database-storage') {
        return Promise.resolve({ data: { database_bytes: 0, other_bytes: 0, relations: [] } })
      }
      return Promise.reject(new Error(`Unexpected GET ${url}`))
    })
    const wrapper = await mountAll()
    expect(wrapper.text()).toContain('Failed to load SSH public key')
  })

  it('opens regenerate confirmation dialog on button click', async () => {
    setupSuccessMocks()
    const wrapper = await mountAll()
    const regenBtn = wrapper.findAll('button').find((b) => b.text() === 'Regenerate')
    expect(regenBtn).toBeDefined()
    await regenBtn!.trigger('click')
    await flushPromises()
    expect(document.body.textContent).toContain('Regenerate SSH key')
  })

  it('shows the admin key apart from the repository key, each with its own copy', async () => {
    setupSuccessMocks()
    const wrapper = await mountAll()

    const repository = wrapper.find('[data-testid="ssh-key-repository"]')
    const admin = wrapper.find('[data-testid="ssh-key-admin"]')
    expect(repository.text()).toContain('Repository key')
    expect(repository.text()).toContain(SSH_KEY)
    expect(repository.text()).not.toContain(ADMIN_KEY)
    expect(admin.text()).toContain('Admin key')
    expect(admin.text()).toContain(ADMIN_KEY)
    expect(admin.text()).not.toContain(SSH_KEY)

    await admin
      .findAll('button')
      .find((b) => b.text() === 'Copy')!
      .trigger('click')
    expect(mockCopy).toHaveBeenCalledWith(ADMIN_KEY)
  })

  it('regenerates the admin key on its own and leaves the repository key', async () => {
    setupSuccessMocks()
    mockPost.mockResolvedValue({
      data: {
        public_key: SSH_KEY,
        admin_public_key: 'ssh-ed25519 AAAA-admin-new assimilate-admin',
      },
    })
    const wrapper = await mountAll()

    await wrapper
      .find('[data-testid="ssh-key-admin"]')
      .findAll('button')
      .find((b) => b.text() === 'Regenerate')!
      .trigger('click')
    await flushPromises()
    expect(document.body.textContent).toContain('Regenerate admin SSH key')
    const confirm = wrapper.findAll('button').filter((b) => b.text() === 'Regenerate Key')
    await confirm[confirm.length - 1]!.trigger('click')
    await flushPromises()

    expect(mockPost).toHaveBeenCalledWith('/system/ssh-regenerate-admin-key')
    expect(mockPost).not.toHaveBeenCalledWith('/system/ssh-regenerate-key')
    expect(wrapper.text()).toContain('ssh-ed25519 AAAA-admin-new assimilate-admin')
    expect(wrapper.text()).toContain(SSH_KEY)
  })

  it('regenerates the SSH key and shows the new public key', async () => {
    setupSuccessMocks()
    mockPost.mockResolvedValue({ data: { public_key: 'ssh-ed25519 AAAA-new' } })
    const wrapper = await mountAll()

    await wrapper
      .findAll('button')
      .find((b) => b.text() === 'Regenerate')!
      .trigger('click')
    await flushPromises()
    await wrapper
      .findAll('button')
      .find((b) => b.text() === 'Regenerate Key')!
      .trigger('click')
    await flushPromises()

    expect(mockPost).toHaveBeenCalledWith('/system/ssh-regenerate-key')
    expect(wrapper.text()).toContain('ssh-ed25519 AAAA-new')
    expect(document.body.textContent).not.toContain('Regenerate SSH Key')
  })

  it('shows what the regeneration left to do under the new key', async () => {
    setupSuccessMocks()
    mockPost.mockResolvedValue({
      data: {
        public_key: 'ssh-ed25519 AAAA-new',
        admin_public_key: 'ssh-ed25519 BBBB',
        ssh_agent: { status: 'failed', message: 'the SSH agent did not take the new key' },
        append_only_repos: [{ id: 3, name: 'offsite' }],
      },
    })
    const wrapper = await mountAll()
    const repositoryKey = wrapper.find('[data-testid="ssh-key-repository"]')

    await repositoryKey.get('.pane-head button').trigger('click')
    await flushPromises()
    await openModal(wrapper).get('.btn-danger').trigger('click')
    await flushPromises()

    expect(repositoryKey.find('[data-testid="ssh-agent-reload-failed"]').text()).toContain(
      'the SSH agent did not take the new key',
    )
    expect(repositoryKey.find('[data-testid="ssh-key-append-only-repos"]').text()).toContain(
      'offsite',
    )
  })

  it('exports the config as a downloadable JSON file', async () => {
    setupSuccessMocks()
    const baseGet = mockGet.getMockImplementation()!
    mockGet.mockImplementation((url: string) => {
      if (url === '/config/export') return Promise.resolve({ data: { version: 1 } })
      return baseGet(url)
    })
    global.URL.createObjectURL = vi.fn().mockReturnValue('blob:test')
    global.URL.revokeObjectURL = vi.fn()

    const wrapper = await mountAll()

    await wrapper
      .findAll('button')
      .find((b) => b.text().includes('Download JSON'))!
      .trigger('click')
    await flushPromises()

    expect(mockGet).toHaveBeenCalledWith('/config/export')
    expect(global.URL.createObjectURL).toHaveBeenCalled()
    expect(global.URL.revokeObjectURL).toHaveBeenCalledWith('blob:test')
  })

  it('resets the system state', async () => {
    setupSuccessMocks()
    mockPost.mockResolvedValue({ data: { cancelled_backups: 2, notified_agents: 1 } })
    const wrapper = await mountAll()

    await wrapper
      .findAll('button')
      .find((b) => b.text() === 'Reset')!
      .trigger('click')
    await flushPromises()
    await wrapper
      .findAll('button')
      .find((b) => b.text() === 'Reset System')!
      .trigger('click')
    await flushPromises()

    expect(mockPost).toHaveBeenCalledWith('/system/reset')
    expect(document.body.textContent).not.toContain('Reset System State')
  })

  it('saves new retention values to API', async () => {
    setupSuccessMocks()
    mockPut.mockResolvedValue({
      data: {
        timezone: 'Europe/Berlin',
        retention_days: 30,
        report_retention_days: 180,
        failed_report_retention_days: 90,
        system_event_retention_days: 45,
        notification_delivery_retention_days: 15,
        run_event_retention_days: 60,
        borg_query_timeout_secs: 600,
        session_idle_timeout_minutes: 480,
      },
    })
    const wrapper = await mountAll()
    await wrapper.find('form.form-stack').trigger('submit')
    await flushPromises()
    expect(mockPut).toHaveBeenCalledWith('/system/settings', {
      retention_days: 30,
      report_retention_days: 365,
      failed_report_retention_days: 365,
      system_event_retention_days: 90,
      notification_delivery_retention_days: 30,
      run_event_retention_days: 90,
      archive_index_retention_days: 0,
      timezone: 'Europe/Berlin',
      borg_query_timeout_secs: 600,
      backup_stall_timeout_secs: 3600,
      started_run_limit_hours: 48,
      session_idle_timeout_minutes: 480,
      public_url: '',
    })
  })

  it('sends the limit for a stalled dump once it is changed', async () => {
    setupSuccessMocks()
    const wrapper = await mountAll()
    expect(shown(wrapper, 'Stalled dump')).toBe('6 hours')

    await setDuration(wrapper, 'Stalled dump', '12', 'hours')
    await wrapper.find('form.form-stack').trigger('submit')
    await flushPromises()

    expect(mockPut).toHaveBeenCalledWith(
      '/system/settings',
      expect.objectContaining({ dump_stall_timeout_secs: 43_200 }),
    )
  })

  it('sends a job limit once it is changed, and not while it cannot be saved', async () => {
    setupSuccessMocks()
    const wrapper = await mountAll()
    const limit = wrapper.get('#settings-max-jobs-per-agent')
    const save = wrapper.get('form.form-stack button[type="submit"]')
    expect((limit.element as HTMLInputElement).value).toBe('')

    await limit.setValue('1.5')
    expect(save.attributes('disabled')).toBeDefined()
    expect(wrapper.text()).toContain('A limit needs a valid value')
    await limit.setValue('2')
    expect(save.attributes('disabled')).toBeUndefined()
    await wrapper.get('form.form-stack').trigger('submit')
    await flushPromises()

    expect(mockPut).toHaveBeenCalledWith(
      '/system/settings',
      expect.objectContaining({ max_concurrent_jobs_per_agent: 2 }),
    )
    expect(mockPut.mock.lastCall?.[1]).toHaveProperty('max_concurrent_jobs', undefined)
  })

  it('updates form values from save response', async () => {
    setupSuccessMocks()
    mockPut.mockResolvedValue({
      data: {
        timezone: 'America/New_York',
        retention_days: 14,
        report_retention_days: 0,
        failed_report_retention_days: 365,
        system_event_retention_days: 90,
        notification_delivery_retention_days: 30,
        borg_query_timeout_secs: 120,
      },
    })
    const wrapper = await mountAll()
    await wrapper.find('form.form-stack').trigger('submit')
    await flushPromises()
    expect(shown(wrapper, 'Reports')).toBe('Forever')
    expect(shown(wrapper, 'Borg queries')).toBe('2 minutes')

    // The legacy retention_days from the response is what the next save sends.
    mockPut.mockClear()
    await wrapper.find('form.form-stack').trigger('submit')
    await flushPromises()
    expect(mockPut).toHaveBeenCalledWith(
      '/system/settings',
      expect.objectContaining({ retention_days: 14 }),
    )
  })

  describe('config import', () => {
    const MOCK_IMPORT_RESULT = {
      hosts_created: 2,
      hosts_updated: 0,
      schedules_created: 3,
      repos_created: 1,
      repos_updated: 0,
      warnings: [],
    }

    async function selectFile(wrapper: VueWrapper, content: string, name: string): Promise<void> {
      const file = new File([content], name, { type: 'application/json' })
      const fileInput = wrapper.find<HTMLInputElement>('input[type="file"]')
      Object.defineProperty(fileInput.element, 'files', {
        value: [file],
        writable: false,
      })
      await fileInput.trigger('change')
      await flushPromises()
    }

    it('renders No file chosen initially', async () => {
      setupSuccessMocks()
      const wrapper = await mountAll()
      expect(wrapper.text()).toContain('No file chosen')
    })

    it('shows filename after file selection', async () => {
      setupSuccessMocks()
      const wrapper = await mountAll()
      await selectFile(wrapper, '{}', 'my-config.json')
      expect(wrapper.text()).toContain('my-config.json')
    })

    it('disables Import button when no file is selected', async () => {
      setupSuccessMocks()
      const wrapper = await mountAll()
      const importBtn = wrapper.findAll('button').find((b) => b.text() === 'Import')!
      expect((importBtn.element as HTMLButtonElement).disabled).toBe(true)
    })

    async function selectAndImport(wrapper: VueWrapper): Promise<void> {
      await selectFile(
        wrapper,
        JSON.stringify({ version: 1, hosts: [], schedules: [], repos: [] }),
        'cfg.json',
      )
      const importBtn = wrapper.findAll('button').find((b) => b.text() === 'Import')!
      await importBtn.trigger('click')
    }

    it('calls API and shows result on successful import', async () => {
      setupSuccessMocks()
      mockPost.mockResolvedValue({ data: MOCK_IMPORT_RESULT })
      const wrapper = await mountAll()
      await selectAndImport(wrapper)
      await flushPromises()
      expect(mockPost).toHaveBeenCalledWith('/config/import', {
        version: 1,
        hosts: [],
        schedules: [],
        repos: [],
      })
      expect(wrapper.text()).toContain('Hosts created: 2')
      expect(wrapper.text()).toContain('Schedules created: 3')
      expect(wrapper.text()).toContain('Repos created: 1')
      expect(wrapper.text()).toContain('Repos updated: 0')
    })

    it('lists import warnings when the API returns any', async () => {
      setupSuccessMocks()
      mockPost.mockResolvedValue({
        data: { ...MOCK_IMPORT_RESULT, warnings: ['schedule "nightly" already exists, skipped'] },
      })
      const wrapper = await mountAll()
      await selectAndImport(wrapper)
      await flushPromises()
      expect(wrapper.text()).toContain('schedule "nightly" already exists, skipped')
    })

    it('shows error when import API fails', async () => {
      setupSuccessMocks()
      mockPost.mockRejectedValue(new Error('Network error'))
      const wrapper = await mountAll()
      await selectAndImport(wrapper)
      await flushPromises()
      expect(wrapper.text()).toContain('Import failed')
    })
  })

  describe('destructive confirmations', () => {
    async function render(): Promise<VueWrapper> {
      return mountAll()
    }

    function button(wrapper: VueWrapper, label: string) {
      const match = wrapper.findAll('button').find((b) => b.text().trim() === label)
      if (!match) throw new Error(`no button labelled "${label}"`)
      return match
    }

    // Both actions are irreversible from the UI's point of view, so the row
    // button only opens a dialog - it must never fire the request itself.
    it.each([
      ['Regenerate', 'Regenerate SSH key'],
      ['Reset', 'Reset system state'],
    ])('opens a confirmation for %s rather than acting immediately', async (trigger, title) => {
      const wrapper = await render()
      mockPost.mockClear()

      await button(wrapper, trigger).trigger('click')
      await flushPromises()

      expect(wrapper.text()).toContain(title)
      expect(mockPost).not.toHaveBeenCalled()
    })

    // Backing out has to be a genuine no-op by either route: the Cancel button
    // and BaseModal's own close event (Escape, backdrop) are wired separately.
    it.each([
      ['Regenerate', 'Cancel'],
      ['Reset', 'Cancel'],
      ['Regenerate', 'dismissal'],
      ['Reset', 'dismissal'],
    ])('does nothing when the %s dialog is closed by %s', async (trigger, how) => {
      const wrapper = await render()
      await button(wrapper, trigger).trigger('click')
      await flushPromises()
      mockPost.mockClear()

      if (how === 'Cancel') {
        await button(wrapper, 'Cancel').trigger('click')
        await flushPromises()
      } else {
        await dismissModal(wrapper)
      }

      expect(mockPost).not.toHaveBeenCalled()
      expect(openModals(wrapper)).toHaveLength(0)
    })

    /** Opens the admin key's Regenerate dialog, on a page with every request answered. */
    async function openAdminRegenerate(): Promise<VueWrapper> {
      setupSuccessMocks()
      const wrapper = await render()
      const regenerate = wrapper
        .find('[data-testid="ssh-key-admin"]')
        .findAll('button')
        .find((b) => b.text() === 'Regenerate')
      if (!regenerate) throw new Error('no Regenerate button for the admin key')
      await regenerate.trigger('click')
      await flushPromises()
      expect(wrapper.text()).toContain('Regenerate admin SSH key')
      return wrapper
    }

    async function pressCancel(wrapper: VueWrapper): Promise<void> {
      await button(wrapper, 'Cancel').trigger('click')
      await flushPromises()
    }

    it.each([
      ['Cancel', pressCancel],
      ['dismissal', dismissModal],
    ])('leaves the admin key alone when its dialog is closed by %s', async (_how, close) => {
      const wrapper = await openAdminRegenerate()
      mockPost.mockClear()

      await close(wrapper)

      expect(mockPost).not.toHaveBeenCalled()
      expect(openModals(wrapper)).toHaveLength(0)
      expect(wrapper.find('[data-testid="ssh-key-admin"]').text()).toContain(ADMIN_KEY)
    })

    it('keeps the admin key dialog open with the error when regenerating fails', async () => {
      const wrapper = await openAdminRegenerate()
      mockPost.mockRejectedValue(new Error('disk full'))

      await button(wrapper, 'Regenerate Key').trigger('click')
      await flushPromises()

      expect(mockPost).toHaveBeenCalledWith('/system/ssh-regenerate-admin-key')
      expect(openModals(wrapper)).toHaveLength(1)
      expect(wrapper.text()).toContain('Failed to regenerate key')
      expect(wrapper.find('[data-testid="ssh-key-admin"]').text()).toContain(ADMIN_KEY)
    })

    it('spells out what a system reset will do before asking to confirm it', async () => {
      const wrapper = await render()
      await button(wrapper, 'Reset').trigger('click')
      await flushPromises()

      const text = wrapper.text()
      expect(text).toContain('Cancel all running and pending backup operations')
      // The reassurance matters as much as the warning: an operator needs to
      // know this is not going to unschedule their backups.
      expect(text).toContain('Schedules are left unchanged.')
    })
  })
})
