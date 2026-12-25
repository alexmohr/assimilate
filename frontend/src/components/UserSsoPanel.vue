<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
/**
 * A user's single sign-on section, for admins: which user at the provider the
 * account belongs to. Admins link it by the provider's permanent user ID, the
 * `sub` claim - a username or email address there can change hands.
 */
import { onMounted, ref } from 'vue'
import { getUserSsoAccount, linkUserSsoAccount, unlinkUserSsoAccount } from '../api/sso'
import { useAsyncAction } from '../composables/useAsyncAction'
import BaseSpinner from './BaseSpinner.vue'
import ConfirmDeleteDialog from './ConfirmDeleteDialog.vue'
import PaneRow from './PaneRow.vue'
import SsoIdentityDetails from './SsoIdentityDetails.vue'
import type { SsoAccount } from '../types/generated'

const props = defineProps<{ userId: number }>()

const account = ref<SsoAccount | null>(null)
const { error: loadError, run: runLoad } = useAsyncAction('Failed to load single sign-on')

const subject = ref('')
const {
  loading: linking,
  error: linkError,
  run: runLink,
} = useAsyncAction('Failed to link the account')

const showUnlink = ref(false)
const {
  loading: unlinking,
  error: unlinkError,
  run: runUnlink,
} = useAsyncAction('Failed to unlink the account')

async function load(): Promise<void> {
  await runLoad(async () => {
    account.value = await getUserSsoAccount(props.userId)
  })
}

onMounted(load)

async function link(): Promise<void> {
  await runLink(async () => {
    await linkUserSsoAccount(props.userId, subject.value.trim())
    subject.value = ''
    await load()
  })
}

async function unlink(): Promise<void> {
  await runUnlink(async () => {
    await unlinkUserSsoAccount(props.userId)
    showUnlink.value = false
    await load()
  })
}
</script>

<template>
  <div class="settings-pane">
    <p class="pane-lede">
      The user at the sign-in provider this account belongs to. Linking it lets that user sign in as
      this one, with everything this account may do.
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
      <p
        v-if="!account.has_password"
        class="field-hint"
      >
        This account was created at a first sign-in and has no password. Reset its password to let
        the user sign in with one.
      </p>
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
            title="User ID at the provider"
            label-for="user-sso-subject"
            hint="The permanent ID the provider sends as the sub claim, not a username or email address."
          >
            <input
              id="user-sso-subject"
              v-model="subject"
              class="input mono"
              autocomplete="off"
              spellcheck="false"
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
            :disabled="linking || subject.trim() === ''"
          >
            {{ linking ? 'Linking...' : 'Link account' }}
          </button>
        </div>
      </form>
      <p
        v-else
        class="field-hint"
      >
        Single sign-on is off on this server. Set it up under
        <RouterLink to="/system">System</RouterLink>.
      </p>
    </template>

    <ConfirmDeleteDialog
      :show="showUnlink"
      title="Unlink this account?"
      confirm-label="Unlink"
      submitting-label="Unlinking..."
      :submitting="unlinking"
      :error="unlinkError"
      @cancel="showUnlink = false"
      @confirm="unlink"
    >
      The user is signed out everywhere and can no longer sign in through the provider.
    </ConfirmDeleteDialog>
  </div>
</template>
