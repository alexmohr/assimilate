// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { describe, expect, it, vi } from 'vitest'
import { mockApiClientRw } from '../test-utils/sharedMocks'

vi.mock('./client', () => mockApiClientRw())

import { apiClient } from './client'
import { getSsoLoginOptions, startSsoLogin } from './sso'

describe('sso api', () => {
  it('reads what the login page offers', async () => {
    const options = { button_label: 'Company login', required: false }
    vi.mocked(apiClient.get).mockResolvedValue({ data: options } as never)

    expect(await getSsoLoginOptions()).toEqual(options)
    expect(apiClient.get).toHaveBeenCalledWith('/auth/sso')
  })

  it('starts a sign-in with the page to come back to', async () => {
    const provider = 'https://id.example.com/authorize'
    vi.mocked(apiClient.post).mockResolvedValue({ data: { authorization_url: provider } } as never)

    expect(await startSsoLogin('/repos')).toBe(provider)
    expect(apiClient.post).toHaveBeenCalledWith('/auth/sso/login', { redirect: '/repos' })
  })
})
