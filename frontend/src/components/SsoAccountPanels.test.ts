// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, type VueWrapper } from '@vue/test-utils'
import { mockApiClientRw } from '../test-utils/sharedMocks'

const query = vi.hoisted((): { value: Record<string, string> } => ({ value: {} }))
vi.mock('../api/client', () => mockApiClientRw())
vi.mock('vue-router', async (importOriginal) => ({
  ...(await importOriginal<object>()),
  useRoute: vi.fn(() => ({ query: query.value })),
}))

import { apiClient } from '../api/client'
import { renderWithPlugins } from '../test-utils'
import { clickButton, dialogButton } from '../test-utils/dom'
import ProfileSsoPanel from './ProfileSsoPanel.vue'
import UserSsoPanel from './UserSsoPanel.vue'
import type { SsoAccount } from '../types/generated'

const UNLINKED: SsoAccount = { enabled: true, has_password: true, identity: null }
const LINKED: SsoAccount = {
  ...UNLINKED,
  identity: {
    issuer: 'https://id.example.com',
    subject: 'user-1',
    linked_at: '2026-01-02T03:04:05Z',
    last_login_at: null,
  },
}

function serverHas(account: SsoAccount): void {
  vi.mocked(apiClient.get).mockResolvedValue({ data: account } as never)
}

async function mountProfile(): Promise<VueWrapper> {
  const wrapper = renderWithPlugins(ProfileSsoPanel)
  await flushPromises()
  return wrapper
}

async function mountUser(): Promise<VueWrapper> {
  const wrapper = renderWithPlugins(UserSsoPanel, { props: { userId: 4 } })
  await flushPromises()
  return wrapper
}

beforeEach(() => {
  document.body.innerHTML = ''
  query.value = {}
  for (const verb of [apiClient.get, apiClient.put, apiClient.post, apiClient.delete]) {
    vi.mocked(verb).mockReset()
    vi.mocked(verb).mockResolvedValue({ data: null } as never)
  }
})

describe.each([
  { name: 'ProfileSsoPanel', mount: mountProfile, unlinkUrl: '/auth/sso/account' },
  { name: 'UserSsoPanel', mount: mountUser, unlinkUrl: '/users/4/sso' },
])('$name', ({ mount, unlinkUrl }) => {
  it('shows who the account is at the provider and unlinks it', async () => {
    serverHas(LINKED)
    const wrapper = await mount()
    expect(wrapper.text()).toContain('user-1')
    expect(wrapper.text()).toContain('never')

    await clickButton(wrapper, 'Unlink account')
    vi.mocked(apiClient.delete).mockRejectedValueOnce(new Error('refused'))
    dialogButton('Unlink').click()
    await flushPromises()
    expect(document.body.textContent).toContain('user-1')

    serverHas(UNLINKED)
    dialogButton('Unlink').click()
    await flushPromises()
    expect(apiClient.delete).toHaveBeenLastCalledWith(unlinkUrl)
    expect(wrapper.text()).not.toContain('user-1')
    expect(wrapper.find('form').exists()).toBe(true)
  })

  it('offers nothing while single sign-on is off', async () => {
    serverHas({ ...UNLINKED, enabled: false })
    const wrapper = await mount()
    expect(wrapper.find('form').exists()).toBe(false)
    expect(wrapper.text()).toContain('Single sign-on is off')
  })

  it('shows a failed load', async () => {
    vi.mocked(apiClient.get).mockRejectedValue(new Error('down'))
    const wrapper = await mount()
    expect(wrapper.find('.error-banner').exists()).toBe(true)
  })

  it('leaves an unlink that was not confirmed alone', async () => {
    serverHas(LINKED)
    const wrapper = await mount()
    await clickButton(wrapper, 'Unlink account')
    dialogButton('Cancel').click()
    await flushPromises()
    expect(apiClient.delete).not.toHaveBeenCalled()
  })
})

describe('ProfileSsoPanel', () => {
  it('goes to the provider to link, with the password', async () => {
    serverHas(UNLINKED)
    const assign = vi.fn()
    vi.stubGlobal('location', { assign })
    vi.mocked(apiClient.post).mockResolvedValue({
      data: { authorization_url: 'https://id.example.com/authorize' },
    } as never)
    const wrapper = await mountProfile()
    await wrapper.find('#sso-link-password').setValue('hunter2')
    await wrapper.find('form').trigger('submit')
    await flushPromises()

    expect(apiClient.post).toHaveBeenCalledWith('/auth/sso/link', { current_password: 'hunter2' })
    expect(assign).toHaveBeenCalledWith('https://id.example.com/authorize')
    vi.unstubAllGlobals()
  })

  it('says why linking did not start', async () => {
    serverHas(UNLINKED)
    vi.mocked(apiClient.post).mockRejectedValue(new Error('wrong password'))
    const wrapper = await mountProfile()
    await wrapper.find('#sso-link-password').setValue('wrong')
    await wrapper.find('form').trigger('submit')
    await flushPromises()
    expect(wrapper.find('.form-error').exists()).toBe(true)
  })

  it('says what came of the trip to the provider', async () => {
    query.value = { sso: 'linked' }
    serverHas(LINKED)
    expect((await mountProfile()).find('.form-success').text()).toContain('is linked')

    query.value = { sso_error: 'already_linked' }
    serverHas(UNLINKED)
    const failed = await mountProfile()
    expect(failed.find('[data-testid="sso-return-error"]').text()).toContain('another account')
  })
})

describe('UserSsoPanel', () => {
  it('links the user by their permanent ID at the provider', async () => {
    serverHas({ ...UNLINKED, has_password: false })
    const wrapper = await mountUser()
    expect(wrapper.text()).toContain('has no password')
    await wrapper.find('#user-sso-subject').setValue(' user-1 ')

    vi.mocked(apiClient.put).mockRejectedValueOnce(new Error('linked to another account'))
    await wrapper.find('form').trigger('submit')
    await flushPromises()
    expect(wrapper.find('.form-error').exists()).toBe(true)

    serverHas(LINKED)
    await wrapper.find('form').trigger('submit')
    await flushPromises()
    expect(apiClient.put).toHaveBeenLastCalledWith('/users/4/sso', { subject: 'user-1' })
    expect(wrapper.text()).toContain('user-1')
  })
})
