<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import PaneRow from './PaneRow.vue'

/**
 * One limit on how many jobs run at the same time. Empty means no limit,
 * which is stored as 0. The model is NaN while what is typed cannot be saved.
 */
defineProps<{
  id: string
  label: string
  /** What the limit counts, behind the row's `?`. */
  help: string
}>()

/** The highest limit the server accepts. */
const MAX_JOB_LIMIT = 1000

const model = defineModel<number>({ required: true })

function shown(limit: number): string {
  return limit === 0 ? '' : String(limit)
}

const text = ref(shown(model.value))

function parse(typed: string): number {
  if (typed.trim() === '') return 0
  const limit = Number(typed)
  return Number.isInteger(limit) && limit >= 0 && limit <= MAX_JOB_LIMIT ? limit : Number.NaN
}

const invalid = computed(() => Number.isNaN(model.value))

function update(event: Event): void {
  const input = event.target as HTMLInputElement
  text.value = input.value
  // A number field reads as empty while it holds something that is no number.
  model.value = input.validity.badInput ? Number.NaN : parse(input.value)
}

// Loaded, saved or discarded from outside: show that, not what was typed.
watch(model, (limit) => {
  if (!Number.isNaN(limit) && limit !== parse(text.value)) text.value = shown(limit)
})
</script>

<template>
  <PaneRow
    :title="label"
    :label-for="id"
    :help="label"
  >
    <template #help>{{ help }}</template>
    <template
      v-if="invalid"
      #hint
    >
      <span class="state-error">Use a whole number up to {{ MAX_JOB_LIMIT }}.</span>
    </template>
    <input
      :id="id"
      class="input"
      type="number"
      inputmode="numeric"
      min="0"
      :max="MAX_JOB_LIMIT"
      placeholder="No limit"
      :value="text"
      :aria-invalid="invalid"
      @input="update"
    />
  </PaneRow>
</template>
