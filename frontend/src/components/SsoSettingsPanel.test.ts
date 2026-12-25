// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, type VueWrapper } from '@vue/test-utils'
import { mockApiClientRw } from '../test-utils/sharedMocks'

vi.mock('../api/client', () => mockApiClientRw())

import { apiClient } from '../api/client'
import { renderWithPlugins } from '../test-utils'
import SsoSettingsPanel from './SsoSettingsPanel.vue'
import type { SsoSettings } from '../types/generated'

const SETTINGS: SsoSettings = {
  enabled: true,
  issuer: 'https://id.example.com',
  client_id: 'assimilate',
  client_secret_set: true,
  scopes: 'openid profile',
  button_label: 'Company login',
  username_claim: 'preferred_username',
  groups_claim: 'groups',
  auto_provision: false,
  break_glass_user_id: null,
  mappings: [{ claim_value: 'ops', target: { kind: 'role', id: 2 } }],
  redirect_uri: 'https://backup.example.com/api/auth/sso/callback',
}

const LISTS = new Map<string, unknown>([
  [
    '/roles',
    [
      { id: 1, name: 'admin' },
      { id: 2, name: 'operator' },
    ],
  ],
  ['/groups', [{ id: 7, name: 'backend' }]],
  [
    '/users',
    [
      { id: 1, username: 'root', role: 'admin' },
      { id: 2, username: 'alice', role: 'viewer' },
    ],
  ],
])

async function mountPanel(settings: SsoSettings = SETTINGS): Promise<VueWrapper> {
  vi.mocked(apiClient.get).mockImplementation(
    (url: string) => Promise.resolve({ data: LISTS.get(url) ?? settings }) as never,
  )
  const wrapper = renderWithPlugins(SsoSettingsPanel)
  await flushPromises()
  return wrapper
}

function sent(): Record<string, unknown> {
  return vi.mocked(apiClient.put).mock.calls[0]?.[1] as Record<string, unknown>
}

describe('SsoSettingsPanel', () => {
  beforeEach(() => {
    vi.mocked(apiClient.get).mockReset()
    vi.mocked(apiClient.put).mockReset()
    vi.mocked(apiClient.put).mockResolvedValue({ data: SETTINGS } as never)
  })

  it('shows the settings and the address to register, but no secret', async () => {
    const wrapper = await mountPanel()

    expect(wrapper.find<HTMLInputElement>('#sso-issuer').element.value).toBe(SETTINGS.issuer)
    expect(wrapper.text()).toContain('https://backup.example.com/api/auth/sso/callback')
    const secret = wrapper.find<HTMLInputElement>('#sso-client-secret').element
    expect(secret.value).toBe('')
    expect(secret.placeholder).toContain('keep the stored one')
  })

  it('leaves the stored secret out of what it saves', async () => {
    const wrapper = await mountPanel()
    await wrapper.find('form').trigger('submit')
    await flushPromises()

    expect(sent()).not.toHaveProperty('client_secret')
    expect(sent().mappings).toEqual(SETTINGS.mappings)
  })

  it('saves a new secret, the emergency account and changed mappings', async () => {
    const wrapper = await mountPanel()
    await wrapper.find('#sso-client-id').setValue('other')
    await wrapper.find('#sso-client-secret').setValue('new-secret')
    await wrapper.find('#sso-scopes').setValue('openid email')
    await wrapper.find('#sso-button-label').setValue('SSO')
    await wrapper.find('#sso-username-claim').setValue('email')
    await wrapper.find('#sso-groups-claim').setValue(' ')
    const breakGlass = wrapper.find('#sso-break-glass')
    expect(breakGlass.text()).not.toContain('alice')
    await breakGlass.findAll('option')[1]?.setValue()

    await wrapper.find('[aria-label="Remove mapping 1"]').trigger('click')
    const add = wrapper.findAll('button').find((b) => b.text() === 'Add mapping')
    await add?.trigger('click')
    await add?.trigger('click')
    expect(wrapper.find('[aria-label="Provider group 2"]').attributes()).toHaveProperty('required')
    await wrapper.find('[aria-label="Remove mapping 2"]').trigger('click')
    await wrapper.find('[aria-label="Provider group 1"]').setValue(' devs ')
    const target = wrapper.find('[aria-label="Role or group 1"]')
    expect(target.attributes()).toHaveProperty('required')
    const backend = target.findAll('option').find((o) => o.text() === 'Group: backend')
    await backend?.setValue()
    await wrapper.find('form').trigger('submit')
    await flushPromises()

    expect(sent()).toMatchObject({
      client_id: 'other',
      client_secret: 'new-secret',
      scopes: 'openid email',
      button_label: 'SSO',
      username_claim: 'email',
      groups_claim: null,
      break_glass_user_id: 1,
      mappings: [{ claim_value: 'devs', target: { kind: 'group', id: 7 } }],
    })
  })

  it('no longer requires single sign-on once it is turned off', async () => {
    const wrapper = await mountPanel({ ...SETTINGS, break_glass_user_id: 1 })
    const [enable, provision] = wrapper.findAll('[role="switch"]')
    await enable?.trigger('click')
    await provision?.trigger('click')
    await wrapper.find('form').trigger('submit')
    await flushPromises()

    expect(sent()).toMatchObject({
      enabled: false,
      auto_provision: true,
      break_glass_user_id: null,
    })
  })

  it.each([
    ['redirect URI', "comes from the server's public URL"],
    ['create accounts automatically', 'never joined to an existing account of the same name'],
    ['password sign-in', 'keeps their password for when the provider is down'],
    ['mappings', 'Roles and groups without a mapping stay as they are'],
  ])('explains %s', async (label, explanation) => {
    const wrapper = await mountPanel()
    expect(wrapper.text()).not.toContain(explanation)

    await wrapper.find(`[aria-label="Help: ${label}"]`).trigger('click')

    expect(wrapper.text().replace(/\s+/g, ' ')).toContain(explanation)
  })

  it('says why the settings were not saved', async () => {
    const wrapper = await mountPanel()
    vi.mocked(apiClient.put).mockRejectedValueOnce(new Error('the provider cannot be reached'))
    await wrapper.find('#sso-issuer').setValue('https://other.example.com')
    await wrapper.find('form').trigger('submit')
    await flushPromises()

    expect(wrapper.find('.form-error').text()).not.toBe('')
    expect(wrapper.find<HTMLInputElement>('#sso-issuer').element.value).toBe(
      'https://other.example.com',
    )
  })

  it('asks for the public URL first and shows a failed load', async () => {
    const empty = await mountPanel({
      ...SETTINGS,
      client_secret_set: false,
      groups_claim: null,
      redirect_uri: null,
    })
    expect(empty.text()).toContain('Set the public URL')

    vi.mocked(apiClient.get).mockRejectedValue(new Error('down'))
    const failed = renderWithPlugins(SsoSettingsPanel)
    await flushPromises()
    expect(failed.find('.error-banner').exists()).toBe(true)
    expect(failed.find('form').exists()).toBe(false)
  })
})
