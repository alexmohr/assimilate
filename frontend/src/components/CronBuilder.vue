<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { ref, computed, watch } from 'vue'
import { buildHelperCron, cronToHuman, parseHelperCron } from '../utils/cron'
import type { HelperSchedule } from '../utils/cron'
import { getConfiguredTimezone } from '../composables/useTimezone'
import { useTimeout } from '../composables/useTimeout'
import { previewCron } from '../api/schedules'
import { logger } from '../utils/logger'

const props = defineProps<{
  modelValue: string
}>()

const emit = defineEmits<{
  'update:modelValue': [value: string]
}>()

const showHelper = ref(false)
const frequency = ref<HelperSchedule['kind']>('daily')
const hourlyInterval = ref(6)
const timeHour = ref(2)
const timeMinute = ref(0)
const selectedDays = ref<number[]>([1])
const monthDay = ref(1)
const validationError = ref<string | null>(null)

const dayLabels: { value: number; short: string }[] = [
  { value: 1, short: 'Mon' },
  { value: 2, short: 'Tue' },
  { value: 3, short: 'Wed' },
  { value: 4, short: 'Thu' },
  { value: 5, short: 'Fri' },
  { value: 6, short: 'Sat' },
  { value: 0, short: 'Sun' },
]

const hourOptions = computed((): number[] => {
  const opts: number[] = []
  for (let i = 0; i < 24; i++) {
    opts.push(i)
  }
  return opts
})

const minuteOptions = computed((): number[] => {
  const opts = new Set<number>()
  for (let i = 0; i < 60; i += 5) {
    opts.add(i)
  }
  // An expression's own minute, such as 17, or the picker would show a blank.
  opts.add(timeMinute.value)
  return [...opts].sort((a, b) => a - b)
})

function pad(n: number): string {
  return n.toString().padStart(2, '0')
}

const helperSchedule = computed((): HelperSchedule => {
  const time = { hourNum: timeHour.value, minNum: timeMinute.value }
  switch (frequency.value) {
    case 'hourly':
      return { kind: 'hourly', intervalHours: hourlyInterval.value }
    case 'daily':
      return { kind: 'daily', ...time }
    case 'weekly':
      return { kind: 'weekly', days: selectedDays.value, ...time }
    case 'monthly':
      return { kind: 'monthly', monthDay: monthDay.value, ...time }
  }
})

const helperExpression = computed((): string => buildHelperCron(helperSchedule.value))

/** False while a number field is empty or out of range. */
const canApply = computed((): boolean => parseHelperCron(helperExpression.value) !== null)

/**
 * Whether the helper may offer to replace the expression: it shows all of it,
 * or there is nothing to lose yet.
 */
const helperSupported = computed(
  (): boolean => props.modelValue.trim().length === 0 || parseHelperCron(props.modelValue) !== null,
)

function loadHelper(expr: string): void {
  const schedule = parseHelperCron(expr)
  if (!schedule) return

  frequency.value = schedule.kind
  if (schedule.kind === 'hourly') {
    hourlyInterval.value = schedule.intervalHours
    return
  }
  timeHour.value = schedule.hourNum
  timeMinute.value = schedule.minNum
  if (schedule.kind === 'weekly') selectedDays.value = schedule.days
  if (schedule.kind === 'monthly') monthDay.value = schedule.monthDay
}

const nextRuns = ref<string[]>([])

/** How long typing has to pause before the expression is checked with the server. */
const PREVIEW_DELAY_MS = 300

const previewDelay = useTimeout()
let previewRequest = 0

/**
 * Validates the expression and lists its next runs with the scheduler's own code on the
 * server - the validator saving the schedule uses, in the server's timezone - so the form
 * accepts exactly what saving accepts (month and weekday names included) and the preview
 * shows the runs as they will actually fire, across DST changes.
 */
async function refreshPreview(expr: string): Promise<void> {
  previewRequest += 1
  const request = previewRequest
  if (expr.trim().length === 0) {
    validationError.value = null
    nextRuns.value = []
    return
  }
  try {
    const preview = await previewCron(expr)
    if (request !== previewRequest) return
    if (preview.status === 'valid') {
      validationError.value = null
      nextRuns.value = preview.next_runs.map((run) => formatRunDate(new Date(run)))
    } else {
      validationError.value = preview.error
      nextRuns.value = []
    }
  } catch (e: unknown) {
    logger.warn('cron preview failed', e)
    // Nothing is known about this expression, so an error left from an
    // earlier one must not stay on screen as if it applied to it.
    if (request === previewRequest) {
      validationError.value = null
      nextRuns.value = []
    }
  }
}

function schedulePreview(expr: string): void {
  previewDelay.start(() => void refreshPreview(expr), PREVIEW_DELAY_MS)
}

function formatRunDate(date: Date): string {
  return new Intl.DateTimeFormat(undefined, {
    timeZone: getConfiguredTimezone(),
    weekday: 'short',
    month: 'short',
    day: 'numeric',
    hour: '2-digit',
    minute: '2-digit',
  }).format(date)
}

const humanDescription = computed((): string => cronToHuman(props.modelValue))

function toggleDay(day: number): void {
  const idx = selectedDays.value.indexOf(day)
  if (idx >= 0) {
    if (selectedDays.value.length > 1) {
      selectedDays.value.splice(idx, 1)
    }
  } else {
    selectedDays.value.push(day)
  }
}

function applyHelper(): void {
  emit('update:modelValue', helperExpression.value)
}

function onInput(event: Event): void {
  emit('update:modelValue', (event.target as HTMLInputElement).value)
}

function toggleHelper(): void {
  showHelper.value = !showHelper.value
}

void refreshPreview(props.modelValue)
watch(() => props.modelValue, schedulePreview)
// Keeps an open helper on the expression as it is typed, so Apply never puts
// back an older one.
watch(() => props.modelValue, loadHelper, { immediate: true })
</script>

<template>
  <div class="cron-builder">
    <div class="cron-input-row">
      <input
        type="text"
        class="input cron-input"
        :value="modelValue"
        placeholder="0 2 * * *"
        spellcheck="false"
        @input="onInput"
      />
      <button
        type="button"
        class="helper-toggle"
        :class="{ active: showHelper }"
        @click="toggleHelper"
      >
        {{ showHelper ? 'Hide Helper' : 'Helper' }}
      </button>
    </div>

    <span class="cron-hint">5-field cron: minute hour day-of-month month day-of-week</span>

    <span
      v-if="validationError"
      class="cron-error"
    >
      {{ validationError }}
    </span>

    <!-- Visual Helper -->
    <p
      v-if="showHelper && !helperSupported"
      class="field-hint"
      role="status"
    >
      The helper can't show this expression, so it is left as written. Edit it above, or clear it to
      build a new one.
    </p>
    <div
      v-else-if="showHelper"
      class="helper-panel"
    >
      <div class="helper-row">
        <label class="helper-label">Frequency</label>
        <select
          v-model="frequency"
          class="input helper-select"
        >
          <option value="hourly">Hourly</option>
          <option value="daily">Daily</option>
          <option value="weekly">Weekly</option>
          <option value="monthly">Monthly</option>
        </select>
      </div>

      <div
        v-if="frequency === 'hourly'"
        class="helper-row"
      >
        <label class="helper-label">Every</label>
        <input
          v-model.number="hourlyInterval"
          type="number"
          min="1"
          max="23"
          class="input helper-input helper-input-narrow"
        />
        <span class="helper-suffix">hours</span>
      </div>

      <template v-if="frequency !== 'hourly'">
        <div class="helper-row">
          <label class="helper-label">Time</label>
          <div class="time-picker">
            <select
              v-model.number="timeHour"
              class="input helper-select time-select"
            >
              <option
                v-for="h in hourOptions"
                :key="h"
                :value="h"
              >
                {{ pad(h) }}
              </option>
            </select>
            <span class="time-sep">:</span>
            <select
              v-model.number="timeMinute"
              class="input helper-select time-select"
            >
              <option
                v-for="m in minuteOptions"
                :key="m"
                :value="m"
              >
                {{ pad(m) }}
              </option>
            </select>
          </div>
        </div>
      </template>

      <div
        v-if="frequency === 'weekly'"
        class="helper-row"
      >
        <label class="helper-label">Days</label>
        <div class="day-picker">
          <button
            v-for="d in dayLabels"
            :key="d.value"
            type="button"
            class="day-btn"
            :class="{ selected: selectedDays.includes(d.value) }"
            @click="toggleDay(d.value)"
          >
            {{ d.short }}
          </button>
        </div>
      </div>

      <div
        v-if="frequency === 'monthly'"
        class="helper-row"
      >
        <label class="helper-label">Day</label>
        <input
          v-model.number="monthDay"
          type="number"
          min="1"
          max="31"
          class="input helper-input helper-input-narrow"
        />
      </div>

      <div class="helper-apply-row">
        <code class="helper-preview">{{ helperExpression }}</code>
        <button
          type="button"
          class="helper-apply-btn"
          :disabled="!canApply"
          @click="applyHelper"
        >
          Apply
        </button>
      </div>
    </div>

    <!-- Preview -->
    <div
      v-if="!validationError && modelValue.trim()"
      class="cron-preview"
    >
      <span
        v-if="humanDescription"
        class="cron-description"
      >
        {{ humanDescription }}
      </span>
      <div
        v-if="nextRuns.length > 0"
        class="next-runs"
      >
        <span class="next-runs-label">Next:</span>
        <span
          v-for="(run, i) in nextRuns"
          :key="i"
          class="next-run"
        >
          {{ run }}<template v-if="i < nextRuns.length - 1">,</template>
        </span>
      </div>
    </div>
  </div>
</template>

<style scoped>
.cron-builder {
  display: flex;
  flex-direction: column;
  gap: var(--space-3);
}

.cron-input-row {
  display: flex;
  gap: var(--space-4);
  align-items: center;
}

.cron-input {
  flex: 1;
  font-family: var(--mono);
  font-size: var(--fs-base);
  letter-spacing: 0.03em;
  background: var(--bg-field);
  border: 1px solid transparent;
  border-radius: var(--radius-sm);
  color: var(--text-primary);
  padding: var(--space-4) var(--space-5);
  box-sizing: border-box;
  transition: border-color var(--duration-base);
}

.cron-input:focus {
  outline: none;
  border-color: var(--accent);
}

.helper-toggle {
  padding: var(--space-4) var(--space-5);
  border: 1px solid var(--border);
  border-radius: var(--radius-sm);
  background: transparent;
  color: var(--text-secondary);
  font-size: var(--fs-sm);
  font-weight: 500;
  cursor: pointer;
  white-space: nowrap;
  transition:
    background var(--duration-base),
    border-color var(--duration-base),
    color var(--duration-base);
}

.helper-toggle:hover {
  background: var(--bg-hover);
  color: var(--text-primary);
}

.helper-toggle.active {
  background: var(--bg-hover);
  border-color: var(--accent);
  color: var(--accent);
}

.cron-hint {
  font-size: var(--fs-xs);
  color: var(--text-muted);
}

.cron-error {
  font-size: var(--fs-xs);
  color: var(--danger);
}

.helper-panel {
  margin-top: var(--space-3);
  padding: var(--space-5);
  background: var(--bg-card);
  border: 1px solid var(--border);
  border-radius: var(--radius-sm);
  display: flex;
  flex-direction: column;
  gap: var(--space-4);
}

.helper-row {
  display: flex;
  align-items: center;
  gap: var(--space-4);
}

.helper-label {
  font-size: var(--fs-xs);
  font-weight: 600;
  color: var(--text-secondary);
  min-width: 5rem;
  flex-shrink: 0;
}

.helper-select {
  background: var(--bg-field);
  border: 1px solid transparent;
  border-radius: var(--radius-sm);
  color: var(--text-primary);
  padding: var(--space-3) var(--space-4);
  font-size: var(--fs-sm);
}

.helper-select:focus {
  outline: none;
  border-color: var(--accent);
}

.helper-input {
  background: var(--bg-field);
  border: 1px solid transparent;
  border-radius: var(--radius-sm);
  color: var(--text-primary);
  padding: var(--space-3) var(--space-4);
  font-size: var(--fs-sm);
}

.helper-input:focus {
  outline: none;
  border-color: var(--accent);
}

.helper-input-narrow {
  width: 4rem;
}

.helper-suffix {
  font-size: var(--fs-xs);
  color: var(--text-muted);
}

.time-picker {
  display: flex;
  align-items: center;
  gap: var(--space-2);
}

.time-select {
  width: auto;
  min-width: 3.5rem;
}

.time-sep {
  font-weight: 700;
  color: var(--text-muted);
}

.day-picker {
  display: flex;
  gap: var(--space-2);
  flex-wrap: wrap;
}

.day-btn {
  padding: var(--space-2) var(--space-4);
  border: 1px solid var(--border);
  border-radius: var(--radius-sm);
  background: transparent;
  color: var(--text-secondary);
  font-size: var(--fs-xs);
  font-weight: 600;
  cursor: pointer;
  transition:
    background var(--duration-base),
    border-color var(--duration-base),
    color var(--duration-base);
}

.day-btn.selected {
  background: var(--accent);
  border-color: var(--accent);
  color: var(--text-on-accent);
}

.day-btn:not(.selected):hover {
  border-color: var(--accent);
  color: var(--accent);
}

.helper-apply-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  padding-top: var(--space-4);
  border-top: 1px solid var(--border);
}

.helper-preview {
  font-family: var(--mono);
  font-size: var(--fs-sm);
  color: var(--accent);
  background: transparent;
}

.helper-apply-btn {
  padding: var(--space-2) var(--space-5);
  border: none;
  border-radius: var(--radius-sm);
  background: var(--accent);
  color: var(--text-on-accent);
  font-size: var(--fs-xs);
  font-weight: 600;
  cursor: pointer;
  transition: background var(--duration-base);
}

.helper-apply-btn:hover:not(:disabled) {
  background: var(--accent-hover);
}

.helper-apply-btn:disabled {
  opacity: 0.5;
  cursor: not-allowed;
}

.cron-preview {
  margin-top: var(--space-2);
  padding: var(--space-3) 0 0;
  display: flex;
  flex-direction: column;
  gap: var(--space-2);
}

.cron-description {
  font-size: var(--fs-xs);
  color: var(--text-primary);
  font-weight: 600;
}

.next-runs {
  display: flex;
  flex-wrap: wrap;
  align-items: baseline;
  gap: var(--space-2);
  font-size: var(--fs-xs);
  color: var(--text-muted);
}

.next-runs-label {
  font-weight: 600;
  text-transform: uppercase;
  letter-spacing: 0.04em;
}

.next-run {
  color: var(--text-secondary);
}
</style>
