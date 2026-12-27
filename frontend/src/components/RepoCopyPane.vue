<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { computed, onMounted, ref, watch } from 'vue'
import { deleteRepoCopy, getRepoCopy, runRepoCopy } from '../api/repoCopy'
import { countLabel } from '../utils/dependencyHost'
import { formatBytes } from '../utils/format'
import { useAsyncAction } from '../composables/useAsyncAction'
import { useToast } from '../composables/useToast'
import { useWebSocket } from '../composables/useWebSocket'
import ConfirmDeleteDialog from './ConfirmDeleteDialog.vue'
import CopyAgeRows from './CopyAgeRows.vue'
import PaneRow from './PaneRow.vue'
import RepoCopyForm from './RepoCopyForm.vue'
import type { RepoWithStats } from '../types/repo'
import type { RepoCopyResponse } from '../types/generated'

/**
 * The copy of the repository's archives in another repository: how far it is,
 * what went wrong last, and its settings. See docs/offsite-copies.md.
 */
const props = defineProps<{ repo: RepoWithStats }>()

const { success: toastSuccess } = useToast()
const { onMessage } = useWebSocket()

const copy = ref<RepoCopyResponse | null>(null)
const loaded = ref(false)
const removeOpen = ref(false)
const { error: loadError, runLatest } = useAsyncAction()
const { loading: starting, error: startError, run: start } = useAsyncAction()
const { loading: removing, error: removeError, run: remove } = useAsyncAction()

const busy = computed<boolean>(() => starting.value || copy.value?.activity === 'running')

async function load(): Promise<void> {
  await runLatest(async (isCurrent) => {
    const found = await getRepoCopy(props.repo.id)
    if (!isCurrent()) return
    copy.value = found
    loaded.value = true
  })
}

async function copyNow(): Promise<void> {
  await start(async () => {
    await runRepoCopy(props.repo.id)
    toastSuccess('Copying started.')
  })
  await load()
}

async function removeCopy(): Promise<void> {
  await remove(async () => {
    await deleteRepoCopy(props.repo.id)
    copy.value = null
    removeOpen.value = false
    toastSuccess('Repository copy removed.')
  })
}

onMounted(load)
watch(
  () => props.repo.id,
  () => {
    loaded.value = false
    void load()
  },
)
// Copying runs in the background, so the pane follows the server's events.
onMessage('DataChanged', () => {
  void load()
})
</script>

<template>
  <div class="panel-stack">
    <div class="pane-head">
      <p class="pane-lede">
        The server reads each new archive of this repository and writes it to another one, which
        keeps its own passphrase and retention. Extended attributes and ACLs are not copied.
      </p>
      <button
        v-if="copy"
        type="button"
        class="btn btn-primary"
        :disabled="busy"
        @click="copyNow"
      >
        {{ busy ? 'Copying...' : 'Copy now' }}
      </button>
    </div>

    <div
      v-if="loadError"
      class="error-banner"
    >
      {{ loadError }}
    </div>
    <div
      v-else-if="!loaded"
      class="state-msg state-msg--inline"
    >
      Loading repository copy...
    </div>

    <template v-if="loaded">
      <template v-if="copy">
        <div
          v-if="startError"
          class="form-error"
          role="alert"
        >
          {{ startError }}
        </div>
        <div
          v-if="copy.last_error"
          class="error-banner"
          role="alert"
        >
          The last copy failed: {{ copy.last_error }}
        </div>
        <div class="pane-rows">
          <CopyAgeRows
            :last-synced-at="copy.last_synced_at"
            :behind="copy.behind"
            :next-run-at="copy.next_run_at"
          >
            <PaneRow title="Copied">
              <span>
                {{ countLabel(copy.copied_archives, 'archive', 'archives') }} to
                <RouterLink :to="`/repos/${copy.target_repo_id}`">
                  {{ copy.target_repo_name }}
                </RouterLink>
              </span>
            </PaneRow>
            <PaneRow
              v-if="copy.target_bytes !== null"
              title="Size of the target"
            >
              {{ formatBytes(copy.target_bytes) }}
            </PaneRow>
          </CopyAgeRows>
        </div>
        <div class="group-label">Settings</div>
      </template>

      <RepoCopyForm
        :repo-id="repo.id"
        :copy="copy"
        @saved="copy = $event"
        @remove="removeOpen = true"
      />
    </template>

    <ConfirmDeleteDialog
      :show="removeOpen"
      title="Remove repository copy"
      confirm-label="Remove"
      submitting-label="Removing..."
      :submitting="removing"
      :error="removeError"
      @cancel="removeOpen = false"
      @confirm="removeCopy"
    >
      Assimilate stops copying to {{ copy?.target_repo_name }}. The archives already there stay.
    </ConfirmDeleteDialog>
  </div>
</template>
