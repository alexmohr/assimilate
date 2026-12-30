<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { ref, watch } from 'vue'
import { AlertTriangle } from '@lucide/vue'
import { planUndoDeletes, undoDeletes } from '../api/appendOnly'
import { useToast } from '../composables/useToast'
import { extractError } from '../utils/error'
import { formatDate } from '../utils/format'
import ArchiveNameList from './ArchiveNameList.vue'
import BaseModal from './BaseModal.vue'
import BaseSpinner from './BaseSpinner.vue'
import type { UndoPlanResponse } from '../types/generated'

/**
 * Shows what undoing the deletes of an append-only repository would do, and
 * starts it once confirmed. The server works the plan out when the dialog
 * opens, which changes nothing, and refuses to start if the repository was
 * written to since.
 */
const props = defineProps<{ show: boolean; repoId: number }>()

const emit = defineEmits<{ close: []; started: [] }>()

const { success: toastSuccess } = useToast()

const plan = ref<UndoPlanResponse | null>(null)
const loading = ref(false)
const submitting = ref(false)
const error = ref<string | null>(null)

// The plan asked for last: one that arrives after the dialog was closed and
// opened again would otherwise replace a newer one.
let generation = 0

async function load(): Promise<void> {
  const mine = ++generation
  plan.value = null
  error.value = null
  loading.value = true
  try {
    const found = await planUndoDeletes(props.repoId)
    if (mine === generation) plan.value = found
  } catch (e: unknown) {
    if (mine === generation) error.value = extractError(e)
  } finally {
    if (mine === generation) loading.value = false
  }
}

async function confirm(confirmed: UndoPlanResponse): Promise<void> {
  submitting.value = true
  error.value = null
  try {
    await undoDeletes(props.repoId, {
      target_transaction: confirmed.target_transaction,
      last_transaction: confirmed.last_transaction,
    })
    toastSuccess('Undoing the deletes.')
    emit('started')
  } catch (e: unknown) {
    error.value = extractError(e)
    // What the plan says is out of date, or it could not be started.
    plan.value = null
  } finally {
    submitting.value = false
  }
}

watch(
  () => props.show,
  (show) => {
    if (show) void load()
  },
  { immediate: true },
)
</script>

<template>
  <BaseModal
    :open="show"
    title="Undo deletes"
    docs="undoDeletes"
    @close="emit('close')"
  >
    <div
      v-if="loading"
      class="loading-row"
    >
      <BaseSpinner size="sm" />
      Looking at the repository's history. Nothing is changed.
    </div>
    <div
      v-if="error"
      class="form-error"
      role="alert"
    >
      {{ error }}
    </div>
    <div
      v-if="plan"
      class="undo-plan"
    >
      <p>
        The repository goes back to transaction
        <strong>{{ plan.target_transaction }}</strong>
        <template v-if="plan.target_time"> of {{ formatDate(plan.target_time) }}</template
        >. It is at transaction {{ plan.last_transaction }} now.
      </p>
      <template v-if="plan.restored_archives.length > 0">
        <div class="group-label">Archives that come back</div>
        <ArchiveNameList :names="plan.restored_archives" />
      </template>
      <p v-else>The data deleted from archives that are still listed comes back.</p>
      <template v-if="plan.missing_archives.length > 0">
        <div class="group-label group-label--warning">Archives that stay gone</div>
        <ArchiveNameList :names="plan.missing_archives" />
      </template>
      <template v-if="plan.lost_archives.length > 0">
        <div class="group-label group-label--danger">Later backups that are lost</div>
        <ArchiveNameList :names="plan.lost_archives" />
      </template>
      <p v-else>No later backup is lost.</p>
      <div class="callout callout--warning">
        <AlertTriangle :size="16" />
        <p>
          Find out who deleted the archives first: whoever did can do it again. The files written
          since are kept on the host for 30 days, so this can be put back as long as nothing new is
          written.
        </p>
      </div>
    </div>
    <template #footer>
      <button
        type="button"
        class="btn btn-ghost"
        @click="emit('close')"
      >
        Cancel
      </button>
      <button
        v-if="!plan && !loading"
        type="button"
        class="btn"
        @click="load"
      >
        Look again
      </button>
      <button
        v-if="plan"
        type="button"
        class="btn btn-danger"
        :disabled="submitting"
        @click="confirm(plan)"
      >
        {{ submitting ? 'Starting...' : 'Undo deletes' }}
      </button>
    </template>
  </BaseModal>
</template>

<style scoped>
.undo-plan {
  display: flex;
  flex-direction: column;
  gap: var(--space-4);
}

.undo-plan > p {
  margin: 0;
}
</style>
