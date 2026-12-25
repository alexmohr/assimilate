// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { apiClient } from './client'
import type {
  CreateChannelRequest,
  CreateRuleRequest,
  NotificationChannelResponse,
  NotificationDeliveryResponse,
  NotificationRuleResponse,
  PushSubscriptionResponse,
  SmtpSecurity,
  SummaryReportPreview,
  SummaryReportSettings,
  TemplatePreviewRequest,
  TemplatePreviewResponse,
  UpdateChannelRequest,
} from '../types/generated'

export async function listChannels(): Promise<NotificationChannelResponse[]> {
  const response = await apiClient.get<NotificationChannelResponse[]>('/notifications/channels')
  return response.data
}

export async function createChannel(
  data: CreateChannelRequest,
): Promise<NotificationChannelResponse> {
  const response = await apiClient.post<NotificationChannelResponse>(
    '/notifications/channels',
    data,
  )
  return response.data
}

export async function updateChannel(
  id: number,
  data: UpdateChannelRequest,
): Promise<NotificationChannelResponse> {
  const response = await apiClient.put<NotificationChannelResponse>(
    `/notifications/channels/${id}`,
    data,
  )
  return response.data
}

export async function deleteChannel(id: number): Promise<void> {
  await apiClient.delete(`/notifications/channels/${id}`)
}

export async function testChannel(id: number): Promise<void> {
  await apiClient.post(`/notifications/channels/${id}/test`)
}

/** Sets when a channel sends its summary report. */
export async function updateSummaryReport(
  id: number,
  settings: SummaryReportSettings,
): Promise<NotificationChannelResponse> {
  const response = await apiClient.put<NotificationChannelResponse>(
    `/notifications/channels/${id}/report`,
    settings,
  )
  return response.data
}

/** The summary report a channel would send now. */
export async function previewSummaryReport(id: number): Promise<SummaryReportPreview> {
  const response = await apiClient.get<SummaryReportPreview>(
    `/notifications/channels/${id}/report/preview`,
  )
  return response.data
}

/** Sends a channel's summary report now, besides the scheduled ones. */
export async function sendSummaryReport(id: number): Promise<void> {
  await apiClient.post(`/notifications/channels/${id}/report/send`)
}

export async function listRules(): Promise<NotificationRuleResponse[]> {
  const response = await apiClient.get<NotificationRuleResponse[]>('/notifications/rules')
  return response.data
}

export async function createRule(data: CreateRuleRequest): Promise<NotificationRuleResponse> {
  const response = await apiClient.post<NotificationRuleResponse>('/notifications/rules', data)
  return response.data
}

export async function deleteRule(id: number): Promise<void> {
  await apiClient.delete(`/notifications/rules/${id}`)
}

export interface VapidKeyStatus {
  key: string
  configured: boolean
}

export async function getVapidPublicKey(): Promise<VapidKeyStatus> {
  const response = await apiClient.get<{ public_key: string; configured: boolean }>(
    '/notifications/push/vapid-key',
  )
  return { key: response.data.public_key, configured: response.data.configured }
}

export async function saveVapidKeys(publicKey: string, privateKey: string): Promise<void> {
  await apiClient.put('/notifications/push/vapid-key', {
    public_key: publicKey,
    private_key: privateKey,
  })
}

export async function subscribePush(subscription: PushSubscriptionJSON): Promise<void> {
  await apiClient.post('/notifications/push/subscribe', subscription)
}

export async function unsubscribePush(endpoint: string): Promise<void> {
  await apiClient.post('/notifications/push/unsubscribe', { endpoint })
}

export async function listPushSubscriptions(): Promise<PushSubscriptionResponse[]> {
  const response = await apiClient.get<PushSubscriptionResponse[]>(
    '/notifications/push/subscriptions',
  )
  return response.data
}

export async function listDeliveries(limit?: number): Promise<NotificationDeliveryResponse[]> {
  const params = limit ? { limit } : undefined
  const response = await apiClient.get<NotificationDeliveryResponse[]>(
    '/notifications/deliveries',
    {
      params,
    },
  )
  return response.data
}

export interface ValidateSmtpRequest {
  smtp_host: string
  smtp_port: number
  smtp_user: string
  smtp_password: string
  security: SmtpSecurity
  /** The saved channel being edited: a blank `smtp_password` tries its stored one. */
  channel_id?: number
}

export async function validateSmtp(data: ValidateSmtpRequest): Promise<void> {
  await apiClient.post('/notifications/validate-smtp', data)
}

/**
 * Renders a channel's title and body templates against the server's sample for an event, with
 * the renderer a real delivery uses.
 */
export async function previewTemplate(
  data: TemplatePreviewRequest,
): Promise<TemplatePreviewResponse> {
  const response = await apiClient.post<TemplatePreviewResponse>(
    '/notifications/template-preview',
    data,
  )
  return response.data
}
