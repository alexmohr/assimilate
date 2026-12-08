// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { apiClient } from './client'
import type {
  AdminSshPublicKeyResponse,
  AgentChannelKeyResponse,
  ImportResultResponse,
  MetricsSettingsResponse,
  SettingsResponse,
  SshPublicKeyResponse,
  SystemModeResponse,
  SystemResetResponse,
  VersionResponse,
} from '../types/generated'

export type VersionInfo = VersionResponse

/** The server's SSH public keys: the repository key and the admin key. */
export type SshPublicKeysResponse = SshPublicKeyResponse & AdminSshPublicKeyResponse

export interface DatabaseRelationSize {
  table_name: string
  table_bytes: number
  index_bytes: number
  toast_bytes: number
  total_bytes: number
}

export interface DatabaseStorageResponse {
  database_bytes: number
  other_bytes: number
  relations: DatabaseRelationSize[]
}

export interface UpdateSettingsRequest {
  retention_days: number
  report_retention_days: number
  failed_report_retention_days: number
  system_event_retention_days: number
  notification_delivery_retention_days: number
  run_event_retention_days: number
  archive_index_retention_days: number
  timezone: string | undefined
  borg_query_timeout_secs: number
  session_idle_timeout_minutes: number
  /** Empty clears the setting. */
  public_url: string
}

export async function getSshPublicKey(): Promise<SshPublicKeysResponse> {
  const response = await apiClient.get<SshPublicKeysResponse>('/system/ssh-public-key')
  return response.data
}

export async function getAgentChannelKey(): Promise<AgentChannelKeyResponse> {
  const response = await apiClient.get<AgentChannelKeyResponse>('/system/agent-channel-key')
  return response.data
}

export async function regenerateSshKey(): Promise<SshPublicKeysResponse> {
  const response = await apiClient.post<SshPublicKeysResponse>('/system/ssh-regenerate-key')
  return response.data
}

/** Replaces the admin key the server logs in to agent hosts with. */
export async function regenerateAdminSshKey(): Promise<SshPublicKeysResponse> {
  const response = await apiClient.post<SshPublicKeysResponse>('/system/ssh-regenerate-admin-key')
  return response.data
}

export async function getSystemSettings(): Promise<SettingsResponse> {
  const response = await apiClient.get<SettingsResponse>('/system/settings')
  return response.data
}

export async function updateSystemSettings(data: UpdateSettingsRequest): Promise<SettingsResponse> {
  const response = await apiClient.put<SettingsResponse>('/system/settings', data)
  return response.data
}

export interface UpdateMetricsSettingsRequest {
  enabled: boolean
  /** CIDR ranges or bare addresses that may scrape without a token. */
  allowed_networks: string[]
}

export async function getMetricsSettings(): Promise<MetricsSettingsResponse> {
  const response = await apiClient.get<MetricsSettingsResponse>('/system/metrics')
  return response.data
}

export async function updateMetricsSettings(
  data: UpdateMetricsSettingsRequest,
): Promise<MetricsSettingsResponse> {
  const response = await apiClient.put<MetricsSettingsResponse>('/system/metrics', data)
  return response.data
}

/** Public: readable before login, so the UI can pick its pages up front. */
export async function getSystemMode(): Promise<SystemModeResponse> {
  const response = await apiClient.get<SystemModeResponse>('/system/mode')
  return response.data
}

export async function getSystemVersion(): Promise<VersionInfo> {
  const response = await apiClient.get<VersionInfo>('/system/version')
  return response.data
}

export async function getDatabaseStorage(): Promise<DatabaseStorageResponse> {
  const response = await apiClient.get<DatabaseStorageResponse>('/system/database-storage')
  return response.data
}

export async function resetSystem(): Promise<SystemResetResponse> {
  const response = await apiClient.post<SystemResetResponse>('/system/reset')
  return response.data
}

export async function exportConfig(): Promise<unknown> {
  const response = await apiClient.get<unknown>('/config/export')
  return response.data
}

export async function importConfig(payload: unknown): Promise<ImportResultResponse> {
  const response = await apiClient.post<ImportResultResponse>('/config/import', payload)
  return response.data
}

export async function getHealth(): Promise<void> {
  await apiClient.get('/health')
}
