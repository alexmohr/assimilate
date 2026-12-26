<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { watch } from 'vue'
import { useClipboard } from '../composables/useClipboard'
import BaseModal from './BaseModal.vue'

/** Shows a repository's passphrase, or why it could not be read. */
const props = defineProps<{ open: boolean; passphrase: string | null; error: string | null }>()
const emit = defineEmits<{ close: [] }>()

const { copied, copy } = useClipboard()
watch(
  () => props.open,
  () => {
    copied.value = false
  },
)
</script>

<template>
  <BaseModal
    :open="open"
    :title="error ? 'Error' : 'Repository passphrase'"
    @close="emit('close')"
  >
    <template v-if="passphrase">
      <p class="passphrase-warning">Keep this passphrase secure. Do not share it.</p>
      <div class="passphrase-box">
        <code class="passphrase-text">{{ passphrase }}</code>
        <button
          class="btn btn-sm btn-ghost"
          @click="copy(passphrase)"
        >
          {{ copied ? 'Copied!' : 'Copy' }}
        </button>
      </div>
    </template>
    <div
      v-else-if="error"
      class="form-error"
    >
      {{ error }}
    </div>

    <template #footer>
      <button
        class="btn btn-primary"
        @click="emit('close')"
      >
        Done
      </button>
    </template>
  </BaseModal>
</template>
