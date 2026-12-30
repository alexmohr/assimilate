<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { computed, ref, onMounted, watch, type Component } from 'vue'
import { useRoute } from 'vue-router'
import {
  disableTotp as apiDisableTotp,
  listSessions,
  revokeSession,
  setupTotp as apiSetupTotp,
  verifyTotp as apiVerifyTotp,
} from '../api/auth'
import { useAuthStore } from '../stores/auth'
import { useSystemModeStore } from '../stores/systemMode'
import { useTheme, type Theme } from '../composables/useTheme'
import { useEscapeKey } from '../composables/useEscapeKey'
import { useApiTokens } from '../composables/useApiTokens'
import DocsLink from '../components/DocsLink.vue'
import ProfileSsoPanel from '../components/ProfileSsoPanel.vue'
import ToggleSwitch from '../components/ToggleSwitch.vue'
import { formatDate } from '../utils/format'
import { validatePassword } from '../utils/validation'
import { extractError } from '../utils/error'
import { Trash2, Monitor, Sun, Moon, MoonStar, Coffee, Cpu, Leaf, KeyRound } from '@lucide/vue'
import ApiTokenTable from '../components/ApiTokenTable.vue'
import TokenExpiryField from '../components/TokenExpiryField.vue'
import TokenAccessField from '../components/TokenAccessField.vue'
import BaseSpinner from '../components/BaseSpinner.vue'
import EmptyState from '../components/EmptyState.vue'
import type { SessionResponse, TotpSetupResponse } from '../types/generated'
import BaseModal from '../components/BaseModal.vue'
import SettingsRail, { type SettingsSections } from '../components/SettingsRail.vue'

type TabId = 'password' | 'tokens' | 'totp' | 'sso' | 'sessions' | 'appearance'

const authStore = useAuthStore()
const systemMode = useSystemModeStore()
const { theme, setTheme, loadFromBackend } = useTheme()

const THEME_OPTIONS: { value: Theme; label: string; icon: Component }[] = [
  { value: 'auto', label: 'Auto', icon: Monitor },
  { value: 'light', label: 'Light', icon: Sun },
  { value: 'dark', label: 'Dark', icon: Moon },
  { value: 'charcoal', label: 'Charcoal', icon: MoonStar },
  { value: 'warm', label: 'Warm', icon: Coffee },
  { value: 'borg-dark', label: 'Borg dark', icon: Cpu },
  { value: 'borg-light', label: 'Borg light', icon: Leaf },
]
const allTabs: SettingsSections<TabId> = [
  { id: 'password', label: 'Change password', docs: 'changePassword' },
  { id: 'tokens', label: 'API tokens', docs: 'apiTokens' },
  { id: 'totp', label: 'Two-factor auth', docs: 'totp' },
  { id: 'sso', label: 'Single sign-on', docs: 'profileSso' },
  { id: 'sessions', label: 'Sessions', docs: 'sessions' },
  { id: 'appearance', label: 'Appearance', docs: 'appearance' },
]

const route = useRoute()

/** The sign-in provider sends the user back here after linking their account. */
const backFromProvider = 'sso' in route.query || 'sso_error' in route.query
const activeTab = ref<TabId>(backFromProvider ? 'sso' : 'password')

const currentPassword = ref('')
const newPassword = ref('')
const confirmPassword = ref('')
const revokeApiTokens = ref(false)
const passwordError = ref('')
const passwordSuccess = ref('')
const passwordSubmitting = ref(false)

const {
  tokens,
  loading: tokensLoading,
  loadError: tokensLoadError,
  showCreateModal,
  createName,
  createScope,
  createPermissions,
  createExpiry,
  createExpiryDate,
  createReady,
  newTokenExpiresAt,
  createError,
  createSubmitting,
  newTokenPlaintext,
  tokenCopied,
  copyToClipboard,
  showDeleteModal,
  deleteTarget,
  deleteSubmitting,
  deleteError,
  fetchTokens,
  openCreate: openCreateToken,
  submitCreate: submitCreateToken,
  closeCreateModal,
  openDelete: openDeleteToken,
  confirmDelete: confirmDeleteToken,
} = useApiTokens()

// TOTP setup state
const totpSetupData = ref<TotpSetupResponse | null>(null)
const totpLoading = ref(false)
const totpError = ref('')
const totpVerifyCode = ref('')
const totpVerifying = ref(false)
const totpVerifyError = ref('')
const totpEnabled = ref(false)
const totpDisablePassword = ref('')
const totpDisableError = ref('')
const totpDisabling = ref(false)
const totpRecoveryCodes = ref<string[]>([])
const totpShowRecoveryCodes = ref(false)

// The desktop app signs in with only a password, so the server refuses TOTP
// enrollment and single sign-on there. The tab stays for an account that already has TOTP on,
// so it can still be turned off.
const offersTotp = computed(() => !systemMode.isDesktop || totpEnabled.value)
// Change password always stays, so the filtered list is never empty.
const tabs = computed(
  () =>
    allTabs.filter(
      (tab) =>
        (tab.id !== 'totp' || offersTotp.value) && (tab.id !== 'sso' || !systemMode.isDesktop),
    ) as unknown as SettingsSections<TabId>,
)

// Sessions state
const sessions = ref<SessionResponse[]>([])
const sessionsLoading = ref(true)
const revokeSessionId = ref<string | null>(null)
const revokeSubmitting = ref(false)
const revokeError = ref('')
const sessionsError = ref('')

useEscapeKey(showCreateModal, closeCreateModal)

useEscapeKey(showDeleteModal, () => {
  showDeleteModal.value = false
})

async function handlePasswordSubmit(): Promise<void> {
  passwordError.value = ''
  passwordSuccess.value = ''

  if (currentPassword.value === '') {
    passwordError.value = 'Enter your current password.'
    return
  }
  const validationError = validatePassword(newPassword.value, confirmPassword.value)
  if (validationError) {
    passwordError.value = validationError
    return
  }

  passwordSubmitting.value = true
  try {
    await authStore.changePassword({
      current_password: currentPassword.value,
      new_password: newPassword.value,
      revoke_api_tokens: revokeApiTokens.value,
    })
    passwordSuccess.value = revokeApiTokens.value
      ? 'Password changed. Your other sessions were signed out and your API tokens deleted.'
      : 'Password changed. Your other sessions were signed out.'
    if (revokeApiTokens.value) await fetchTokens()
    currentPassword.value = ''
    newPassword.value = ''
    confirmPassword.value = ''
    revokeApiTokens.value = false
  } catch (e: unknown) {
    passwordError.value = extractError(e, 'Failed to change password')
  } finally {
    passwordSubmitting.value = false
  }
}

// TOTP functions
async function setupTotp(): Promise<void> {
  totpLoading.value = true
  totpError.value = ''
  try {
    const data: TotpSetupResponse = await apiSetupTotp()
    totpSetupData.value = data
    totpRecoveryCodes.value = data.recovery_codes
  } catch (e: unknown) {
    totpError.value = extractError(e, 'Failed to set up TOTP')
  } finally {
    totpLoading.value = false
  }
}

async function verifyTotpSetup(): Promise<void> {
  totpVerifying.value = true
  totpVerifyError.value = ''
  try {
    await apiVerifyTotp(totpVerifyCode.value)
    totpSetupData.value = null
    totpVerifyCode.value = ''
    totpEnabled.value = true
    totpShowRecoveryCodes.value = true
    await authStore.fetchMe()
  } catch (e: unknown) {
    totpVerifyError.value = extractError(e, 'Invalid code')
  } finally {
    totpVerifying.value = false
  }
}

async function disableTotp(): Promise<void> {
  totpDisabling.value = true
  totpDisableError.value = ''
  try {
    await apiDisableTotp(totpDisablePassword.value)
    totpEnabled.value = false
    totpSetupData.value = null
    totpDisablePassword.value = ''
    totpShowRecoveryCodes.value = false
    await authStore.fetchMe()
  } catch (e: unknown) {
    totpDisableError.value = extractError(e, 'Failed to disable TOTP')
  } finally {
    totpDisabling.value = false
  }
}

function cancelTotpSetup(): void {
  totpSetupData.value = null
  totpVerifyCode.value = ''
  totpVerifyError.value = ''
}

// Sessions functions
async function fetchSessions(): Promise<void> {
  sessionsLoading.value = true
  sessionsError.value = ''
  try {
    sessions.value = await listSessions()
  } catch (e: unknown) {
    sessionsError.value = extractError(e, 'Failed to load sessions')
  } finally {
    sessionsLoading.value = false
  }
}

async function confirmRevokeSession(sessionId: string): Promise<void> {
  revokeSessionId.value = sessionId
  revokeError.value = ''
}

async function doRevokeSession(): Promise<void> {
  if (!revokeSessionId.value) return
  revokeSubmitting.value = true
  revokeError.value = ''
  try {
    await revokeSession(revokeSessionId.value)
    revokeSessionId.value = null
    await fetchSessions()
  } catch (e: unknown) {
    revokeError.value = extractError(e, 'Failed to revoke session')
  } finally {
    revokeSubmitting.value = false
  }
}

function cancelRevokeSession(): void {
  revokeSessionId.value = null
  revokeError.value = ''
}

watch(activeTab, (tab: TabId) => {
  if (tab === 'sessions') fetchSessions()
})

watch(offersTotp, (offered: boolean) => {
  if (!offered && activeTab.value === 'totp') activeTab.value = 'password'
})

onMounted(async () => {
  fetchTokens()
  loadFromBackend()
  void systemMode.load()
  await authStore.fetchMe()
  totpEnabled.value = authStore.user?.totp_enabled ?? false
})
</script>

<template>
  <div>
    <div class="page-header">
      <h1 class="page-title">Profile</h1>
      <DocsLink topic="profile" />
    </div>
    <p class="page-description">
      {{ authStore.user?.username }}
    </p>

    <!-- Collapsible section cards like every other settings page: a row of
         five tabs ran off the side of a phone. -->
    <SettingsRail
      v-slot="{ section: current }"
      :sections="tabs"
      :section="activeTab"
      label="Profile sections"
      @update:section="activeTab = $event"
    >
      <!-- Password Tab -->
      <template v-if="current === 'password'">
        <form
          class="password-form"
          @submit.prevent="handlePasswordSubmit"
        >
          <div class="field">
            <label
              class="field-label"
              for="profile-current-pw"
              >Current password</label
            >
            <input
              id="profile-current-pw"
              v-model="currentPassword"
              type="password"
              class="input"
              autocomplete="current-password"
              :disabled="passwordSubmitting"
            />
          </div>

          <div class="field">
            <label
              class="field-label"
              for="profile-new-pw"
              >New password</label
            >
            <input
              id="profile-new-pw"
              v-model="newPassword"
              type="password"
              class="input"
              autocomplete="new-password"
              placeholder="Minimum 8 characters"
              :disabled="passwordSubmitting"
            />
          </div>

          <div class="field">
            <label
              class="field-label"
              for="profile-confirm-pw"
              >Confirm password</label
            >
            <input
              id="profile-confirm-pw"
              v-model="confirmPassword"
              type="password"
              class="input"
              autocomplete="new-password"
              :disabled="passwordSubmitting"
            />
          </div>

          <p class="field-hint">Changing your password signs out your other sessions.</p>

          <div class="field">
            <ToggleSwitch
              v-model="revokeApiTokens"
              :disabled="passwordSubmitting"
            >
              Also delete my API tokens
            </ToggleSwitch>
          </div>

          <div
            v-if="passwordError"
            class="form-error"
          >
            {{ passwordError }}
          </div>
          <div
            v-if="passwordSuccess"
            class="form-success"
          >
            {{ passwordSuccess }}
          </div>

          <button
            type="submit"
            class="btn btn-primary"
            :disabled="passwordSubmitting"
          >
            {{ passwordSubmitting ? 'Saving...' : 'Update Password' }}
          </button>
        </form>
      </template>

      <!-- Tokens Tab -->
      <template v-if="current === 'tokens'">
        <div class="tokens-header">
          <p class="tokens-desc">
            API tokens allow external tools to authenticate without your password.
          </p>
          <button
            class="btn btn-primary btn-sm"
            @click="openCreateToken"
          >
            New token
          </button>
        </div>

        <BaseSpinner
          v-if="tokensLoading"
          size="lg"
        />

        <div
          v-else-if="tokensLoadError"
          class="error-banner"
        >
          {{ tokensLoadError }}
        </div>

        <ApiTokenTable
          v-else-if="tokens.length"
          :tokens="tokens"
          @delete="openDeleteToken"
        />

        <EmptyState
          v-else
          :icon="KeyRound"
          title="No API tokens yet"
          description="Create a token to let an external tool authenticate without your password."
          action="New token"
          @action="openCreateToken"
        />
      </template>

      <!-- Two-Factor Auth Tab -->
      <template v-if="current === 'totp' && offersTotp">
        <div v-if="totpShowRecoveryCodes">
          <div class="recovery-codes-section">
            <h3 class="totp-heading">Recovery codes</h3>
            <p class="recovery-codes-warning">
              Save these recovery codes in a secure place. They can be used to access your account
              if you lose your authenticator device. Each code can only be used once.
            </p>
            <div class="recovery-codes-list">
              <code
                v-for="(code, i) in totpRecoveryCodes"
                :key="i"
                class="recovery-code"
                >{{ code }}</code
              >
            </div>
            <button
              class="btn btn-primary"
              @click="totpShowRecoveryCodes = false"
            >
              I have saved these codes
            </button>
          </div>
        </div>

        <div v-else-if="totpSetupData">
          <div class="totp-setup-section">
            <h3 class="totp-heading">Set up two-factor authentication</h3>
            <p class="totp-setup-desc">
              Scan the QR code below with your authenticator app (e.g., Google Authenticator,
              Authy).
            </p>
            <div class="qr-container">
              <img
                :src="totpSetupData.qr_uri"
                alt="TOTP QR Code"
                class="qr-code"
              />
            </div>
            <p class="totp-secret-text">
              Or enter this key manually:
              <code class="totp-secret">{{ totpSetupData.secret }}</code>
            </p>

            <div class="field">
              <label class="field-label">Verify the code from your authenticator app</label>
              <input
                v-model="totpVerifyCode"
                type="text"
                inputmode="numeric"
                maxlength="6"
                placeholder="000000"
                class="input"
                :disabled="totpVerifying"
              />
            </div>
            <div
              v-if="totpVerifyError"
              class="form-error"
            >
              {{ totpVerifyError }}
            </div>
            <div class="totp-actions">
              <button
                class="btn btn-primary"
                :disabled="totpVerifying || totpVerifyCode.length !== 6"
                @click="verifyTotpSetup"
              >
                {{ totpVerifying ? 'Verifying...' : 'Verify & Enable' }}
              </button>
              <button
                class="btn btn-ghost"
                @click="cancelTotpSetup"
              >
                Cancel
              </button>
            </div>
          </div>
        </div>

        <div v-else>
          <div
            v-if="totpEnabled"
            class="totp-status-section"
          >
            <div class="totp-status-badge totp-enabled">Two-factor authentication is enabled</div>

            <div class="field">
              <label class="field-label">Enter your password to disable 2FA</label>
              <input
                v-model="totpDisablePassword"
                type="password"
                autocomplete="current-password"
                class="input"
                placeholder="Current password"
                :disabled="totpDisabling"
              />
            </div>
            <div
              v-if="totpDisableError"
              class="form-error"
            >
              {{ totpDisableError }}
            </div>
            <button
              class="btn btn-danger"
              :disabled="totpDisabling || !totpDisablePassword"
              @click="disableTotp"
            >
              {{ totpDisabling ? 'Disabling...' : 'Disable two-factor auth' }}
            </button>
          </div>

          <div
            v-else
            class="totp-status-section"
          >
            <div class="totp-status-badge totp-disabled">
              Two-factor authentication is not enabled
            </div>
            <p class="totp-desc">
              Two-factor authentication adds an extra layer of security by requiring a code from
              your authenticator app in addition to your password when signing in.
            </p>
            <button
              class="btn btn-primary"
              :disabled="totpLoading"
              @click="setupTotp"
            >
              {{ totpLoading ? 'Setting up...' : 'Set up two-factor auth' }}
            </button>
            <div
              v-if="totpError"
              class="form-error"
            >
              {{ totpError }}
            </div>
          </div>
        </div>
      </template>

      <ProfileSsoPanel v-if="current === 'sso'" />

      <!-- Sessions Tab -->
      <template v-if="current === 'sessions'">
        <p class="sessions-desc">
          Active sessions for your account. You can revoke any session except your current one.
        </p>

        <BaseSpinner
          v-if="sessionsLoading"
          size="lg"
        />

        <div
          v-else-if="sessionsError"
          class="form-error"
        >
          {{ sessionsError }}
        </div>

        <div
          v-else-if="sessions.length"
          class="table-wrap table-wrap--framed"
        >
          <table class="data-table">
            <thead>
              <tr>
                <th>Created</th>
                <th>Last active</th>
                <th>Expires</th>
                <th>Type</th>
                <th>Status</th>
                <th>Actions</th>
              </tr>
            </thead>
            <tbody>
              <tr
                v-for="session in sessions"
                :key="session.id"
              >
                <td class="cell-date">
                  {{ formatDate(session.created_at) }}
                </td>
                <td class="cell-date">
                  {{ formatDate(session.last_seen_at) }}
                </td>
                <td class="cell-date">
                  {{ formatDate(session.expires_at) }}
                </td>
                <td class="cell-type">
                  {{ session.remember_me ? 'Remember Me' : 'Session' }}
                </td>
                <td>
                  <span
                    v-if="session.current"
                    class="badge badge--success"
                    >Current</span
                  >
                  <span
                    v-else
                    class="badge badge--neutral"
                    >Active</span
                  >
                </td>
                <td>
                  <button
                    v-if="!session.current"
                    class="btn btn-sm btn-ghost btn-danger-text"
                    title="Revoke session"
                    @click="confirmRevokeSession(session.id)"
                  >
                    <Trash2 :size="14" />
                  </button>
                </td>
              </tr>
            </tbody>
          </table>
        </div>

        <div
          v-else
          class="state-msg"
        >
          No active sessions.
        </div>
      </template>

      <!-- Appearance Tab -->
      <template v-if="current === 'appearance'">
        <div class="setting-row">
          <div class="setting-info">
            <span class="setting-label">Theme</span>
            <span class="setting-desc">Choose your preferred theme or follow system settings</span>
          </div>
          <div class="theme-options">
            <button
              v-for="option in THEME_OPTIONS"
              :key="option.value"
              class="theme-option"
              :class="{ active: theme === option.value }"
              @click="setTheme(option.value)"
            >
              <component
                :is="option.icon"
                class="theme-icon"
                :size="16"
              />
              {{ option.label }}
            </button>
          </div>
        </div>
      </template>
    </SettingsRail>

    <!-- Create Token Modal -->
    <BaseModal
      :open="showCreateModal"
      :title="newTokenPlaintext ? 'Token created' : 'New API token'"
      docs="apiTokens"
      @close="closeCreateModal"
    >
      <template v-if="!newTokenPlaintext">
        <div class="field">
          <label class="field-label">Token name</label>
          <input
            v-model="createName"
            class="input"
            placeholder="e.g. CI pipeline"
            :disabled="createSubmitting"
            @keydown.enter.prevent="submitCreateToken"
          />
        </div>
        <TokenAccessField
          v-model="createScope"
          v-model:permissions="createPermissions"
          id-prefix="profile-token"
          :allow-monitoring="false"
        />
        <TokenExpiryField
          v-model="createExpiry"
          v-model:date="createExpiryDate"
          id-prefix="profile-token"
        />
        <div
          v-if="createError"
          class="form-error"
        >
          {{ createError }}
        </div>
      </template>
      <div
        v-else
        class="token-notice"
      >
        <p class="token-warning">Copy this token now. It will not be shown again.</p>
        <p class="field-hint">
          {{
            newTokenExpiresAt
              ? `It stops working on ${formatDate(newTokenExpiresAt)}.`
              : 'It works until it is deleted.'
          }}
        </p>
        <div class="token-box">
          <code class="token-text">{{ newTokenPlaintext }}</code>
          <button
            class="btn btn-sm btn-ghost"
            @click="copyToClipboard(newTokenPlaintext)"
          >
            {{ tokenCopied ? 'Copied' : 'Copy' }}
          </button>
        </div>
      </div>

      <template #footer>
        <button
          class="btn btn-ghost"
          @click="closeCreateModal"
        >
          {{ newTokenPlaintext ? 'Done' : 'Cancel' }}
        </button>
        <button
          v-if="!newTokenPlaintext"
          class="btn btn-primary"
          :disabled="createSubmitting || !createReady"
          @click="submitCreateToken"
        >
          {{ createSubmitting ? 'Creating...' : 'Create' }}
        </button>
      </template>
    </BaseModal>

    <!-- Delete Token Modal -->
    <BaseModal
      :open="showDeleteModal"
      title="Delete token"
      @close="showDeleteModal = false"
    >
      <p>
        Delete token <strong>{{ deleteTarget?.name }}</strong>? Any integrations using this token
        will stop working.
      </p>
      <div
        v-if="deleteError"
        class="form-error"
      >
        {{ deleteError }}
      </div>

      <template #footer>
        <button
          class="btn btn-ghost"
          @click="showDeleteModal = false"
        >
          Cancel
        </button>
        <button
          class="btn btn-danger"
          :disabled="deleteSubmitting"
          @click="confirmDeleteToken"
        >
          {{ deleteSubmitting ? 'Deleting...' : 'Delete' }}
        </button>
      </template>
    </BaseModal>

    <!-- Revoke Session Modal -->
    <BaseModal
      :open="revokeSessionId !== null"
      title="Revoke session"
      @close="cancelRevokeSession"
    >
      <p>Revoke this session? The device will be signed out immediately.</p>
      <div
        v-if="revokeError"
        class="form-error"
      >
        {{ revokeError }}
      </div>

      <template #footer>
        <button
          class="btn btn-ghost"
          @click="cancelRevokeSession"
        >
          Cancel
        </button>
        <button
          class="btn btn-danger"
          :disabled="revokeSubmitting"
          @click="doRevokeSession"
        >
          {{ revokeSubmitting ? 'Revoking...' : 'Revoke' }}
        </button>
      </template>
    </BaseModal>
  </div>
</template>

<style scoped>
.password-form {
  max-width: 480px;
}

.tokens-header {
  display: flex;
  align-items: center;
  justify-content: space-between;
  margin-bottom: var(--space-6);
}

.tokens-desc {
  color: var(--text-muted);
  font-size: var(--fs-base);
  margin: 0;
}

.loading {
  color: var(--text-muted);
  padding: var(--space-9);
  text-align: center;
}

.setting-row {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: var(--space-5) var(--space-9);
}

.setting-info {
  display: flex;
  flex-direction: column;
  gap: var(--space-2);
}

.setting-label {
  font-weight: 600;
  font-size: var(--fs-md);
}

.setting-desc {
  font-size: var(--fs-sm);
  color: var(--text-muted);
}

.theme-options {
  display: flex;
  flex-wrap: wrap;
  gap: var(--space-4);
}

.theme-option {
  display: flex;
  align-items: center;
  gap: var(--space-3);
  padding: var(--space-4) var(--space-6);
  border: 1px solid var(--border);
  border-radius: var(--radius-sm);
  background: var(--bg-input);
  color: var(--text-secondary);
  font-size: var(--fs-base);
  cursor: pointer;
  transition:
    border-color var(--duration-base),
    color var(--duration-base),
    background var(--duration-base);
}

.theme-option:hover {
  border-color: var(--text-muted);
  color: var(--text-primary);
}

.theme-option.active {
  border-color: var(--accent);
  color: var(--accent);
  background: var(--bg-hover);
}

.theme-icon {
  font-size: var(--fs-lg);
}

/* TOTP Styles */
/* The two-factor blocks sit in their section's card, so they draw none of
   their own; their buttons keep their own width at the bottom right. */

.totp-status-section > .btn,
.totp-setup-section > .btn,
.recovery-codes-section > .btn {
  align-self: flex-end;
}

.totp-status-section {
  display: flex;
  flex-direction: column;
  gap: var(--space-6);
}

/* A status pill, not a tinted box inside the card. */
.totp-status-badge {
  align-self: flex-start;
  padding: var(--space-2) var(--space-5);
  border-radius: var(--radius-pill);
  font-weight: 600;
  font-size: var(--fs-xs);
}

.totp-enabled {
  background: var(--success-subtle);
  color: var(--success);
}

.totp-disabled {
  background: var(--bg-hover);
  color: var(--text-muted);
}

.totp-desc {
  color: var(--text-muted);
  font-size: var(--fs-base);
  margin: 0;
}

.totp-setup-section {
  display: flex;
  flex-direction: column;
  gap: var(--space-6);
}

/* Heading over a block inside the two-factor tab. Named for where it is:
   `.section-title` already means the mono eyebrow on the agent overview, and
   one class name standing for two different headings is how the two drift. */
.totp-heading {
  font-size: var(--fs-lg);
  font-weight: 600;
  margin: 0;
}

.totp-setup-desc {
  color: var(--text-muted);
  font-size: var(--fs-base);
  margin: 0;
}

.qr-container {
  display: flex;
  justify-content: center;
  padding: var(--space-6);
  background: white;
  border-radius: var(--radius);
  border: 1px solid var(--border);
}

.qr-code {
  width: 200px;
  height: 200px;
  image-rendering: pixelated;
}

.totp-secret-text {
  font-size: var(--fs-sm);
  color: var(--text-muted);
  text-align: center;
}

.totp-secret {
  font-family: var(--mono);
  font-size: var(--fs-xs);
  word-break: break-all;
}

.totp-actions {
  display: flex;
  justify-content: flex-end;
  gap: var(--space-5);
}

.recovery-codes-section {
  display: flex;
  flex-direction: column;
  gap: var(--space-6);
}

.recovery-codes-warning {
  color: var(--warning);
  font-size: var(--fs-base);
  font-weight: 500;
  margin: 0;
}

.recovery-codes-list {
  display: grid;
  grid-template-columns: 1fr 1fr;
  gap: var(--space-4);
  padding: var(--space-6);
  background: var(--bg-input);
  border: 1px solid var(--border);
  border-radius: var(--radius-sm);
}

.recovery-code {
  font-family: var(--mono);
  font-size: var(--fs-sm);
  color: var(--text-primary);
  padding: var(--space-2) var(--space-4);
  background: var(--bg-card);
  border-radius: var(--radius-sm);
}

/* Sessions Styles */
.sessions-desc {
  color: var(--text-muted);
  font-size: var(--fs-base);
  margin-bottom: var(--space-6);
}

.cell-type {
  font-size: var(--fs-sm);
  color: var(--text-muted);
}
</style>
