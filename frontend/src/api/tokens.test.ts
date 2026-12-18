// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { beforeEach, describe, expect, it, vi } from 'vitest'
import { apiClient } from './client'

vi.mock('./client')

import { createToken, deleteToken, listTokens } from './tokens'

describe('tokens api', () => {
  beforeEach(() => {
    vi.mocked(apiClient.get).mockReset()
    vi.mocked(apiClient.post).mockReset()
    vi.mocked(apiClient.put).mockReset()
    vi.mocked(apiClient.delete).mockReset()
  })

  it('lists tokens', async () => {
    const token = {
      id: 1,
      user_id: 2,
      name: 'ci-token',
      created_at: '2026-01-01T00:00:00Z',
      last_used_at: null,
    }
    vi.mocked(apiClient.get).mockResolvedValue({ data: { tokens: [token] } })

    await expect(listTokens()).resolves.toEqual([token])
    expect(apiClient.get).toHaveBeenCalledWith('/tokens')
  })

  it('creates a token', async () => {
    const response = {
      token: {
        id: 1,
        user_id: 2,
        name: 'ci-token',
        created_at: '2026-01-01T00:00:00Z',
        last_used_at: null,
      },
      plaintext: 'secret-plaintext-token',
    }
    vi.mocked(apiClient.post).mockResolvedValue({ data: response })

    await expect(createToken('ci-token')).resolves.toEqual(response)
    expect(apiClient.post).toHaveBeenCalledWith('/tokens', { name: 'ci-token' })
  })

  it('creates a monitoring token by naming its scope', async () => {
    vi.mocked(apiClient.post).mockResolvedValue({ data: { plaintext: 'p' } })

    await createToken('prometheus', 'monitoring')

    expect(apiClient.post).toHaveBeenCalledWith('/tokens', {
      name: 'prometheus',
      scope: 'monitoring',
    })
  })

  it('sends a restricted token its permissions and expiry, and no other token any', async () => {
    vi.mocked(apiClient.post).mockResolvedValue({ data: { plaintext: 'p' } })
    const permissions = {
      role_permissions: [],
      repo_permissions: ['view' as const],
      repo_ids: [3],
    }

    await createToken('ci', 'restricted', '2027-01-01T00:00:00.000Z', permissions)
    expect(apiClient.post).toHaveBeenLastCalledWith('/tokens', {
      name: 'ci',
      scope: 'restricted',
      expires_at: '2027-01-01T00:00:00.000Z',
      permissions,
    })

    await createToken('ci', 'full', null, permissions)
    expect(apiClient.post).toHaveBeenLastCalledWith('/tokens', { name: 'ci' })
  })

  // Never expiring is the default, and the server reads a missing field as
  // that, so no expiry is sent rather than an explicit null.
  it('sends no expiry for a token that never expires', async () => {
    vi.mocked(apiClient.post).mockResolvedValue({ data: { plaintext: 'p' } })

    await createToken('ci-token', 'full', null)

    expect(apiClient.post).toHaveBeenCalledWith('/tokens', { name: 'ci-token' })
  })

  it('sends the expiry of a full token without naming its scope', async () => {
    vi.mocked(apiClient.post).mockResolvedValue({ data: { plaintext: 'p' } })

    await createToken('ci-token', 'full', '2026-07-01T00:00:00.000Z')

    expect(apiClient.post).toHaveBeenCalledWith('/tokens', {
      name: 'ci-token',
      expires_at: '2026-07-01T00:00:00.000Z',
    })
  })

  it('sends both the scope and the expiry of a monitoring token', async () => {
    vi.mocked(apiClient.post).mockResolvedValue({ data: { plaintext: 'p' } })

    await createToken('prometheus', 'monitoring', '2026-07-01T00:00:00.000Z')

    expect(apiClient.post).toHaveBeenCalledWith('/tokens', {
      name: 'prometheus',
      scope: 'monitoring',
      expires_at: '2026-07-01T00:00:00.000Z',
    })
  })

  it('deletes a token', async () => {
    vi.mocked(apiClient.delete).mockResolvedValue({})

    await deleteToken(4)

    expect(apiClient.delete).toHaveBeenCalledWith('/tokens/4')
  })
})
