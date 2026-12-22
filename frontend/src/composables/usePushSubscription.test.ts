// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { AxiosError, AxiosHeaders, type AxiosResponse } from 'axios'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { stubPushBrowser, unstubPushBrowser } from '../test-utils/notificationFixtures'

vi.mock('../api/notifications', () => ({
  getVapidPublicKey: vi.fn(),
  subscribePush: vi.fn(),
}))

import { getVapidPublicKey, subscribePush } from '../api/notifications'
import { usePushSubscription } from './usePushSubscription'

const OLD = { endpoint: 'https://push.example.com/old' }
const NEW = { endpoint: 'https://push.example.com/new' }
const NEWER = { endpoint: 'https://push.example.com/newer' }

const mockSubscribePush = vi.mocked(subscribePush)

/** The server's answer for a subscription that is not registered. */
function refusal(status: number): AxiosError {
  const config = { headers: new AxiosHeaders() }
  const response: AxiosResponse = { status, statusText: '', data: {}, headers: {}, config }
  return new AxiosError(`refused with ${status}`, undefined, config, undefined, response)
}

function registered(): unknown[] {
  return mockSubscribePush.mock.calls.map(([subscription]) => subscription)
}

describe('usePushSubscription', () => {
  let browser: ReturnType<typeof stubPushBrowser>

  beforeEach(() => {
    vi.clearAllMocks()
    vi.mocked(getVapidPublicKey).mockResolvedValue({ key: 'AQID-_8', configured: true })
    mockSubscribePush.mockReset().mockResolvedValue(undefined)
    browser = stubPushBrowser('granted', [])
  })

  afterEach(() => {
    unstubPushBrowser()
  })

  describe('restoring on load', () => {
    it("holds the browser's subscription once the server has taken it", async () => {
      const push = usePushSubscription()
      await push.restorePushSubscription()

      expect(registered()).toEqual([OLD])
      expect(push.subscription.value?.toJSON()).toEqual(OLD)
    })

    it("neither shows nor replaces another user's subscription", async () => {
      mockSubscribePush.mockRejectedValue(refusal(409))
      const push = usePushSubscription()
      await push.restorePushSubscription()

      expect(push.subscription.value).toBeNull()
      expect(registered()).toEqual([OLD])
      expect(browser.existing.unsubscribe).not.toHaveBeenCalled()
      expect(browser.pushManager.subscribe).not.toHaveBeenCalled()
    })

    it('passes on any other failure and shows no subscription', async () => {
      mockSubscribePush.mockRejectedValue(refusal(500))
      const push = usePushSubscription()

      await expect(push.restorePushSubscription()).rejects.toThrow('refused with 500')
      expect(push.subscription.value).toBeNull()
    })
  })

  describe('subscribing', () => {
    it('replaces the subscription once more when another user holds it', async () => {
      const unsubscribeFirst = vi.fn().mockResolvedValue(true)
      const first = { toJSON: (): unknown => NEW, unsubscribe: unsubscribeFirst }
      const second = { toJSON: (): unknown => NEWER }
      browser.pushManager.getSubscription
        .mockResolvedValueOnce(browser.existing)
        .mockResolvedValueOnce(first)
      browser.pushManager.subscribe.mockResolvedValueOnce(first).mockResolvedValueOnce(second)
      mockSubscribePush.mockRejectedValueOnce(refusal(409))
      const push = usePushSubscription()
      await push.ensurePushSubscription()

      expect(registered()).toEqual([NEW, NEWER])
      expect(unsubscribeFirst).toHaveBeenCalledOnce()
      expect(push.subscription.value?.toJSON()).toEqual(NEWER)
    })

    it('gives up after the second conflict', async () => {
      const push = usePushSubscription()
      await push.restorePushSubscription()
      mockSubscribePush.mockClear().mockRejectedValue(refusal(409))

      await expect(push.ensurePushSubscription()).rejects.toThrow('refused with 409')
      expect(mockSubscribePush).toHaveBeenCalledTimes(2)
      expect(browser.pushManager.subscribe).toHaveBeenCalledTimes(2)
      expect(push.subscription.value).toBeNull()
    })

    it('does not try again after any other failure', async () => {
      mockSubscribePush.mockRejectedValue(refusal(500))
      const push = usePushSubscription()

      await expect(push.ensurePushSubscription()).rejects.toThrow('refused with 500')
      expect(mockSubscribePush).toHaveBeenCalledOnce()
      expect(push.subscription.value).toBeNull()
    })
  })
})
