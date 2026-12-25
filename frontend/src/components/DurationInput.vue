<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import {
  convertTime,
  describeDuration,
  durationIn,
  timeUnitLabel,
  type TimeUnit,
} from '../utils/duration'

type ZeroChoice = 'forever' | 'never' | 'default' | 'off'

const ZERO_LABELS: Record<ZeroChoice, string> = {
  forever: 'Forever',
  never: 'Never',
  default: 'Schedule default',
  off: 'Off',
}

/**
 * A length of time: a number and the unit it is typed in, joined into one box.
 * Every duration in the app is edited with this one control.
 *
 * The model is a whole number of `baseUnit`, whatever unit is on screen, so
 * the caller stores what the API takes. It is `NaN` while what is typed cannot
 * be saved, which the caller checks before it saves.
 *
 * Changing the unit keeps the number: "2 hours" becomes "2 days".
 */
const props = defineProps<{
  id: string
  /** Accessible name of the number; the unit's is this plus "unit". */
  label: string
  /** The unit the model counts in. */
  baseUnit: TimeUnit
  /** The units offered, finest first. */
  units: readonly [TimeUnit, ...TimeUnit[]]
  /** Limits, in `baseUnit`. */
  min: number
  max?: number
  /** What a stored 0 means, offered beside the units. Without it, 0 is refused. */
  zero?: ZeroChoice
  disabled?: boolean
}>()

const model = defineModel<number>({ required: true })

type UnitChoice = TimeUnit | ZeroChoice

interface Draft {
  /** `null` while the number is empty. */
  amount: number | null
  unit: UnitChoice
}

/** What the number starts at when the zero choice is changed to a real length. */
const AMOUNT_AFTER_ZERO = 30

function draftOf(value: number): Draft {
  if (props.zero !== undefined && value === 0) {
    return { amount: AMOUNT_AFTER_ZERO, unit: props.zero }
  }
  if (!Number.isFinite(value)) return { amount: null, unit: props.baseUnit }
  return durationIn(value, props.baseUnit, props.units)
}

function describe(value: number): string {
  return describeDuration(value, props.baseUnit, props.units)
}

const draft = ref<Draft>(draftOf(model.value))

function isZeroChoice(unit: UnitChoice): unit is ZeroChoice {
  return unit in ZERO_LABELS
}

const error = computed<string | null>(() => {
  const { amount, unit } = draft.value
  if (isZeroChoice(unit)) return null
  if (amount === null) return 'Enter a number.'
  const value = convertTime(amount, unit, props.baseUnit)
  if (value < props.min) return `At least ${describe(props.min)}.`
  if (props.max !== undefined && value > props.max) return `At most ${describe(props.max)}.`
  if (!Number.isInteger(value)) return `Must be a whole number of ${props.baseUnit}.`
  return null
})

const draftValue = computed<number>(() => {
  const { amount, unit } = draft.value
  if (isZeroChoice(unit)) return 0
  if (error.value !== null || amount === null) return NaN
  return convertTime(amount, unit, props.baseUnit)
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

const isZero = computed(() => isZeroChoice(draft.value.unit))

/** The input's own limits, in the unit on screen. */
const limits = computed<{ min?: number; max?: number }>(() => {
  const { unit } = draft.value
  if (isZeroChoice(unit)) return {}
  return {
    min: convertTime(props.min, props.baseUnit, unit),
    max: props.max === undefined ? undefined : convertTime(props.max, props.baseUnit, unit),
  }
})

const unitChoice = computed<UnitChoice>({
  get: () => draft.value.unit,
  set: (unit) => edit({ unit }),
})
</script>

<template>
  <div class="duration-input">
    <div class="duration">
      <input
        v-if="!isZero"
        :id="id"
        :value="draft.amount"
        type="number"
        step="any"
        :min="limits.min"
        :max="limits.max"
        :disabled="disabled"
        class="input duration-amount"
        :aria-label="label"
        :aria-invalid="error !== null"
        :aria-describedby="error ? `${id}-error` : undefined"
        @input="onAmount"
      />
      <select
        :id="`${id}-unit`"
        v-model="unitChoice"
        class="input duration-unit"
        :aria-label="isZero ? label : `${label} unit`"
        :disabled="disabled"
      >
        <option
          v-for="option in units"
          :key="option"
          :value="option"
        >
          {{ timeUnitLabel(option, isZero ? null : draft.amount) }}
        </option>
        <option
          v-if="zero"
          :value="zero"
        >
          {{ ZERO_LABELS[zero] }}
        </option>
      </select>
    </div>
    <span
      v-if="error"
      :id="`${id}-error`"
      class="field-hint field-hint-error"
      role="alert"
      >{{ error }}</span
    >
  </div>
</template>

<style scoped>
.duration-input {
  width: 100%;
  max-width: 184px;
}

/* The number and its unit read as one box, split by the card showing through. */
.duration {
  display: flex;
  gap: 1px;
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

/* On a phone the narrower track still fits "minutes" and the arrow. */
@media (max-width: 640px) {
  .duration-amount {
    flex-basis: 62px;
  }

  .duration-unit {
    padding-inline: var(--space-4) var(--space-2);
  }
}
</style>
