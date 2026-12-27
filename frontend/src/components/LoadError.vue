<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
/**
 * Takes the place of a form whose saved values could not be loaded: showing
 * the form anyway would let a save overwrite them with what it starts from.
 */
defineProps<{ message: string }>()

const emit = defineEmits<{ retry: [] }>()
</script>

<template>
  <div class="error-banner">
    <p>{{ message }}</p>
    <button
      type="button"
      class="btn btn-sm load-error-retry"
      @click="emit('retry')"
    >
      Try again
    </button>
  </div>
</template>

<style scoped>
.load-error-retry {
  margin-top: var(--space-4);
}
</style>
