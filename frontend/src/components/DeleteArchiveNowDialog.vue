<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { deleteArchiveNow } from '../api/appendOnly'
import { useAsyncAction } from '../composables/useAsyncAction'
import { useToast } from '../composables/useToast'
import { useSystemModeStore } from '../stores/systemMode'
import BaseModal from './BaseModal.vue'

/**
 * Ends the waiting time of an archive's deletion. The server asks for the
 * admin's password, so that a stolen session cannot delete an archive for good;
 * the desktop app signs in with a password nobody knows, so it asks for none.
 */
const props = defineProps<{
  repoId: number | null
  /** The archive to delete, or null while the dialog is closed. */
  archiveName: string | null
}>()

const emit = defineEmits<{ close: []; started: [] }>()

const { success: toastSuccess } = useToast()
const systemMode = useSystemModeStore()
const password = ref('')
const { loading: starting, error, run } = useAsyncAction('Failed to delete the archive')

const needsPassword = computed(() => !systemMode.isDesktop)

watch(
  () => props.archiveName,
  () => {
    password.value = ''
    error.value = null
  },
)

function close(): void {
  if (!starting.value) emit('close')
}

async function start(): Promise<void> {
  await run(async () => {
    const { repoId, archiveName } = props
    if (repoId === null || archiveName === null) return
    await deleteArchiveNow(repoId, archiveName, {
      current_password: needsPassword.value ? password.value : null,
    })
    toastSuccess('Archive deletion started. It will disappear once borg finishes.')
    emit('started')
    emit('close')
  })
}
</script>

<template>
  <BaseModal
    :open="archiveName !== null"
    title="Delete archive now"
    docs="deleteArchive"
    size="sm"
    @close="close"
  >
    <form
      id="delete-archive-now"
      class="form-stack"
      @submit.prevent="start"
    >
      <p>
        Delete <strong>{{ archiveName }}</strong> without waiting any longer? It cannot be
        recovered.
      </p>
      <div
        v-if="needsPassword"
        class="field"
      >
        <label
          class="field-label"
          for="delete-now-password"
          >Your password</label
        >
        <input
          id="delete-now-password"
          v-model="password"
          class="input"
          type="password"
          autocomplete="current-password"
          required
        />
      </div>
      <div
        v-if="error"
        class="form-error"
      >
        {{ error }}
      </div>
    </form>
    <template #footer>
      <button
        type="button"
        class="btn btn-ghost"
        :disabled="starting"
        @click="close"
      >
        Cancel
      </button>
      <button
        type="submit"
        form="delete-archive-now"
        class="btn btn-danger"
        :disabled="starting || (needsPassword && password === '')"
      >
        {{ starting ? 'Deleting...' : 'Delete now' }}
      </button>
    </template>
  </BaseModal>
</template>
