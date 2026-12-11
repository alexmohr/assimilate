<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { computed, ref } from 'vue'
import { scanSshHostKey } from '../api/sshHostKeys'
import { confirmHostKey } from '../composables/useHostKeyConfirm'
import { useToast } from '../composables/useToast'
import { extractError } from '../utils/error'
import { hostKeyStanding } from '../utils/hostKeyRefusal'

/**
 * Pins the SSH host key of a host before the server first needs it: a host
 * only reached in the background, such as one the server shuts down after a
 * backup, has no request that could ask for the key. The scan opens the
 * same confirmation as a refused request does.
 */
const { success: toastSuccess } = useToast()

const sshHost = ref('')
const sshPort = ref(22)
const scanning = ref(false)
const error = ref<string | null>(null)

const ready = computed(() => sshHost.value.trim() !== '' && sshPort.value > 0)

async function scan(): Promise<void> {
  scanning.value = true
  error.value = null
  try {
    const found = await scanSshHostKey(sshHost.value.trim(), sshPort.value)
    if (hostKeyStanding(found) === 'pinned') {
      toastSuccess(`${found.ssh_host}:${found.ssh_port} presents the key already pinned for it`)
      return
    }
    if (await confirmHostKey(found)) {
      toastSuccess(`SSH host key of ${found.ssh_host}:${found.ssh_port} pinned`)
    }
  } catch (e: unknown) {
    error.value = extractError(e)
  } finally {
    scanning.value = false
  }
}
</script>

<template>
  <form
    data-testid="ssh-host-key-scan"
    @submit.prevent="scan"
  >
    <div class="field-row">
      <div class="field">
        <label
          class="field-label"
          for="host-key-host"
          >Host</label
        >
        <input
          id="host-key-host"
          v-model="sshHost"
          class="input mono"
          placeholder="nas.example.com"
        />
      </div>
      <div class="field field-narrow">
        <label
          class="field-label"
          for="host-key-port"
          >SSH port</label
        >
        <input
          id="host-key-port"
          v-model.number="sshPort"
          class="input"
          type="number"
          min="1"
          max="65535"
        />
      </div>
    </div>
    <div
      v-if="error"
      class="form-error"
    >
      {{ error }}
    </div>
    <button
      class="btn btn-sm btn-ghost"
      type="submit"
      :disabled="scanning || !ready"
    >
      {{ scanning ? 'Scanning...' : 'Scan key' }}
    </button>
  </form>
</template>
