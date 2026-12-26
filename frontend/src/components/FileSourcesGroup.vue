<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import BaseDisclosure from './BaseDisclosure.vue'

/**
 * One part of a file set, as a row of `FileSourcesView`: closed it says how
 * many values there are and shows them in one line, open it shows the slot. A
 * part with no values has nothing to open, so it is a plain row saying "None".
 *
 * Without `values` the caller shows something no line can sum up (paths that
 * differ per host), so the row starts open.
 */
defineProps<{
  title: string
  values?: readonly string[]
  /** Starts open, for a link that leads to this part. */
  startOpen?: boolean
}>()

/** Whether it is open, for a caller that keeps track; `startOpen` until toggled. */
const open = defineModel<boolean | undefined>('open', { default: undefined })
</script>

<template>
  <div class="flush-row">
    <div
      v-if="values?.length === 0"
      class="file-sources-empty"
    >
      <span class="disclosure-title">{{ title }}</span>
      <span class="disclosure-count">None</span>
    </div>
    <BaseDisclosure
      v-else
      v-model:open="open"
      :title="title"
      :count="values?.length"
      :preview="values?.join(', ')"
      :default-open="startOpen || values === undefined"
      flush
    >
      <slot />
    </BaseDisclosure>
  </div>
</template>

<style scoped>
/* Paths, patterns and commands, as the rows they open to show them. */
.flush-row :deep(.disclosure-preview) {
  font-family: var(--mono);
}

/* The row of a `.disclosure-head--flush` without its chevron, whose 14px and
   gap the padding stands in for. */
.file-sources-empty {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--space-4);
  min-height: 2.75rem;
  padding-left: calc(14px + var(--space-4));
  font-size: var(--fs-md);
  font-weight: 600;
}
</style>
