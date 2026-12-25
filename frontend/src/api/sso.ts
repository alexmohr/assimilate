// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { apiClient } from './client'
import type {
  LinkSsoRequest,
  SetSsoIdentityRequest,
  SsoAccount,
  SsoLoginOptions,
  SsoRedirect,
  SsoSettings,
  StartSsoLoginRequest,
  UpdateSsoSettingsRequest,
} from '../types/generated'

/** What the login page shows about single sign-on. Needs no sign-in. */
export async function getSsoLoginOptions(): Promise<SsoLoginOptions> {
  const response = await apiClient.get<SsoLoginOptions>('/auth/sso')
  return response.data
}

/** Starts a sign-in and returns the provider's page to send the browser to. */
export async function startSsoLogin(redirect: string): Promise<string> {
  const request: StartSsoLoginRequest = { redirect }
  const response = await apiClient.post<SsoRedirect>('/auth/sso/login', request)
  return response.data.authorization_url
}

/** Starts linking the signed-in user and returns the provider's page to send the browser to. */
export async function startSsoLink(currentPassword: string): Promise<string> {
  const request: LinkSsoRequest = { current_password: currentPassword }
  const response = await apiClient.post<SsoRedirect>('/auth/sso/link', request)
  return response.data.authorization_url
}

export async function getSsoAccount(): Promise<SsoAccount> {
  const response = await apiClient.get<SsoAccount>('/auth/sso/account')
  return response.data
}

export async function unlinkSsoAccount(): Promise<void> {
  await apiClient.delete('/auth/sso/account')
}

export async function getUserSsoAccount(userId: number): Promise<SsoAccount> {
  const response = await apiClient.get<SsoAccount>(`/users/${userId}/sso`)
  return response.data
}

/** Links a user to the one at the provider whose `sub` claim is `subject`. */
export async function linkUserSsoAccount(userId: number, subject: string): Promise<void> {
  const request: SetSsoIdentityRequest = { subject }
  await apiClient.put(`/users/${userId}/sso`, request)
}

export async function unlinkUserSsoAccount(userId: number): Promise<void> {
  await apiClient.delete(`/users/${userId}/sso`)
}

export async function getSsoSettings(): Promise<SsoSettings> {
  const response = await apiClient.get<SsoSettings>('/system/sso')
  return response.data
}

/** Replaces the settings. The client secret is sent only when a new one was entered. */
export async function updateSsoSettings(request: UpdateSsoSettingsRequest): Promise<SsoSettings> {
  const response = await apiClient.put<SsoSettings>('/system/sso', request)
  return response.data
}
