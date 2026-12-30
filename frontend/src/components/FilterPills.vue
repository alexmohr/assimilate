<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts" generic="T extends string">
/** The counted filters above an overview list, one of which is always on. */
export interface FilterPill<V extends string> {
  value: V
  label: string
  /** The dot's tone class: `''` for the plain grey dot, `null` for no dot. */
  dot: string | null
  count: number
}

defineProps<{
  pills: readonly FilterPill<T>[]
  modelValue: T
  /** Names the group for assistive tech, e.g. "Filter tunnels". */
  label: string
}>()

const emit = defineEmits<{ 'update:modelValue': [value: T] }>()
</script>

<template>
  <div
    class="filter-pills"
    role="group"
    :aria-label="label"
  >
    <button
      v-for="pill in pills"
      :key="pill.value"
      type="button"
      class="filter-pill"
      :class="{ active: modelValue === pill.value }"
      :aria-pressed="modelValue === pill.value"
      @click="emit('update:modelValue', pill.value)"
    >
      <span
        v-if="pill.dot !== null"
        class="status-dot"
        :class="pill.dot"
      />
      {{ pill.label }} · {{ pill.count }}
    </button>
  </div>
</template>
