<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { exportRecoveryKit } from '../api/serverBackup'
import { extractError } from '../utils/error'
import { MIN_RECOVERY_PASSPHRASE } from '../utils/serverBackup'
import BaseModal from './BaseModal.vue'
import ModalFormActions from './ModalFormActions.vue'

/**
 * Exports the recovery kit as a file. The admin chooses the passphrase that
 * seals it; neither the kit nor the passphrase stays on the server.
 */
const props = defineProps<{ open: boolean }>()
const emit = defineEmits<{ close: []; exported: [] }>()

const passphrase = ref('')
const repeated = ref('')
const submitting = ref(false)
const error = ref<string | null>(null)

const mismatch = computed<boolean>(
  () => repeated.value !== '' && repeated.value !== passphrase.value,
)
const valid = computed<boolean>(
  () =>
    passphrase.value.trim().length >= MIN_RECOVERY_PASSPHRASE &&
    repeated.value === passphrase.value,
)

// The passphrase lives only as long as the dialog is open.
watch(
  () => props.open,
  () => {
    passphrase.value = ''
    repeated.value = ''
    error.value = null
  },
)

async function submit(): Promise<void> {
  submitting.value = true
  error.value = null
  try {
    const kit = await exportRecoveryKit({ passphrase: passphrase.value })
    const url = URL.createObjectURL(new Blob([kit.content], { type: 'application/json' }))
    const link = document.createElement('a')
    link.href = url
    link.download = kit.file_name
    link.click()
    URL.revokeObjectURL(url)
    emit('exported')
  } catch (e: unknown) {
    error.value = extractError(e)
  } finally {
    submitting.value = false
  }
}
</script>

<template>
  <BaseModal
    :open="open"
    title="Export recovery kit"
    docs="recoveryKit"
    size="sm"
    form
    @close="emit('close')"
    @submit="submit"
  >
    <p class="muted">
      The kit holds this server's secret key and the passphrases of the server backup's
      repositories, encrypted with the passphrase you choose here. The server keeps neither, so a
      lost passphrase cannot be recovered.
    </p>
    <div class="field">
      <label
        class="field-label"
        for="recovery-passphrase"
        >Recovery passphrase <span class="required">*</span></label
      >
      <input
        id="recovery-passphrase"
        v-model="passphrase"
        class="input"
        type="password"
        autocomplete="new-password"
        required
      />
      <span class="field-hint">At least {{ MIN_RECOVERY_PASSPHRASE }} characters.</span>
    </div>
    <div class="field">
      <label
        class="field-label"
        for="recovery-passphrase-repeat"
        >Repeat passphrase <span class="required">*</span></label
      >
      <input
        id="recovery-passphrase-repeat"
        v-model="repeated"
        class="input"
        type="password"
        autocomplete="new-password"
        required
      />
      <span
        v-if="mismatch"
        class="field-hint"
        role="alert"
        >The passphrases do not match.</span
      >
    </div>

    <template #footer>
      <ModalFormActions
        :submitting="submitting"
        :disabled="!valid"
        :error="error"
        submit-label="Export kit"
        submitting-label="Exporting..."
        @cancel="emit('close')"
      />
    </template>
  </BaseModal>
</template>
