<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { pinSshHostKey } from '../api/sshHostKeys'
import { useHostKeyConfirm } from '../composables/useHostKeyConfirm'
import { extractError } from '../utils/error'
import { hostKeyStanding } from '../utils/hostKeyRefusal'
import BaseModal from './BaseModal.vue'

/**
 * Shows the SSH host key a host presents, for an admin to compare with the
 * one the host itself reports before the server trusts it. Opened by any
 * request the server refused because the host has no pinned key or presents
 * another one (see `api/client.ts`), by scanning a host on the System page,
 * and by scanning the host of a tunnel, which pins the key itself. Mounted
 * once, in `App.vue`.
 */
const { pending, target, settle } = useHostKeyConfirm()

const pinning = ref(false)
const error = ref<string | null>(null)

watch(pending, () => {
  error.value = null
})

const changed = computed(
  () => pending.value !== null && hostKeyStanding(pending.value) === 'changed',
)
const keyType = computed(() => pending.value?.host_key.split(' ')[0] ?? '')
const address = computed(() =>
  pending.value ? `${pending.value.ssh_host}:${pending.value.ssh_port}` : '',
)

async function pin(): Promise<void> {
  const scan = pending.value
  if (scan === null) return
  pinning.value = true
  error.value = null
  try {
    await (target.value?.pin ?? pinSshHostKey)({ ...scan })
    settle(true)
  } catch (e: unknown) {
    error.value = extractError(e)
  } finally {
    pinning.value = false
  }
}
</script>

<template>
  <BaseModal
    :open="pending !== null"
    :title="changed ? 'SSH host key changed' : 'Confirm SSH host key'"
    :docs="changed ? 'hostKeyChanged' : 'hostKeyConfirm'"
    @close="settle(false)"
  >
    <template v-if="pending">
      <p
        v-if="changed"
        class="state-msg state-msg--inline state-warning"
        data-testid="host-key-changed"
      >
        <code>{{ address }}</code> now presents a different key than the one pinned for it. A
        reinstalled host does this, and so does someone intercepting the connection. Pin the new key
        only if you know why it changed.
      </p>
      <p v-else>
        The server has no pinned SSH host key for <code>{{ address }}</code>{{
          target?.unpinnedNote ?? ', so it will not log in there or send it a password.'
        }}
        Compare this fingerprint with the one the host shows, for example with
        <code>ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub</code>, before you pin it.
      </p>
      <dl class="info-grid">
        <dt>Host</dt>
        <dd class="mono">{{ address }}</dd>
        <dt>Key type</dt>
        <dd class="mono">{{ keyType }}</dd>
        <dt>Fingerprint</dt>
        <dd
          class="mono"
          data-testid="host-key-fingerprint"
        >
          {{ pending.fingerprint }}
        </dd>
        <template v-if="changed">
          <dt>Pinned</dt>
          <dd class="mono">{{ pending.pinned_fingerprint }}</dd>
        </template>
      </dl>
      <div
        v-if="error"
        class="form-error"
      >
        {{ error }}
      </div>
    </template>
    <template #footer>
      <button
        class="btn btn-ghost"
        type="button"
        @click="settle(false)"
      >
        Cancel
      </button>
      <button
        class="btn"
        :class="changed ? 'btn-danger' : 'btn-primary'"
        type="button"
        :disabled="pinning"
        @click="pin"
      >
        {{ pinning ? 'Pinning...' : 'Pin key' }}
      </button>
    </template>
  </BaseModal>
</template>
