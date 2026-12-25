<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { computed, onMounted, ref, watch } from 'vue'
import { AlertTriangle } from '@lucide/vue'
import { deleteOffsiteCopy, getOffsiteCopy, runOffsiteCopy } from '../api/offsite'
import { extractError } from '../utils/error'
import { filesLabel, formatBytes, formatDate, relativeTime } from '../utils/format'
import { logger } from '../utils/logger'
import { useToast } from '../composables/useToast'
import { useWebSocket } from '../composables/useWebSocket'
import ConfirmDeleteDialog from './ConfirmDeleteDialog.vue'
import PaneRow from './PaneRow.vue'
import RepoOffsiteForm from './RepoOffsiteForm.vue'
import type { ActiveRepoOp, RepoWithStats } from '../types/repo'
import type { OffsiteCopyResponse } from '../types/generated'

/**
 * The repository's copy in S3-compatible storage: how old and how large it is,
 * what went wrong last, and its settings. The server reads the repository over
 * SFTP and uploads what changed; see docs/offsite-copies.md.
 */
const props = defineProps<{
  repo: RepoWithStats
  currentOp: ActiveRepoOp | null
}>()

const { success: toastSuccess } = useToast()
const { onMessage } = useWebSocket()

const copy = ref<OffsiteCopyResponse | null>(null)
const loading = ref(true)
const loadError = ref<string | null>(null)
const starting = ref(false)
const runError = ref<string | null>(null)
const acceptOpen = ref(false)
const removeOpen = ref(false)
const removing = ref(false)
const removeError = ref<string | null>(null)

const running = computed<boolean>(() => props.currentOp?.kind === 'offsite_copy')

async function load(silent: boolean): Promise<void> {
  if (!silent) loading.value = true
  loadError.value = null
  try {
    copy.value = await getOffsiteCopy(props.repo.id)
  } catch (e: unknown) {
    if (!silent) loadError.value = extractError(e)
    else logger.error(e)
  } finally {
    loading.value = false
  }
}

async function run(acceptChanges: boolean): Promise<void> {
  starting.value = true
  runError.value = null
  try {
    await runOffsiteCopy(props.repo.id, { accept_changes: acceptChanges })
    acceptOpen.value = false
    toastSuccess('Offsite copy started.')
  } catch (e: unknown) {
    runError.value = extractError(e)
  } finally {
    starting.value = false
  }
}

async function remove(): Promise<void> {
  removing.value = true
  removeError.value = null
  try {
    await deleteOffsiteCopy(props.repo.id)
    copy.value = null
    removeOpen.value = false
    toastSuccess('Offsite copy removed.')
  } catch (e: unknown) {
    removeError.value = extractError(e)
  } finally {
    removing.value = false
  }
}

onMounted(() => load(false))
watch(
  () => props.repo.id,
  () => load(false),
)
// A copy runs in the background, so the pane follows the server's events.
onMessage('DataChanged', () => {
  void load(true)
})
</script>

<template>
  <div class="panel-stack">
    <div class="pane-head">
      <p class="pane-lede">
        The server copies this repository to S3-compatible storage. Only what changed is uploaded,
        and backups to this repository wait while a copy runs.
      </p>
      <button
        v-if="copy"
        type="button"
        class="btn btn-primary"
        :disabled="starting || running"
        @click="run(false)"
      >
        {{ starting || running ? 'Copying...' : 'Copy now' }}
      </button>
    </div>

    <div
      v-if="loading"
      class="state-msg state-msg--inline"
    >
      Loading offsite copy...
    </div>
    <div
      v-else-if="loadError"
      class="error-banner"
    >
      {{ loadError }}
    </div>

    <template v-else>
      <template v-if="copy">
        <div
          v-if="runError && !acceptOpen"
          class="form-error"
          role="alert"
        >
          {{ runError }}
        </div>
        <div
          v-if="copy.last_outcome === 'needs_confirmation'"
          class="callout callout--warning"
          role="alert"
        >
          <AlertTriangle :size="16" />
          <div class="alert-body">
            <p><strong>The repository lost data since the last copy.</strong></p>
            <p>The copy stopped: {{ copy.last_error }}</p>
            <button
              type="button"
              class="btn btn-sm"
              :disabled="running"
              @click="acceptOpen = true"
            >
              Copy it anyway
            </button>
          </div>
        </div>
        <div
          v-else-if="copy.last_outcome === 'failed'"
          class="error-banner"
          role="alert"
        >
          The last copy failed: {{ copy.last_error }}
        </div>

        <div class="pane-rows">
          <PaneRow title="Last synced">
            <span
              v-if="copy.last_synced_at"
              :title="formatDate(copy.last_synced_at)"
            >
              {{ relativeTime(copy.last_synced_at) }}
            </span>
            <span
              v-else
              class="muted"
            >
              Never
            </span>
            {{ ' ' }}
            <span
              v-if="copy.behind"
              class="badge badge--warning"
            >
              Behind
            </span>
          </PaneRow>
          <PaneRow
            v-if="copy.synced_bytes !== null"
            title="Size in the bucket"
          >
            {{ formatBytes(copy.synced_bytes) }} in {{ filesLabel(copy.synced_files ?? 0) }}
          </PaneRow>
          <PaneRow
            v-if="copy.uploaded_bytes !== null"
            title="Uploaded last time"
          >
            {{ formatBytes(copy.uploaded_bytes) }}
          </PaneRow>
          <PaneRow title="Next copy">
            <span v-if="copy.next_run_at">{{ formatDate(copy.next_run_at) }}</span>
            <span
              v-else
              class="muted"
            >
              Not scheduled
            </span>
          </PaneRow>
        </div>
        <div class="group-label">Settings</div>
      </template>

      <RepoOffsiteForm
        :repo="repo"
        :copy="copy"
        @saved="copy = $event"
        @remove="removeOpen = true"
      />
    </template>

    <ConfirmDeleteDialog
      :show="acceptOpen"
      title="Copy a repository that lost data"
      confirm-label="Copy it anyway"
      submitting-label="Starting..."
      :submitting="starting"
      :error="runError"
      @cancel="acceptOpen = false"
      @confirm="run(true)"
    >
      The bucket then holds the repository as it is now, and whatever it lost is deleted from the
      bucket too. If you did not expect this, restore the repository from the bucket instead.
    </ConfirmDeleteDialog>

    <ConfirmDeleteDialog
      :show="removeOpen"
      title="Remove offsite copy"
      confirm-label="Remove"
      submitting-label="Removing..."
      :submitting="removing"
      :error="removeError"
      @cancel="removeOpen = false"
      @confirm="remove"
    >
      Assimilate forgets the bucket and its access key and stops copying. The files already in the
      bucket stay there.
    </ConfirmDeleteDialog>
  </div>
</template>

<style scoped>
.alert-body {
  display: flex;
  flex-direction: column;
  gap: var(--space-4);
  align-items: flex-start;
}

.alert-body p {
  margin: 0;
}
</style>
