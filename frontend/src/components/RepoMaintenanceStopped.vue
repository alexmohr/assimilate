<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { computed, ref } from 'vue'
import { AlertTriangle } from '@lucide/vue'
import { resumeMaintenance } from '../api/appendOnly'
import { useToast } from '../composables/useToast'
import { extractError } from '../utils/error'
import { relativeTime } from '../utils/format'
import ArchiveNameList from './ArchiveNameList.vue'
import ConfirmDeleteDialog from './ConfirmDeleteDialog.vue'
import RepoUndoDeletesDialog from './RepoUndoDeletesDialog.vue'
import type { AppendOnlyStatusResponse, MaintenanceStoppedResponse } from '../types/generated'

/**
 * Why maintenance of an append-only repository waits for an admin, and the
 * ways on: bring back what was deleted, or accept that it is gone. Archives
 * no backup run wrote are deleted like any other archive, or accepted.
 */
const props = defineProps<{
  repoId: number
  stopped: MaintenanceStoppedResponse
  /** Whether something is running on the repository that both wait for. */
  busy: boolean
}>()

const emit = defineEmits<{ status: [value: AppendOnlyStatusResponse]; changed: [] }>()

const { success: toastSuccess } = useToast()

const deletes = computed(
  () => props.stopped.vanished_archives.length > 0 || props.stopped.deleted_data !== null,
)
const unreported = computed(() => props.stopped.unreported_archives)

const undoOpen = ref(false)
const resumeOpen = ref(false)
const resuming = ref(false)
const resumeError = ref<string | null>(null)

async function resume(): Promise<void> {
  resuming.value = true
  resumeError.value = null
  try {
    emit('status', await resumeMaintenance(props.repoId))
    resumeOpen.value = false
    toastSuccess('Maintenance resumed.')
    emit('changed')
  } catch (e: unknown) {
    resumeError.value = extractError(e)
  } finally {
    resuming.value = false
  }
}

function undoStarted(): void {
  undoOpen.value = false
  emit('changed')
}
</script>

<template>
  <div
    class="callout callout--warning"
    role="alert"
  >
    <AlertTriangle :size="16" />
    <div class="stopped-body">
      <p>
        <strong>Maintenance stopped {{ relativeTime(stopped.since) }}.</strong>
        <template v-if="stopped.vanished_archives.length > 0">
          These archives are gone from borg, but Assimilate never deleted them:
        </template>
      </p>
      <ArchiveNameList
        v-if="stopped.vanished_archives.length > 0"
        :names="stopped.vanished_archives"
      />
      <p v-if="stopped.deleted_data">
        Data was deleted from archives that are still listed ({{ stopped.deleted_data.objects }}
        objects), but Assimilate never deleted it.
      </p>
      <template v-if="unreported.length > 0">
        <p>
          These archives are named like a schedule's, but no backup run wrote them, or not at the
          time they are dated. Pruning could remove real backups in their place:
        </p>
        <ArchiveNameList :names="unreported" />
        <p class="muted">
          Delete the ones that are not yours from the archive list, and select Delete now so that
          they do not wait. Maintenance goes on once none is left, or once the report of the backup
          that wrote them arrives.
        </p>
      </template>
      <p
        v-if="deletes"
        class="muted"
      >
        Nothing was written, so the deletes can still be undone. Turning append-only off discards
        these records, the same as accepting them below, so look into why it happened first.
      </p>
      <div class="panel-actions">
        <button
          type="button"
          class="btn btn-sm"
          :disabled="busy"
          @click="resumeOpen = true"
        >
          Accept and resume
        </button>
        <button
          v-if="deletes"
          type="button"
          class="btn btn-sm btn-primary"
          :disabled="busy"
          @click="undoOpen = true"
        >
          Undo deletes
        </button>
      </div>
    </div>

    <RepoUndoDeletesDialog
      :show="undoOpen"
      :repo-id="repoId"
      @close="undoOpen = false"
      @started="undoStarted"
    />
    <ConfirmDeleteDialog
      :show="resumeOpen"
      title="Accept and resume maintenance"
      confirm-label="Accept and resume"
      submitting-label="Resuming..."
      :submitting="resuming"
      :error="resumeError"
      @cancel="resumeOpen = false"
      @confirm="resume"
    >
      <template v-if="deletes">
        Resuming accepts that what is missing is gone. The data is only really gone once maintenance
        next writes to the repository, so if the removal was not intended, undo the deletes here or
        roll the repository back on the host first.
      </template>
      <template v-if="unreported.length > 0">
        The {{ unreported.length }} archives no backup run wrote count as backups from now on, so
        the next prune may keep them and remove others.
      </template>
    </ConfirmDeleteDialog>
  </div>
</template>

<style scoped>
.stopped-body {
  display: flex;
  flex-direction: column;
  gap: var(--space-4);
  align-items: stretch;
  flex: 1;
}

.stopped-body p {
  margin: 0;
}
</style>
