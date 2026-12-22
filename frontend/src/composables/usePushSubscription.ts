// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import axios from 'axios'
import { ref, type Ref } from 'vue'
import { getVapidPublicKey, subscribePush } from '../api/notifications'

/**
 * This browser's web push subscription. Creating a web push channel and
 * sending one a test both need it, so the Notifications page and a channel's
 * own page share this rather than each carrying a copy.
 */
export interface PushSubscriptionState {
  /** Whether this browser can receive web push at all. */
  isPushSupported: () => boolean
  /**
   * The subscription this browser holds for the signed-in user, once the
   * server has confirmed it. Null while it belongs to someone else.
   */
  subscription: Ref<PushSubscription | null>
  /**
   * Registers the subscription this browser already holds, if any, with the
   * server. One that belongs to another user of this browser is left alone:
   * opening a page must not cost them their notifications.
   */
  restorePushSubscription: () => Promise<void>
  /**
   * Asks for notification permission if needed and (re)subscribes this
   * browser with the server's VAPID key. Throws with a message for the user
   * when it cannot.
   */
  ensurePushSubscription: () => Promise<void>
}

const HTTP_CONFLICT = 409

/** Whether the server refused a subscription because another user holds it. */
function isHeldByAnotherUser(e: unknown): boolean {
  return axios.isAxiosError(e) && e.response?.status === HTTP_CONFLICT
}

/** Drops the subscription this browser holds, if any, and creates a new one. */
async function replaceSubscription(
  registration: ServiceWorkerRegistration,
  vapidKey: string,
): Promise<PushSubscription> {
  const existing = await registration.pushManager.getSubscription()
  if (existing) {
    await existing.unsubscribe()
  }
  return registration.pushManager.subscribe({
    userVisibleOnly: true,
    applicationServerKey: urlBase64ToUint8Array(vapidKey),
  })
}

function urlBase64ToUint8Array(base64String: string): Uint8Array<ArrayBuffer> {
  const padding = '='.repeat((4 - (base64String.length % 4)) % 4)
  const base64 = (base64String + padding).replace(/-/g, '+').replace(/_/g, '/')
  const rawData = window.atob(base64)
  const outputArray = new Uint8Array(rawData.length)
  for (let i = 0; i < rawData.length; ++i) {
    outputArray[i] = rawData.charCodeAt(i)
  }
  return outputArray
}

export function usePushSubscription(): PushSubscriptionState {
  const subscription = ref<PushSubscription | null>(null)

  function isPushSupported(): boolean {
    return 'serviceWorker' in navigator && 'PushManager' in window
  }

  async function restorePushSubscription(): Promise<void> {
    subscription.value = null
    const vapidStatus = await getVapidPublicKey()
    if (!isPushSupported() || !vapidStatus.configured) return

    const registration = await navigator.serviceWorker.ready
    const existing = await registration.pushManager.getSubscription()
    if (!existing) return
    try {
      await subscribePush(existing.toJSON())
    } catch (e: unknown) {
      if (isHeldByAnotherUser(e)) return
      throw e
    }
    subscription.value = existing
  }

  async function ensurePushSubscription(): Promise<void> {
    if (!isPushSupported()) {
      throw new Error('Push notifications are not supported in this browser')
    }

    if (Notification.permission === 'denied') {
      throw new Error('Notification permission was denied. Please enable it in browser settings.')
    }

    if (Notification.permission !== 'granted') {
      let result = await Notification.requestPermission()
      if (result === 'default') {
        result = await Notification.requestPermission()
      }
      if (result !== 'granted') {
        throw new Error('Notification permission is required for web push')
      }
    }

    const vapidStatus = await getVapidPublicKey()
    if (!vapidStatus.configured) {
      throw new Error('VAPID keys not configured on the server')
    }

    const registration = await navigator.serviceWorker.ready
    subscription.value = null

    let created = await replaceSubscription(registration, vapidStatus.key)
    try {
      await subscribePush(created.toJSON())
    } catch (e: unknown) {
      if (!isHeldByAnotherUser(e)) throw e
      // The browser kept the other user's subscription: replace it once more.
      created = await replaceSubscription(registration, vapidStatus.key)
      await subscribePush(created.toJSON())
    }
    subscription.value = created
  }

  return { isPushSupported, subscription, restorePushSubscription, ensurePushSubscription }
}
