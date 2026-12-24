<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { computed } from 'vue'
import DurationInput from './DurationInput.vue'
import PaneRow from './PaneRow.vue'
import { describeDuration, type TimeUnit } from '../utils/duration'

/**
 * One system setting that is a length of time: its name on the left, a
 * `DurationInput` on the right, and a way back to the default.
 *
 * The model is what `DurationInput` hands back, `NaN` included.
 */
const props = defineProps<{
  id: string
  label: string
  /** What the setting does, behind the row's `?`. */
  help: string
  /** The unit the model counts in. */
  baseUnit: TimeUnit
  /** The units offered, finest first. */
  units: readonly [TimeUnit, ...TimeUnit[]]
  /** Limits and default, in `baseUnit`. */
  min: number
  max?: number
  defaultValue: number
  /** Whether a stored 0 means no limit, offered as "Forever" beside the units. */
  allowForever?: boolean
}>()

const model = defineModel<number>({ required: true })

const forever = computed(() => props.allowForever && model.value === 0)

const changedFromDefault = computed(
  () => !Number.isNaN(model.value) && model.value !== props.defaultValue,
)

const defaultText = computed(() =>
  props.allowForever && props.defaultValue === 0
    ? 'forever'
    : describeDuration(props.defaultValue, props.baseUnit, props.units),
)
</script>

<template>
  <PaneRow
    class="duration-row"
    :title="label"
    :label-for="forever ? `${id}-unit` : id"
    :help="label"
  >
    <template #help>{{ help }}</template>
    <template
      v-if="changedFromDefault"
      #hint
    >
      Default is {{ defaultText }}.
      <button
        type="button"
        class="section-link"
        :aria-label="`Use default for ${label}`"
        @click="model = defaultValue"
      >
        Use default
      </button>
    </template>
    <DurationInput
      :id="id"
      v-model="model"
      :label="label"
      :base-unit="baseUnit"
      :units="units"
      :min="min"
      :max="max"
      :zero="allowForever ? 'forever' : undefined"
    />
  </PaneRow>
</template>

<style scoped>
/* On a phone the help opens from the row's own edge, so a long label cannot
   push it off the screen. */
@media (max-width: 640px) {
  .duration-row {
    position: relative;
  }

  .duration-row :deep(.help-hint) {
    position: static;
  }
}
</style>
