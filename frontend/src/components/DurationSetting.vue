<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import PaneRow from './PaneRow.vue'
import { SECONDS_IN, naturalTimeUnit, timeUnitLabel, type TimeUnit } from '../utils/duration'

/**
 * One system setting that is a length of time: its name on the left, a number
 * and the unit it is typed in on the right.
 *
 * The model is a whole number of `baseUnit`, whatever unit is on screen, so
 * the caller stores what the API takes. It is `NaN` while what is typed cannot
 * be saved, which the caller checks before it offers to save.
 *
 * Changing the unit keeps the number: "2 hours" becomes "2 days". Unlike
 * `DurationField`, which converts, so its number can turn into a fraction.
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

type UnitChoice = TimeUnit | 'forever'

interface Draft {
  /** `null` while the number is empty. */
  amount: number | null
  unit: UnitChoice
}

/** What the number starts at when "Forever" is changed to a real length. */
const AMOUNT_AFTER_FOREVER = 30

function draftOf(value: number): Draft {
  if (props.allowForever && value === 0) return { amount: AMOUNT_AFTER_FOREVER, unit: 'forever' }
  if (!Number.isFinite(value)) return { amount: null, unit: props.baseUnit }
  const seconds = value * SECONDS_IN[props.baseUnit]
  const unit = naturalTimeUnit(seconds, props.units)
  return { amount: seconds / SECONDS_IN[unit], unit }
}

function describe(value: number): string {
  const { amount, unit } = draftOf(value)
  return unit === 'forever' ? unit : `${amount} ${timeUnitLabel(unit, amount)}`
}

const draft = ref<Draft>(draftOf(model.value))

const error = computed<string | null>(() => {
  const { amount, unit } = draft.value
  if (unit === 'forever') return null
  if (amount === null) return 'Enter a number.'
  const value = (amount * SECONDS_IN[unit]) / SECONDS_IN[props.baseUnit]
  if (value < props.min) return `At least ${describe(props.min)}.`
  if (props.max !== undefined && value > props.max) return `At most ${describe(props.max)}.`
  if (!Number.isInteger(value)) return `Must be a whole number of ${props.baseUnit}.`
  return null
})

const draftValue = computed<number>(() => {
  const { amount, unit } = draft.value
  if (unit === 'forever') return 0
  if (error.value !== null || amount === null) return NaN
  return (amount * SECONDS_IN[unit]) / SECONDS_IN[props.baseUnit]
})

// A value set from outside (a save, a discard, a reset) is shown in its natural
// unit. The user's own edit coming back round keeps the unit they picked.
watch(model, (value) => {
  if (!Object.is(value, draftValue.value)) draft.value = draftOf(value)
})

function edit(change: Partial<Draft>): void {
  draft.value = { ...draft.value, ...change }
  model.value = draftValue.value
}

function onAmount(event: Event): void {
  const { valueAsNumber } = event.target as HTMLInputElement
  edit({ amount: Number.isFinite(valueAsNumber) ? valueAsNumber : null })
}

const forever = computed(() => draft.value.unit === 'forever')

/** The input's own limits, in the unit on screen. */
const limits = computed<{ min?: number; max?: number }>(() => {
  const { unit } = draft.value
  if (unit === 'forever') return {}
  const scale = SECONDS_IN[props.baseUnit] / SECONDS_IN[unit]
  return {
    min: props.min * scale,
    max: props.max === undefined ? undefined : props.max * scale,
  }
})

const unitChoice = computed<UnitChoice>({
  get: () => draft.value.unit,
  set: (unit) => edit({ unit }),
})

const changedFromDefault = computed(
  () => error.value === null && draftValue.value !== props.defaultValue,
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
      v-if="error || changedFromDefault"
      #hint
    >
      <span
        v-if="error"
        :id="`${id}-error`"
        class="field-hint-error"
        role="alert"
        >{{ error }}</span
      >
      <template v-else>
        Default is {{ describe(defaultValue) }}.
        <button
          type="button"
          class="section-link"
          :aria-label="`Use default for ${label}`"
          @click="model = defaultValue"
        >
          Use default
        </button>
      </template>
    </template>
    <div class="duration">
      <input
        v-if="!forever"
        :id="id"
        :value="draft.amount"
        type="number"
        step="any"
        :min="limits.min"
        :max="limits.max"
        class="input duration-amount"
        :aria-invalid="error !== null"
        :aria-describedby="error ? `${id}-error` : undefined"
        @input="onAmount"
      />
      <select
        :id="`${id}-unit`"
        v-model="unitChoice"
        class="input duration-unit"
        :aria-label="forever ? label : `${label} unit`"
      >
        <option
          v-for="option in units"
          :key="option"
          :value="option"
        >
          {{ timeUnitLabel(option, forever ? null : draft.amount) }}
        </option>
        <option
          v-if="allowForever"
          value="forever"
        >
          Forever
        </option>
      </select>
    </div>
  </PaneRow>
</template>

<style scoped>
/* The number and its unit read as one box, split by the card showing through. */
.duration {
  display: flex;
  gap: 1px;
  width: 100%;
  max-width: 184px;
}

.duration-amount {
  flex: 0 0 76px;
  text-align: right;
  font-variant-numeric: tabular-nums;
  border-top-right-radius: 0;
  border-bottom-right-radius: 0;
  appearance: textfield;
}

/* The arrow keys still step the number. */
.duration-amount::-webkit-inner-spin-button,
.duration-amount::-webkit-outer-spin-button {
  appearance: none;
  margin: 0;
}

.duration-amount[aria-invalid='true'] {
  border-color: var(--danger);
}

.duration-unit {
  flex: 1;
  min-width: 0;
}

.duration-amount + .duration-unit {
  border-top-left-radius: 0;
  border-bottom-left-radius: 0;
}

/* On a phone the narrower track still fits "minutes" and the arrow, and the
   help opens from the row's own edge, so a long label cannot push it off the
   screen. */
@media (max-width: 640px) {
  .duration-amount {
    flex-basis: 62px;
  }

  .duration-unit {
    padding-inline: var(--space-4) var(--space-2);
  }

  .duration-row {
    position: relative;
  }

  .duration-row :deep(.help-hint) {
    position: static;
  }
}
</style>
