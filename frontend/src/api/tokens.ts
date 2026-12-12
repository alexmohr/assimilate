// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { apiClient } from './client'
import type {
  ApiTokenPermissions,
  ApiTokenResponse,
  ApiTokenScope,
  CreateApiTokenResponse,
  ListApiTokensResponse,
} from '../types/generated'

export type ApiToken = ApiTokenResponse

export async function listTokens(): Promise<ApiToken[]> {
  const response = await apiClient.get<ListApiTokensResponse>('/tokens')
  return response.data.tokens
}

/**
 * Creates a token. A full token is the server's default, so its request
 * carries only the name, exactly as it did before tokens had a scope. Only a
 * restricted token carries `permissions`.
 */
export async function createToken(
  name: string,
  scope: ApiTokenScope = 'full',
  expiresAt: string | null = null,
  permissions: ApiTokenPermissions | null = null,
): Promise<CreateApiTokenResponse> {
  const body = {
    name,
    ...(scope === 'full' ? {} : { scope }),
    ...(expiresAt === null ? {} : { expires_at: expiresAt }),
    ...(scope === 'restricted' && permissions !== null ? { permissions } : {}),
  }
  const response = await apiClient.post<CreateApiTokenResponse>('/tokens', body)
  return response.data
}

export async function deleteToken(id: number): Promise<void> {
  await apiClient.delete(`/tokens/${id}`)
}
