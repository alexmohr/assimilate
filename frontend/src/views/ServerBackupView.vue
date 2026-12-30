<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { computed, onMounted, ref } from 'vue'
import { AlertTriangle, Check } from '@lucide/vue'
import { cancelServerBackup, getServerBackup, runServerBackup } from '../api/serverBackup'
import { extractError } from '../utils/error'
import { formatDate } from '../utils/format'
import { useToast } from '../composables/useToast'
import { useWebSocket } from '../composables/useWebSocket'
import DocsLink from '../components/DocsLink.vue'
import BaseSpinner from '../components/BaseSpinner.vue'
import RecoveryKitDialog from '../components/RecoveryKitDialog.vue'
import ServerBackupRuns from '../components/ServerBackupRuns.vue'
import ServerBackupSettings from '../components/ServerBackupSettings.vue'
import type { ServerBackupResponse } from '../types/generated'

/**
 * The server's backup of itself: its database, SSH keys and settings go into
 * repositories it already manages, and the recovery kit that opens them goes
 * to the admin.
 */
const { success: toastSuccess, error: toastError } = useToast()

const status = ref<ServerBackupResponse | null>(null)
const loadError = ref('')
const requesting = ref(false)
const kitOpen = ref(false)

const configured = computed<boolean>(
  () => status.value?.repos.some((repo) => repo.selected) ?? false,
)

async function load(): Promise<void> {
  try {
    status.value = await getServerBackup()
    loadError.value = ''
  } catch (e: unknown) {
    loadError.value = extractError(e, 'Failed to load the server backup')
  }
}

async function request(action: () => Promise<void>, done: string): Promise<void> {
  requesting.value = true
  try {
    await action()
    toastSuccess(done)
    await load()
  } catch (e: unknown) {
    toastError(extractError(e))
  } finally {
    requesting.value = false
  }
}

function backUpNow(): Promise<void> {
  return request(runServerBackup, 'Server backup started.')
}

function stop(): Promise<void> {
  return request(cancelServerBackup, 'Stopping the server backup.')
}

async function onExported(): Promise<void> {
  kitOpen.value = false
  toastSuccess('Recovery kit exported. Keep it away from this server and its backups.')
  await load()
}

onMounted(load)
// A backup runs in the background and reports through this event.
useWebSocket().onMessage('DataChanged', () => {
  void load()
})
</script>

<template>
  <div>
    <div class="page-header">
      <h1 class="page-title">Server Backup</h1>
      <DocsLink topic="serverBackup" />
      <div
        v-if="status"
        class="header-actions"
      >
        <button
          v-if="status.running"
          type="button"
          class="btn btn-sm btn-ghost"
          :disabled="requesting"
          @click="stop"
        >
          Stop backup
        </button>
        <button
          type="button"
          class="btn btn-sm btn-primary"
          :disabled="requesting || status.running || !configured"
          :title="configured ? undefined : 'Choose a repository and save first'"
          @click="backUpNow"
        >
          {{ status.running ? 'Backing up...' : 'Back up now' }}
        </button>
      </div>
    </div>

    <p class="page-description">
      Backs up this server itself: its database, SSH keys and settings. Together with the recovery
      kit, that rebuilds the server, and its agents reconnect on their own.
    </p>

    <div
      v-if="loadError"
      class="error-banner"
    >
      {{ loadError }}
    </div>
    <BaseSpinner
      v-else-if="!status"
      size="lg"
    />
    <div
      v-if="status"
      class="panel-stack"
    >
      <div
        v-if="status.health === 'current'"
        class="callout callout--success"
      >
        <Check :size="16" />
        <p>Every chosen repository holds a recent backup of this server.</p>
      </div>
      <div
        v-else
        class="callout callout--warning"
        role="alert"
      >
        <AlertTriangle :size="16" />
        <p v-if="status.health === 'never_backed_up'">
          This server has never been backed up. If it is lost, so are its hosts, schedules, history
          and the passphrases of its repositories.
        </p>
        <p v-else>At least one chosen repository holds no recent backup of this server.</p>
      </div>

      <div class="panel">
        <h2 class="panel-title">Recovery kit</h2>
        <p class="pane-lede">
          The backups are useless without this server's secret key, so the key is never part of
          them. The kit holds it, encrypted with a passphrase of your choice. Keep the kit where
          neither this server nor its backups are.
        </p>
        <div class="kit-row">
          <span v-if="status.recovery_kit.state === 'missing'">No kit was exported yet.</span>
          <span v-else-if="status.recovery_kit.state === 'outdated'">
            Out of date: the secret key, a repository or a passphrase changed since the last export.
          </span>
          <span v-else-if="status.recovery_kit.exported_at">
            Up to date, exported {{ formatDate(status.recovery_kit.exported_at) }}.
          </span>
          <button
            type="button"
            class="btn btn-sm"
            :disabled="!configured"
            :title="configured ? undefined : 'Choose a repository and save first'"
            @click="kitOpen = true"
          >
            Export recovery kit
          </button>
        </div>
      </div>

      <ServerBackupSettings
        :status="status"
        @status="status = $event"
      />
      <ServerBackupRuns :runs="status.runs" />
    </div>

    <RecoveryKitDialog
      :open="kitOpen"
      @close="kitOpen = false"
      @exported="onExported"
    />
  </div>
</template>

<style scoped>
.kit-row {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: var(--space-5);
}
</style>
