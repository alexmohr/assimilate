<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { computed, ref } from 'vue'
import { putBackUndoneDeletes, removeUndoneDeletes } from '../api/appendOnly'
import { useToast } from '../composables/useToast'
import { undoStateBadge } from '../utils/appendOnly'
import { badgeClass } from '../utils/badge'
import { extractError } from '../utils/error'
import { formatDate } from '../utils/format'
import ConfirmDeleteDialog from './ConfirmDeleteDialog.vue'
import type { UndoRunResponse } from '../types/generated'

/**
 * How the latest undo of a repository's deletes went. While the files it
 * moved aside are on the host it can be put back, or the files removed.
 */
const props = defineProps<{ repoId: number; undo: UndoRunResponse }>()

const emit = defineEmits<{ changed: [] }>()

type Question = 'put-back' | 'remove'

const { success: toastSuccess } = useToast()

const asking = ref<Question | null>(null)
const submitting = ref(false)
const error = ref<string | null>(null)

const badge = computed(() => undoStateBadge(props.undo.state))

function ask(question: Question): void {
  error.value = null
  asking.value = question
}

async function submit(work: (repoId: number) => Promise<void>, done: string): Promise<void> {
  submitting.value = true
  error.value = null
  try {
    await work(props.repoId)
    asking.value = null
    toastSuccess(done)
    emit('changed')
  } catch (e: unknown) {
    error.value = extractError(e)
  } finally {
    submitting.value = false
  }
}
</script>

<template>
  <div class="panel">
    <div class="panel-header">
      <h3 class="panel-title">Undone deletes</h3>
      <div
        v-if="undo.files_set_aside"
        class="panel-actions"
      >
        <button
          type="button"
          class="btn btn-sm btn-ghost"
          @click="ask('remove')"
        >
          Remove files
        </button>
        <button
          type="button"
          class="btn btn-sm"
          @click="ask('put-back')"
        >
          Put back
        </button>
      </div>
    </div>
    <p class="undo-line">
      <span
        class="badge"
        :class="badgeClass(badge.tone)"
      >
        {{ badge.label }}
      </span>
      Back to transaction {{ undo.target_transaction }}, by {{ undo.requested_by }},
      {{ formatDate(undo.started_at) }}
    </p>
    <p
      v-if="undo.detail"
      class="undo-line"
      role="alert"
    >
      {{ undo.detail }}
    </p>
    <p
      v-if="undo.files_set_aside"
      class="undo-line muted"
    >
      The files written since are set aside on the host. They are removed after 30 days, unless the
      undo failed.
    </p>

    <ConfirmDeleteDialog
      :show="asking === 'put-back'"
      title="Put the repository back"
      confirm-label="Put back"
      submitting-label="Starting..."
      :submitting="submitting"
      :error="error"
      @cancel="asking = null"
      @confirm="submit(putBackUndoneDeletes, 'Putting the repository back.')"
    >
      The repository goes back to how it was before its deletes were undone: the archives that came
      back are gone again. This is refused once a backup was written since.
    </ConfirmDeleteDialog>
    <ConfirmDeleteDialog
      :show="asking === 'remove'"
      title="Remove the files set aside"
      confirm-label="Remove files"
      submitting-label="Removing..."
      :submitting="submitting"
      :error="error"
      @cancel="asking = null"
      @confirm="submit(removeUndoneDeletes, 'Files removed.')"
    >
      This frees their space on the host now. The undo cannot be put back afterwards, and the
      backups it lost are gone for good.
    </ConfirmDeleteDialog>
  </div>
</template>

<style scoped>
.undo-line {
  margin: var(--space-4) 0 0;
}
</style>
