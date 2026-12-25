<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { computed, onMounted, ref, watch } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { useAuthStore } from '../stores/auth'
import { getSsoLoginOptions, startSsoLogin } from '../api/sso'
import { useAsyncAction } from '../composables/useAsyncAction'
import { ssoErrorMessage } from '../utils/sso'
import type { SsoLoginOptions } from '../types/generated'

const authStore = useAuthStore()
const route = useRoute()
const router = useRouter()

const username = ref('')
const password = ref('')
const rememberMe = ref(false)
const totpCode = ref('')
const useRecoveryCode = ref(false)
const { loading: submitting, error, run } = useAsyncAction('Login failed')

/** Where to go after signing in: the page that asked for it. */
const next = computed(() =>
  typeof route.query.next === 'string' && route.query.next.startsWith('/') ? route.query.next : '/',
)

const sso = ref<SsoLoginOptions | null>(null)
const { loading: ssoStarting, error: ssoError, run: runSso } = useAsyncAction('Sign-in failed')
/** Why the server sent the browser back here from the provider. */
const ssoReturnError = computed(() => ssoErrorMessage(route.query.sso_error))

onMounted(async () => {
  try {
    sso.value = await getSsoLoginOptions()
  } catch {
    // The password form works without it.
  }
})

async function signInWithSso(): Promise<void> {
  await runSso(async () => {
    window.location.assign(await startSsoLogin(next.value))
  })
}

watch(
  () => authStore.user,
  (newUser) => {
    if (newUser) {
      if (newUser.must_change_password) {
        router.push({ path: '/change-password', query: { next: next.value } })
      } else {
        router.push(next.value)
      }
    }
  },
)

async function handleSubmit(): Promise<void> {
  if (authStore.totpRequired) {
    await run(async () => {
      await authStore.verifyTotp(totpCode.value, useRecoveryCode.value)
    })
    return
  }

  await run(async () => {
    // If TOTP is required, authStore.user stays unset and we don't redirect -
    // stay to show the TOTP input. Otherwise the watch() above handles the
    // redirect once authStore.user becomes truthy.
    await authStore.login(username.value, password.value, rememberMe.value)
  })
}

function handleBackToLogin(): void {
  authStore.resetTotpState()
  totpCode.value = ''
  useRecoveryCode.value = false
}

function toggleRecoveryCode(): void {
  useRecoveryCode.value = !useRecoveryCode.value
  totpCode.value = ''
}
</script>

<template>
  <div class="login-page">
    <div class="login-card">
      <div class="login-header">
        <img
          class="login-icon"
          src="/icon.png"
          alt="Assimilate"
          width="128"
          height="128"
        />
        <h1 class="login-title">Assimilate</h1>
      </div>

      <div
        v-if="!authStore.totpRequired && (sso?.button_label || ssoReturnError)"
        class="login-form login-sso"
      >
        <div
          v-if="ssoError || ssoReturnError"
          class="form-error"
          role="alert"
        >
          {{ ssoError || ssoReturnError }}
        </div>
        <button
          v-if="sso?.button_label"
          type="button"
          class="login-btn"
          data-testid="sso-login"
          :disabled="ssoStarting"
          @click="signInWithSso"
        >
          {{ ssoStarting ? 'Opening the provider...' : sso.button_label }}
        </button>
        <p
          v-if="sso?.button_label"
          class="login-sso-hint"
        >
          {{
            sso.required
              ? 'Only the emergency account can sign in with a password.'
              : 'Or sign in with your password'
          }}
        </p>
      </div>

      <form
        v-if="!authStore.totpRequired"
        class="login-form"
        @submit.prevent="handleSubmit"
      >
        <div class="field">
          <label for="username">Username</label>
          <input
            id="username"
            v-model="username"
            class="input"
            type="text"
            autocomplete="username"
            required
            :disabled="submitting"
          />
        </div>

        <div class="field">
          <label for="password">Password</label>
          <input
            id="password"
            v-model="password"
            class="input"
            type="password"
            autocomplete="current-password"
            required
            :disabled="submitting"
          />
        </div>

        <div class="remember-me">
          <input
            id="remember-me"
            v-model="rememberMe"
            class="input"
            type="checkbox"
            :disabled="submitting"
          />
          <label for="remember-me">Remember me</label>
        </div>

        <div
          v-if="error"
          class="form-error"
        >
          {{ error }}
        </div>

        <button
          type="submit"
          class="login-btn"
          :disabled="submitting"
        >
          <span v-if="submitting">Signing in...</span>
          <span v-else>Sign in</span>
        </button>
      </form>

      <form
        v-else
        class="login-form"
        @submit.prevent="handleSubmit"
      >
        <div class="totp-info">
          <p class="totp-info-text">Two-factor authentication is required for this account.</p>
          <p
            v-if="!useRecoveryCode"
            class="totp-info-subtext"
          >
            Enter the code from your authenticator app.
          </p>
          <p
            v-else
            class="totp-info-subtext"
          >
            Enter one of your saved recovery codes.
          </p>
        </div>

        <div
          v-if="!useRecoveryCode"
          class="field"
        >
          <label for="totp-code">Authenticator code</label>
          <input
            id="totp-code"
            v-model="totpCode"
            class="input"
            type="text"
            inputmode="numeric"
            autocomplete="one-time-code"
            placeholder="000000"
            required
            maxlength="6"
            :disabled="submitting"
          />
        </div>
        <div
          v-else
          class="field"
        >
          <label for="totp-recovery-code">Recovery code</label>
          <input
            id="totp-recovery-code"
            v-model="totpCode"
            class="input"
            type="text"
            autocomplete="off"
            placeholder="xxxxxxxx-xxxxxxxx"
            required
            :disabled="submitting"
          />
        </div>

        <div
          v-if="error"
          class="form-error"
        >
          {{ error }}
        </div>

        <button
          type="submit"
          class="login-btn"
          :disabled="submitting"
        >
          <span v-if="submitting">Verifying...</span>
          <span v-else>Verify</span>
        </button>

        <button
          type="button"
          class="login-btn login-btn-ghost"
          :disabled="submitting"
          @click="toggleRecoveryCode"
        >
          <span v-if="useRecoveryCode">Use authenticator app instead</span>
          <span v-else>Use a recovery code instead</span>
        </button>

        <button
          type="button"
          class="login-btn login-btn-ghost"
          :disabled="submitting"
          @click="handleBackToLogin"
        >
          Back to login
        </button>
      </form>
    </div>
  </div>
</template>

<style>
@import url('../assets/auth.css');
</style>

<style scoped>
.login-icon {
  border-radius: var(--radius-sm);
}

.login-sso {
  margin-bottom: var(--space-7);
}

.login-sso-hint {
  margin: 0;
  color: var(--text-muted);
  font-size: var(--fs-sm);
}

.remember-me {
  display: flex;
  align-items: center;
  gap: var(--space-4);
}

.remember-me input[type='checkbox'] {
  width: 1rem;
  height: 1rem;
  accent-color: var(--accent);
  cursor: pointer;
}

.remember-me label {
  font-size: var(--fs-sm);
  color: var(--text-secondary);
  cursor: pointer;
  user-select: none;
}

.login-btn-ghost {
  background: transparent;
  color: var(--text-secondary);
  border: 1px solid var(--border);
}

.login-btn-ghost:hover:not(:disabled) {
  background: var(--bg-hover);
}

.totp-info {
  text-align: center;
  margin-bottom: var(--space-4);
}

.totp-info-text {
  font-size: var(--fs-md);
  font-weight: 600;
  color: var(--text-primary);
  margin: 0 0 var(--space-2);
}

.totp-info-subtext {
  font-size: var(--fs-sm);
  color: var(--text-muted);
  margin: 0;
}
</style>
