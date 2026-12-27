// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { describe, it, expect, vi, beforeEach } from 'vitest'
import { flushPromises } from '@vue/test-utils'
import { renderWithPlugins } from '../test-utils'
import TokenAccessField from './TokenAccessField.vue'
import { emptyPermissionDraft } from '../utils/tokenPermissions'

vi.mock('../api/client', () => ({
  apiClient: { get: vi.fn(), post: vi.fn(), put: vi.fn(), delete: vi.fn() },
}))

import { apiClient } from '../api/client'

const mockApiGet = apiClient.get as ReturnType<typeof vi.fn>

function render(
  scope: 'full' | 'restricted',
  allowMonitoring = false,
): ReturnType<typeof renderWithPlugins> {
  return renderWithPlugins(TokenAccessField, {
    storeState: { auth: { user: { id: 3, role: 'viewer' } } },
    props: {
      idPrefix: 'profile-token',
      allowMonitoring,
      modelValue: scope,
      permissions: emptyPermissionDraft(),
    },
  })
}

beforeEach(() => {
  vi.clearAllMocks()
})

describe('TokenAccessField', () => {
  it('offers anyone who may not create a monitoring token a checkbox, not a choice of three', async () => {
    const wrapper = render('full')
    await flushPromises()

    expect(wrapper.find('select').exists()).toBe(false)
    expect(wrapper.text()).not.toContain('Monitoring')
    expect(wrapper.text()).toContain('Acts as you on every API endpoint.')
    expect(mockApiGet).not.toHaveBeenCalled()

    await wrapper.find('#profile-token-restricted').setValue(true)
    expect(wrapper.emitted('update:modelValue')).toEqual([['restricted']])
  })

  it('loads what the user holds once restricted, and offers no role permission they lack', async () => {
    mockApiGet.mockImplementation((url: string) =>
      Promise.resolve({
        data:
          url === '/repos'
            ? [{ id: 1, name: 'only-repo' }]
            : { id: 0, name: 'effective', created_at: '', can_manage_tags: false },
      }),
    )
    const wrapper = render('restricted')
    await flushPromises()

    expect(mockApiGet).toHaveBeenCalledWith('/users/3/effective-permissions')
    expect(mockApiGet).toHaveBeenCalledWith('/repos')
    expect(wrapper.find('[data-testid="profile-token-role-permissions"]').exists()).toBe(false)
    expect(wrapper.find('[data-testid="profile-token-repo-permissions"]').text()).toContain(
      'Extract',
    )
    expect(wrapper.text()).toContain('Pick at least one permission.')
  })

  it('does not offer a role permission that does nothing, even to its holder', async () => {
    mockApiGet.mockImplementation((url: string) =>
      Promise.resolve({
        data:
          url === '/repos'
            ? []
            : {
                can_create_repo: true,
                can_delete_own_repo: true,
                can_manage_tunnels: true,
                can_manage_tags: true,
              },
      }),
    )
    const wrapper = render('restricted')
    await flushPromises()

    const offered = wrapper
      .find('[data-testid="profile-token-role-permissions"]')
      .findAll('label')
      .map((label) => label.text())
    expect(offered).toEqual(['Manage tags'])
  })

  it('says so when the permissions cannot be loaded', async () => {
    mockApiGet.mockRejectedValue(new Error('network error'))
    const wrapper = render('restricted')
    await flushPromises()

    expect(wrapper.find('.form-error').exists()).toBe(true)
    expect(wrapper.find('[data-testid="profile-token-repo-permissions"]').exists()).toBe(false)
  })

  it('takes a ticked permission or repository back out when it is unticked', async () => {
    mockApiGet.mockImplementation((url: string) =>
      Promise.resolve({
        data:
          url === '/repos'
            ? [{ id: 1, name: 'only-repo' }]
            : { id: 0, name: 'effective', created_at: '', can_create_agent: true },
      }),
    )
    const picked = {
      rolePermissions: ['create_agent' as const],
      repoPermissions: ['view' as const],
      limitRepos: true,
      repoIds: [1],
    }
    const wrapper = renderWithPlugins(TokenAccessField, {
      storeState: { auth: { user: { id: 3, role: 'viewer' } } },
      props: {
        idPrefix: 'profile-token',
        allowMonitoring: false,
        modelValue: 'restricted',
        permissions: picked,
      },
    })
    await flushPromises()

    const checkbox = (group: string, label: string) =>
      wrapper
        .find(`[data-testid="profile-token-${group}"]`)
        .findAll('label')
        .find((l) => l.text() === label)!
        .find('input')
    await checkbox('role-permissions', 'Create agent').setValue(false)
    await checkbox('repo-permissions', 'View').setValue(false)
    await checkbox('repos', 'only-repo').setValue(false)

    expect(wrapper.emitted('update:permissions')).toEqual([
      [{ ...picked, rolePermissions: [] }],
      [{ ...picked, rolePermissions: [], repoPermissions: [] }],
      [{ limitRepos: true, rolePermissions: [], repoPermissions: [], repoIds: [] }],
    ])
  })
})
