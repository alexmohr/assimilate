<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { ChevronRight } from '@lucide/vue'

/** Opens and folds a `.data-table--fold` row on a phone; a wide screen hides it. */
defineProps<{
  /** What the row is about, for the button's accessible name. */
  name: string
  open: boolean
}>()

defineEmits<{ toggle: [] }>()
</script>

<template>
  <button
    type="button"
    class="fold-toggle"
    :aria-expanded="open"
    :aria-label="`Details of ${name}`"
    @click="$emit('toggle')"
  >
    <ChevronRight :size="14" />
  </button>
</template>
