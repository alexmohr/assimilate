// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import axios, { isCancel } from 'axios'
import type { AxiosRequestConfig } from 'axios'
import { confirmHostKey } from '../composables/useHostKeyConfirm'
import { hostKeyRefusalOf } from '../utils/hostKeyRefusal'

/** Extra attempts for a GET that failed before any response arrived. */
const MAX_TRANSPORT_RETRIES = 2
const TRANSPORT_RETRY_DELAY_MS = 300

export const apiClient = axios.create({
  baseURL: '/api',
  headers: { 'Content-Type': 'application/json' },
  // The server sets no XSRF cookie, so there is nothing to echo back. Looking
  // one up anyway is not free: where the browser has the Cookie Store API,
  // axios reads the cookie asynchronously and only then sends the request,
  // delaying every write by a round trip to the browser's cookie store.
  withXSRFToken: false,
})

type MethodKind = 'get' | 'other'

function methodKind(method: string | undefined): MethodKind {
  return method?.toLowerCase() === 'get' ? 'get' : 'other'
}

/**
 * A request that dies without any HTTP response (reset keep-alive connection,
 * proxy dropping an idle socket) is retried when it is a GET: reads are
 * idempotent, and a stale pooled connection typically works on the next try.
 * Writes are never replayed, and a request the caller aborted on purpose is
 * not a transport failure, so it is never retried.
 */
function shouldRetryTransport(
  config: AxiosRequestConfig | undefined,
  hasResponse: boolean,
  cancelled: boolean,
  attempts: number,
): boolean {
  if (hasResponse || cancelled || !config) return false
  if (methodKind(config.method) !== 'get') return false
  return attempts < MAX_TRANSPORT_RETRIES
}

/** A request already sent again after its host's SSH key was pinned. */
interface HostKeyRetryConfig extends AxiosRequestConfig {
  hostKeyPinned?: boolean
}

/**
 * A request the server refused because the SSH host it was to log in to has
 * no pinned key, or presents another one, waits for an admin to confirm the
 * key in `HostKeyConfirmDialog`, and is sent once more when it was pinned.
 * The server refuses before it sends anything to the host, so the request
 * did nothing the first time. Declined, the original error stands.
 */
async function retryAfterHostKeyPinned(error: unknown): Promise<unknown> {
  const refusal = hostKeyRefusalOf(error)
  if (refusal === null) return Promise.reject(error)
  const config = (error as { config?: HostKeyRetryConfig }).config
  if (config === undefined || config.hostKeyPinned) return Promise.reject(error)
  if (!(await confirmHostKey(refusal))) return Promise.reject(error)
  const retry: HostKeyRetryConfig = { ...config, hostKeyPinned: true }
  return apiClient.request(retry)
}

/**
 * The retries run inside this one interceptor call, through plain `axios`
 * (which has no interceptors), not `apiClient.request`: re-entering the chain
 * would run the later interceptors (backend-status tracking) once per attempt,
 * so a single failed read would count as up to three.
 */
apiClient.interceptors.response.use(
  (response) => response,
  async (error) => {
    let last = error
    let attempts = 0
    while (
      shouldRetryTransport(last.config, last.response !== undefined, isCancel(last), attempts)
    ) {
      attempts++
      await new Promise<void>((resolve) => setTimeout(resolve, TRANSPORT_RETRY_DELAY_MS))
      try {
        return await axios.request(last.config)
      } catch (e: unknown) {
        last = e
      }
    }
    if (last.response?.status === 401 && !last.config?.url?.includes('/auth/')) {
      window.location.assign('/login')
    }
    return retryAfterHostKeyPinned(last)
  },
)
