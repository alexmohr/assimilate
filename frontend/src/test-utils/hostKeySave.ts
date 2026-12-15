// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { expect, type vi } from 'vitest'
import { flushPromises, type VueWrapper } from '@vue/test-utils'
import { AxiosError, type AxiosResponse } from 'axios'
import type { ComponentPublicInstance } from 'vue'
import { clickSectionButton, startEditingSection } from './index'

/**
 * The 409 a save is refused with when the SSH host its settings log in to has
 * no pinned key, as the API client passes it on once the admin cancelled
 * `HostKeyConfirmDialog` instead of pinning the key.
 */
export function hostKeyRefusal(message: string): AxiosError {
  return new AxiosError(
    'Request failed with status code 409',
    AxiosError.ERR_BAD_REQUEST,
    undefined,
    undefined,
    {
      status: 409,
      statusText: 'Conflict',
      data: {
        error: message,
        host_key: {
          ssh_host: 'web-01.lan',
          ssh_port: 22,
          host_key: 'ssh-ed25519 AAAA',
          fingerprint: 'SHA256:now',
          pinned_fingerprint: null,
        },
      },
      headers: {},
      config: {},
    } as AxiosResponse,
  )
}

/** The section's Save button. */
function saveButton(wrapper: VueWrapper<ComponentPublicInstance>) {
  const button = wrapper.findAll('button').find((b) => /^Sav/.test(b.text().trim()))
  if (!button) throw new Error('no Save button on the card')
  return button
}

/**
 * Saves the power section in `wrapper` twice while `put` waits, as the API
 * client does while the admin is asked to confirm the host key: the form
 * shows it is saving meanwhile. Cancelled, the save is not applied and the
 * server's refusal is shown with the form still open; pinned, the retried
 * request's answer is saved.
 */
export async function expectSaveWaitsForHostKey(
  wrapper: VueWrapper<ComponentPublicInstance>,
  put: ReturnType<typeof vi.fn>,
  saved: unknown,
  survivingFieldSelector: string,
): Promise<void> {
  const answers: Array<{ resolve: (v: unknown) => void; reject: (e: unknown) => void }> = []
  put.mockImplementation(
    () =>
      new Promise((resolve, reject) => {
        answers.push({ resolve, reject })
      }),
  )
  const refusal = 'the SSH host key of web-01.lan:22 is not pinned yet'

  await startEditingSection(wrapper)
  await clickSectionButton(wrapper, 'Save')
  expect(saveButton(wrapper).text()).toBe('Saving...')
  expect(saveButton(wrapper).attributes('disabled')).toBeDefined()
  answers[0]!.reject(hostKeyRefusal(refusal))
  await flushPromises()
  expect(wrapper.find('.form-error').text()).toContain(refusal)
  expect(wrapper.find(survivingFieldSelector).exists()).toBe(true)
  expect(wrapper.emitted('saved')).toBeUndefined()

  await clickSectionButton(wrapper, 'Save')
  expect(saveButton(wrapper).text()).toBe('Saving...')
  answers[1]!.resolve({ data: saved })
  await flushPromises()
  expect(wrapper.emitted('saved')).toEqual([[saved]])
  expect(wrapper.find(survivingFieldSelector).exists()).toBe(false)
}
