<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
/**
 * The profile's single sign-on section: links the signed-in user's account to
 * the user they are at the provider, or unlinks it. Linking asks for the
 * password, and goes through the provider and back to the profile page.
 */
import { computed, onMounted, ref } from 'vue'
import { useRoute } from 'vue-router'
import { getSsoAccount, startSsoLink, unlinkSsoAccount } from '../api/sso'
import { useAsyncAction } from '../composables/useAsyncAction'
import { ssoErrorMessage } from '../utils/sso'
import BaseSpinner from './BaseSpinner.vue'
import ConfirmDeleteDialog from './ConfirmDeleteDialog.vue'
import PaneRow from './PaneRow.vue'
import SsoIdentityDetails from './SsoIdentityDetails.vue'
import type { SsoAccount } from '../types/generated'

const route = useRoute()

const account = ref<SsoAccount | null>(null)
const { error: loadError, run: runLoad } = useAsyncAction('Failed to load single sign-on')

const password = ref('')
const {
  loading: linking,
  error: linkError,
  run: runLink,
} = useAsyncAction('Failed to start linking')

const showUnlink = ref(false)
const {
  loading: unlinking,
  error: unlinkError,
  run: runUnlink,
} = useAsyncAction('Failed to unlink the account')

/** What came of the last trip to the provider, until something else happens here. */
const justLinked = computed(() => 'sso' in route.query && account.value?.identity != null)
const returnError = computed(() => ssoErrorMessage(route.query.sso_error))

async function load(): Promise<void> {
  await runLoad(async () => {
    account.value = await getSsoAccount()
  })
}

onMounted(load)

async function link(): Promise<void> {
  await runLink(async () => {
    window.location.assign(await startSsoLink(password.value))
  })
}

async function unlink(): Promise<void> {
  await runUnlink(async () => {
    await unlinkSsoAccount()
    showUnlink.value = false
    await load()
  })
}
</script>

<template>
  <div class="settings-pane">
    <p class="pane-lede">
      Link your account to sign in through your organisation's sign-in provider instead of with your
      password.
    </p>
    <div
      v-if="loadError"
      class="error-banner"
    >
      {{ loadError }}
    </div>
    <BaseSpinner
      v-else-if="account === null"
      size="lg"
    />
    <template v-else>
      <div
        v-if="justLinked"
        class="form-success"
      >
        Your account is linked. You can sign in through the provider now.
      </div>
      <div
        v-else-if="returnError"
        class="form-error"
        data-testid="sso-return-error"
      >
        {{ returnError }}
      </div>

      <template v-if="account.identity">
        <SsoIdentityDetails :identity="account.identity" />
        <div class="info-actions">
          <button
            class="btn btn-ghost btn-danger-text"
            type="button"
            @click="showUnlink = true"
          >
            Unlink account
          </button>
        </div>
      </template>

      <form
        v-else-if="account.enabled"
        class="form-stack"
        @submit.prevent="link"
      >
        <div class="pane-rows">
          <PaneRow
            title="Current password"
            label-for="sso-link-password"
          >
            <input
              id="sso-link-password"
              v-model="password"
              class="input"
              type="password"
              autocomplete="current-password"
              required
            />
          </PaneRow>
        </div>
        <div
          v-if="linkError"
          class="form-error"
        >
          {{ linkError }}
        </div>
        <div class="info-actions">
          <button
            class="btn btn-primary"
            type="submit"
            :disabled="linking || password === ''"
          >
            {{ linking ? 'Opening the provider...' : 'Link account' }}
          </button>
        </div>
      </form>

      <p
        v-else
        class="field-hint"
      >
        Single sign-on is off on this server.
      </p>
    </template>

    <ConfirmDeleteDialog
      :show="showUnlink"
      title="Unlink your account?"
      confirm-label="Unlink"
      submitting-label="Unlinking..."
      :submitting="unlinking"
      :error="unlinkError"
      @cancel="showUnlink = false"
      @confirm="unlink"
    >
      You can no longer sign in through the provider, only with your password.
    </ConfirmDeleteDialog>
  </div>
</template>
