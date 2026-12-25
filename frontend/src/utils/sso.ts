// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import type { SsoError } from '../types/generated'

const MESSAGES: Record<SsoError, string> = {
  denied: 'The sign-in was cancelled or refused at the provider.',
  expired:
    'This sign-in is no longer valid. It may have taken too long or started in another browser. Try again.',
  provider_unavailable:
    'The sign-in provider cannot be reached or gave an unusable answer. Try again later.',
  invalid_response: 'The answer of the sign-in provider failed a security check.',
  not_linked:
    'No account is linked to you at the sign-in provider. Sign in with your password and link it on your profile, or ask an admin.',
  username_unavailable:
    'No account could be created for you, because your username is missing or already taken. Ask an admin to link your account.',
  already_linked: 'You are linked to another account already.',
  internal: 'Something went wrong on the server. Its log says more.',
}

function isSsoError(value: unknown): value is SsoError {
  return typeof value === 'string' && Object.hasOwn(MESSAGES, value)
}

/** What to tell the user about the `sso_error` the server sent them back with, if any. */
export function ssoErrorMessage(code: unknown): string {
  return isSsoError(code) ? MESSAGES[code] : ''
}
