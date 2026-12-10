// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { describe, it, expect, vi, beforeEach } from 'vitest'
import { flushPromises } from '@vue/test-utils'
import { cancelThenConfirmDelete, renderWithPlugins } from '../test-utils'
import TokensView from './TokensView.vue'

vi.mock('../api/client', () => ({
  apiClient: {
    get: vi.fn(),
    post: vi.fn(),
    put: vi.fn(),
    delete: vi.fn(),
  },
}))

const mockCopyToClipboard = vi.fn()
vi.mock('../composables/useClipboard', () => ({
  useClipboard: () => ({ copied: { value: false }, copy: mockCopyToClipboard }),
}))

vi.mock('../utils/format', () => ({
  formatDate: (v: string | null | undefined, fallback = '') => v ?? fallback,
}))

import { apiClient } from '../api/client'

interface ApiToken {
  id: number
  user_id: number
  name: string
  created_at: string
  last_used_at: string | null
}

const mockTokens: ApiToken[] = [
  {
    id: 1,
    user_id: 1,
    name: 'CI pipeline',
    created_at: '2026-01-01T00:00:00Z',
    last_used_at: null,
  },
  {
    id: 2,
    user_id: 1,
    name: 'deploy-bot',
    created_at: '2026-01-02T00:00:00Z',
    last_used_at: '2026-05-01T00:00:00Z',
  },
]

const mockApiGet = apiClient.get as ReturnType<typeof vi.fn>

const ADMIN = { auth: { user: { role: 'admin' } } }

beforeEach(() => {
  vi.clearAllMocks()
  mockApiGet.mockResolvedValue({ data: { tokens: mockTokens } })
})

describe('TokensView', () => {
  it('renders token names after loading', async () => {
    const wrapper = renderWithPlugins(TokensView)

    await flushPromises()

    expect(wrapper.text()).toContain('CI pipeline')
    expect(wrapper.text()).toContain('deploy-bot')
  })

  // F-47, the same gap UsersView had: before this the view rendered an empty
  // table on a failed load, which reads as "no tokens exist" rather than "we
  // could not ask".
  it('explains a failed load instead of showing an empty table', async () => {
    mockApiGet.mockRejectedValue(new Error('tokens unavailable'))

    const wrapper = renderWithPlugins(TokensView)
    await flushPromises()

    expect(wrapper.find('.error-banner').text()).toContain('tokens unavailable')
    expect(wrapper.find('table').exists()).toBe(false)
  })

  it('renders New button for creating tokens', async () => {
    const wrapper = renderWithPlugins(TokensView)

    await flushPromises()

    const buttons = wrapper.findAll('button')
    const newButton = buttons.find((b) => b.text().includes('New'))
    expect(newButton).toBeDefined()
  })

  it('opens create token modal on New button click', async () => {
    const wrapper = renderWithPlugins(TokensView)

    await flushPromises()

    const buttons = wrapper.findAll('button')
    const newButton = buttons.find((b) => b.text().includes('New'))
    await newButton!.trigger('click')

    expect(wrapper.text()).toContain('New API token')
  })

  it('renders token table with correct headers', async () => {
    const wrapper = renderWithPlugins(TokensView)

    await flushPromises()

    const headers = wrapper.findAll('th')
    const headerText = headers.map((h) => h.text())
    expect(headerText).toContain('Name')
    expect(headerText).toContain('Created')
    expect(headerText).toContain('Last used')
  })

  it('does not display token secret in the list (masked)', async () => {
    const wrapper = renderWithPlugins(TokensView)

    await flushPromises()

    expect(wrapper.find('.token-text').exists()).toBe(false)
  })

  it('shows empty state when no tokens exist', async () => {
    mockApiGet.mockResolvedValue({ data: { tokens: [] } })

    const wrapper = renderWithPlugins(TokensView)

    await flushPromises()

    expect(wrapper.text()).toContain('No API tokens')
  })

  it('opens the create modal from the empty state action', async () => {
    mockApiGet.mockResolvedValue({ data: { tokens: [] } })

    const wrapper = renderWithPlugins(TokensView)
    await flushPromises()

    await wrapper.find('.empty-action').trigger('click')

    expect(wrapper.text()).toContain('New API token')
  })

  it('closes the create modal via the close button and clicking the overlay', async () => {
    const wrapper = renderWithPlugins(TokensView)
    await flushPromises()

    await wrapper
      .findAll('button')
      .find((b) => b.text().includes('New'))!
      .trigger('click')
    expect(wrapper.text()).toContain('New API token')

    await wrapper.find('button.modal-close').trigger('click')
    expect(wrapper.find('.modal-backdrop').exists()).toBe(false)

    await wrapper
      .findAll('button')
      .find((b) => b.text().includes('New'))!
      .trigger('click')
    expect(wrapper.text()).toContain('New API token')

    await wrapper.find('.modal-backdrop').trigger('mousedown')
    expect(wrapper.find('.modal-backdrop').exists()).toBe(false)
  })

  it('creates a token and shows the plaintext once', async () => {
    const mockApiPost = apiClient.post as ReturnType<typeof vi.fn>
    mockApiPost.mockResolvedValue({
      data: { token: mockTokens[0], plaintext: 'secret-token-value' },
    })
    const wrapper = renderWithPlugins(TokensView)
    await flushPromises()

    const buttons = wrapper.findAll('button')
    await buttons.find((b) => b.text().includes('New'))!.trigger('click')

    await wrapper.find('#token-name').setValue('deploy-key')
    await wrapper.find('form').trigger('submit')
    await flushPromises()

    expect(mockApiPost).toHaveBeenCalledWith('/tokens', { name: 'deploy-key' })
    expect(wrapper.text()).toContain('secret-token-value')
    expect(wrapper.text()).toContain('Token created')

    await wrapper.find('.token-box button').trigger('click')
    expect(mockCopyToClipboard).toHaveBeenCalledWith('secret-token-value')

    await wrapper
      .findAll('button')
      .find((b) => b.text() === 'Done')!
      .trigger('click')
    await flushPromises()
    expect(wrapper.find('.modal-backdrop').exists()).toBe(false)
  })

  it('creates a monitoring token and says where it is used', async () => {
    const mockApiPost = apiClient.post as ReturnType<typeof vi.fn>
    mockApiPost.mockResolvedValue({
      data: { token: { ...mockTokens[0], scope: 'monitoring' }, plaintext: 'scrape-token' },
    })
    const wrapper = renderWithPlugins(TokensView, { storeState: ADMIN })
    await flushPromises()

    await wrapper
      .findAll('button')
      .find((b) => b.text().includes('New'))!
      .trigger('click')
    await wrapper.find('#token-name').setValue('prometheus')
    await wrapper.find('#token-scope').setValue('monitoring')
    expect(wrapper.text()).toContain('Can only scrape /metrics')
    await wrapper.find('form').trigger('submit')
    await flushPromises()

    expect(mockApiPost).toHaveBeenCalledWith('/tokens', {
      name: 'prometheus',
      scope: 'monitoring',
    })
    expect(wrapper.text()).toContain('scrape-token')
    expect(wrapper.text()).toContain('bearer token for /metrics')
  })

  it('creates a restricted token limited to one repository with the permissions picked', async () => {
    const mockApiPost = apiClient.post as ReturnType<typeof vi.fn>
    mockApiGet.mockImplementation((url: string) => {
      if (url === '/users/7/effective-permissions') {
        return Promise.resolve({
          data: {
            id: 0,
            name: 'effective',
            created_at: '2026-01-01T00:00:00Z',
            can_create_agent: false,
            can_delete_agent: false,
            can_delete_own_agent: false,
            can_create_repo: false,
            can_delete_repo: true,
            can_delete_own_repo: false,
            can_create_schedule: true,
            can_delete_schedule: false,
            can_delete_own_schedule: false,
            can_manage_tags: false,
            can_view_all_repos: false,
            can_manage_tunnels: false,
            can_upgrade_agent: false,
            can_view_all_agents: false,
          },
        })
      }
      if (url === '/repos') {
        return Promise.resolve({
          data: [
            { id: 4, name: 'web-daily' },
            { id: 9, name: 'db-hourly' },
          ],
        })
      }
      return Promise.resolve({ data: { tokens: mockTokens } })
    })
    mockApiPost.mockResolvedValue({
      data: { token: { ...mockTokens[0], scope: 'restricted' }, plaintext: 'scoped-token' },
    })
    const wrapper = renderWithPlugins(TokensView, {
      storeState: { auth: { user: { id: 7, role: 'admin' } } },
    })
    await flushPromises()

    await wrapper
      .findAll('button')
      .find((b) => b.text().includes('New'))!
      .trigger('click')
    await wrapper.find('#token-name').setValue('ci-web')
    await wrapper.find('#token-scope').setValue('restricted')
    await flushPromises()

    const save = wrapper.find<HTMLButtonElement>('button[type="submit"]')
    expect(save.element.disabled).toBe(true)
    expect(wrapper.text()).toContain('Pick at least one permission.')
    // Only what the user holds is offered.
    const roles = wrapper.find('[data-testid="admin-token-role-permissions"]')
    expect(roles.text()).toContain('Create schedule')
    expect(roles.text()).toContain('Delete repo (admin)')
    expect(roles.text()).not.toContain('Manage tags')

    const check = async (container: string, label: string): Promise<void> => {
      const box = wrapper
        .find(`[data-testid="${container}"]`)
        .findAll('label')
        .find((l) => l.text() === label)!
        .find('input')
      await box.setValue(true)
    }
    await check('admin-token-repo-permissions', 'View')
    await check('admin-token-repo-permissions', 'Backup')
    await check('admin-token-role-permissions', 'Create schedule')
    await check('admin-token-role-permissions', 'Delete repo (admin)')
    await wrapper.find('#admin-token-limit-repos').setValue(true)
    expect(save.element.disabled).toBe(true)
    expect(wrapper.text()).toContain('Pick at least one repository.')
    const adminBox = wrapper
      .find('[data-testid="admin-token-role-permissions"]')
      .findAll('label')
      .find((l) => l.text() === 'Delete repo (admin)')!
      .find<HTMLInputElement>('input')
    expect(adminBox.element.disabled).toBe(true)
    expect(adminBox.element.checked).toBe(false)
    await check('admin-token-repos', 'web-daily')
    expect(save.element.disabled).toBe(false)

    await wrapper.find('form').trigger('submit')
    await flushPromises()

    expect(mockApiPost).toHaveBeenCalledWith('/tokens', {
      name: 'ci-web',
      scope: 'restricted',
      permissions: {
        role_permissions: ['create_schedule'],
        repo_permissions: ['view', 'backup'],
        repo_ids: [4],
      },
    })
    expect(wrapper.text()).toContain('scoped-token')
  })

  it('creates a token that expires on a picked day and says when it stops working', async () => {
    const mockApiPost = apiClient.post as ReturnType<typeof vi.fn>
    mockApiPost.mockResolvedValue({
      data: { token: mockTokens[0], plaintext: 'dated-token' },
    })
    const wrapper = renderWithPlugins(TokensView)
    await flushPromises()

    await wrapper
      .findAll('button')
      .find((b) => b.text().includes('New'))!
      .trigger('click')
    await wrapper.find('#token-name').setValue('short-lived')
    await wrapper.find('#admin-token-expiry').setValue('date')
    expect(wrapper.text()).toContain('Pick the day it stops working.')
    const create = () => wrapper.findAll('button').find((b) => b.text() === 'Create')!
    // Without a day the token would never expire, so it cannot be created yet.
    expect(create().attributes('disabled')).toBeDefined()
    await wrapper.find('#admin-token-expiry-date').setValue('2099-07-15')
    expect(create().attributes('disabled')).toBeUndefined()
    await wrapper.find('form').trigger('submit')
    await flushPromises()

    const expiresAt = new Date('2099-07-15T23:59:59').toISOString()
    expect(mockApiPost).toHaveBeenCalledWith('/tokens', {
      name: 'short-lived',
      expires_at: expiresAt,
    })
    expect(wrapper.text()).toContain(`It stops working on ${expiresAt}.`)
  })

  it('starts every new token as a full one', async () => {
    const wrapper = renderWithPlugins(TokensView, { storeState: ADMIN })
    await flushPromises()
    const openNew = async (): Promise<void> => {
      await wrapper
        .findAll('button')
        .find((b) => b.text().includes('New'))!
        .trigger('click')
    }

    await openNew()
    await wrapper.find('#token-scope').setValue('monitoring')
    await wrapper.find('button.modal-close').trigger('click')
    await openNew()

    expect(wrapper.find<HTMLSelectElement>('#token-scope').element.value).toBe('full')
    expect(wrapper.text()).toContain('Acts as you on every API endpoint.')
  })

  // The server refuses a monitoring token to anyone but an admin, so nobody
  // else is offered one: their form has no access choice and makes a full token.
  it('offers the monitoring access only to an admin', async () => {
    const mockApiPost = apiClient.post as ReturnType<typeof vi.fn>
    mockApiPost.mockResolvedValue({
      data: { token: { ...mockTokens[0], scope: 'full' }, plaintext: 'full-token' },
    })
    const wrapper = renderWithPlugins(TokensView, {
      storeState: { auth: { user: { role: 'viewer' } } },
    })
    await flushPromises()

    await wrapper
      .findAll('button')
      .find((b) => b.text().includes('New'))!
      .trigger('click')
    expect(wrapper.find('#token-scope').exists()).toBe(false)
    expect(wrapper.text()).not.toContain('Monitoring')
    await wrapper.find('#token-name').setValue('ci')
    await wrapper.find('form').trigger('submit')
    await flushPromises()

    // A full token is the server's default, so the request names no scope.
    expect(mockApiPost).toHaveBeenCalledWith('/tokens', { name: 'ci' })
  })

  it('cancels the delete confirm dialog, then deletes a token once confirmed', async () => {
    const mockApiDelete = apiClient.delete as ReturnType<typeof vi.fn>
    mockApiDelete.mockResolvedValue({ data: {} })
    const wrapper = renderWithPlugins(TokensView)
    await flushPromises()
    expect(wrapper.text()).toContain('CI pipeline')

    await cancelThenConfirmDelete(wrapper, mockApiDelete, '/tokens/1')
  })

  it('shows an error when deleting a token fails', async () => {
    const mockApiDelete = apiClient.delete as ReturnType<typeof vi.fn>
    mockApiDelete.mockRejectedValue(new Error('network error'))
    const wrapper = renderWithPlugins(TokensView)
    await flushPromises()

    const deleteButton = wrapper.findAll('button.btn-danger-text')[0]
    await deleteButton!.trigger('click')
    await wrapper.find('button.btn-danger').trigger('click')
    await flushPromises()

    expect(wrapper.find('.form-error').exists()).toBe(true)
    expect(wrapper.find('.modal-backdrop').exists()).toBe(true)
  })
})
