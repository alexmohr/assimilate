// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { apiClient } from './client'
import type {
  AgentChannelKeyResponse,
  ImportResultResponse,
  MetricsSettingsResponse,
  SettingsResponse,
  SshCertificateAuthorityResponse,
  SshKeyRegeneratedResponse,
  SshPublicKeysResponse,
  SystemModeResponse,
  SystemResetResponse,
  VersionResponse,
} from '../types/generated'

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
  backup_stall_timeout_secs?: number
  dump_stall_timeout_secs?: number
  started_run_limit_hours?: number
  /** The three job limits; 0 stands for no limit. */
  max_concurrent_jobs?: number
  max_concurrent_jobs_per_repo_host?: number
  max_concurrent_jobs_per_agent?: number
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

export async function regenerateSshKey(): Promise<SshKeyRegeneratedResponse> {
  const response = await apiClient.post<SshKeyRegeneratedResponse>('/system/ssh-regenerate-key')
  return response.data
}

/** Replaces the admin key the server logs in to agent hosts with. */
export async function regenerateAdminSshKey(): Promise<SshPublicKeysResponse> {
  const response = await apiClient.post<SshPublicKeysResponse>('/system/ssh-regenerate-admin-key')
  return response.data
}

/** The authority that signs certificates for jobs, if the server has one yet. */
export async function getSshCertificateAuthority(): Promise<SshCertificateAuthorityResponse> {
  const response = await apiClient.get<SshCertificateAuthorityResponse>(
    '/system/ssh-certificate-authority',
  )
  return response.data
}

/** Replaces the authority and has the hosts that take certificates trust it. */
export async function regenerateSshCertificateAuthority(): Promise<SshCertificateAuthorityResponse> {
  const response = await apiClient.post<SshCertificateAuthorityResponse>(
    '/system/ssh-certificate-authority/regenerate',
  )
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

export async function getSystemVersion(): Promise<VersionResponse> {
  const response = await apiClient.get<VersionResponse>('/system/version')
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
