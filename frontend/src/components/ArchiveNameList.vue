<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
/** Archive names, one per line. */
defineProps<{ names: string[] }>()
</script>

<template>
  <ul class="archive-names">
    <li
      v-for="name in names"
      :key="name"
      class="mono"
    >
      {{ name }}
    </li>
  </ul>
</template>

<style scoped>
.archive-names {
  margin: 0;
  padding-left: var(--space-7);
  max-height: 12rem;
  overflow-y: auto;
}
</style>
