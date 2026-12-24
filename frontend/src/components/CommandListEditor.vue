<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { computed, ref, useId, watch } from 'vue'
import { X } from '@lucide/vue'
import DurationInput from './DurationInput.vue'
import { describeDuration } from '../utils/duration'
import { MAX_HOOK_COMMAND_TIMEOUT_SECONDS } from '../utils/hookCommands'
import type { HookCommand } from '../types/generated'

/**
 * A list of hook commands, each its own resizable multi-line field with its
 * own optional timeout. One command's contents used to be one line in a single
 * shared textarea, which made a real multi-statement script unreadable and
 * impossible to write. A command is still just a shell string executed via
 * `sh -c`, so a list entry may itself contain newlines - it is a whole script,
 * not a line.
 *
 * The timeout is per command because the alternative - one budget for every
 * hook on the schedule - has to be set for the slowest of them, which leaves a
 * genuinely stuck `systemctl stop` sitting for as long as a hypervisor dump
 * legitimately needs.
 */
const props = defineProps<{
  placeholder?: string
  /** Accessible name applied to every row's field, since a single `<label
   * for>` can't target a variable-length list of textareas. */
  ariaLabel?: string
  /** The schedule's hook timeout, named beside a command that inherits it.
   * Absent where the commands are an agent's defaults, which have no one
   * schedule to inherit from. */
  defaultTimeoutSeconds?: number
  /** Refuses new commands, for hosts whose policy turns hooks off; existing ones can still be removed. */
  addDisabled?: boolean
}>()

const commands = defineModel<HookCommand[]>({ required: true })

interface CommandRow {
  id: number
  value: string
  timeoutSeconds: number | null
}

// A plain counter rather than crypto.randomUUID(): the id only needs to be
// unique among sibling rows for Vue's :key, not globally or cryptographically
// random, and randomUUID is restricted to secure contexts (HTTPS/localhost) -
// this app documents plain-HTTP deployment as supported
// (ASSIMILATE_SECURE_COOKIES=false, docker-compose's unencrypted :8080),
// where randomUUID is undefined and would throw on every mount.
let nextRowId = 0

function makeRow(command: HookCommand): CommandRow {
  return { id: nextRowId++, value: command.command, timeoutSeconds: command.timeout_seconds }
}

function toCommand(row: CommandRow): HookCommand {
  return { command: row.value, timeout_seconds: row.timeoutSeconds }
}

// Keyed on a stable per-row id rather than array index: with an index key,
// removing a row from the middle/start makes Vue reuse DOM nodes by
// position, force-patching the wrong textarea's content (and stealing focus
// from whichever one the user was actually editing).
const rows = ref<CommandRow[]>(commands.value.map(makeRow))

function sameContent(a: HookCommand[], b: HookCommand[]): boolean {
  return (
    a.length === b.length &&
    a.every(
      (command, index) =>
        command.command === b[index].command &&
        // An invalid timeout is NaN, which `===` never matches with itself.
        Object.is(command.timeout_seconds, b[index].timeout_seconds),
    )
  )
}

// Regenerating `rows` from `commands` always mints fresh row ids, which the
// deep watch below then sees as a change and re-emits - since an emitted
// array is never referentially equal to the array `commands` held before,
// that would otherwise loop forever. Comparing content first means an emit
// that just echoes `rows`' own current values is a no-op here, and only a
// genuinely different incoming list (e.g. switching to another schedule)
// regenerates rows.
//
// Reusing the existing row wherever its value is unchanged (rather than
// mapping every incoming value through makeRow) matters even when only one
// entry actually differs: minting a fresh id for every row - not just the
// changed one - would destroy and recreate the DOM node for every untouched
// row too, the same DOM-identity/focus-loss problem the stable per-row id
// was introduced to prevent in the first place.
watch(commands, (value) => {
  if (sameContent(value, rows.value.map(toCommand))) return
  rows.value = value.map((command, index) => {
    const existing = rows.value[index]
    const unchanged =
      existing !== undefined &&
      existing.value === command.command &&
      Object.is(existing.timeoutSeconds, command.timeout_seconds)
    return unchanged ? existing : makeRow(command)
  })
})

// Guarded the same way as the watcher above: when `rows` was just
// regenerated from an incoming `commands` change, this deep watch still
// fires (the row objects are new), and mapping it straight back out would
// re-emit a referentially-new but content-identical array on every external
// reassignment. Comparing content first makes that echo a no-op.
watch(
  rows,
  (value) => {
    const next = value.map(toCommand)
    if (sameContent(next, commands.value)) return
    commands.value = next
  },
  { deep: true },
)

function addCommand(): void {
  rows.value = [...rows.value, makeRow({ command: '', timeout_seconds: null })]
}

function removeCommand(index: number): void {
  const next = [...rows.value]
  next.splice(index, 1)
  rows.value = next
}

const TIMEOUT_UNITS = ['seconds', 'minutes', 'hours'] as const

const idPrefix = useId()

/** The picker's 0 is "Schedule default", stored as `null`: inherit, not "no timeout". */
function updateTimeout(row: CommandRow, seconds: number): void {
  row.timeoutSeconds = seconds === 0 ? null : seconds
}

const inheritedText = computed<string | null>(() =>
  props.defaultTimeoutSeconds
    ? `The schedule default is ${describeDuration(props.defaultTimeoutSeconds, 'seconds', TIMEOUT_UNITS)}.`
    : null,
)
</script>

<template>
  <div class="cmd-list-editor">
    <!-- With no rows, the old single shared textarea's placeholder was still
         visible; a still-empty list here would otherwise show no guidance at
         all until "+ Add command" is clicked. -->
    <p
      v-if="rows.length === 0"
      class="field-hint"
    >
      {{ placeholder ?? 'e.g. systemctl stop myapp' }}
    </p>
    <div
      v-for="(row, index) in rows"
      :key="row.id"
      class="cmd-list-row"
    >
      <div class="cmd-list-body">
        <textarea
          v-model="row.value"
          class="input cmd-list-script"
          :placeholder="placeholder ?? 'e.g. systemctl stop myapp'"
          :aria-label="props.ariaLabel ? `${props.ariaLabel} ${index + 1}` : undefined"
          spellcheck="false"
          rows="1"
        />
        <div class="cmd-list-timeout">
          <span class="field-hint">Timeout</span>
          <DurationInput
            :id="`${idPrefix}-timeout-${row.id}`"
            :model-value="row.timeoutSeconds ?? 0"
            :label="`${props.ariaLabel ?? 'Command'} ${index + 1} timeout`"
            base-unit="seconds"
            :units="TIMEOUT_UNITS"
            :min="1"
            :max="MAX_HOOK_COMMAND_TIMEOUT_SECONDS"
            zero="default"
            @update:model-value="(seconds: number) => updateTimeout(row, seconds)"
          />
          <span
            v-if="row.timeoutSeconds === null && inheritedText"
            class="field-hint"
            >{{ inheritedText }}</span
          >
        </div>
      </div>
      <button
        type="button"
        class="btn btn-sm btn-danger"
        :title="`Remove ${props.ariaLabel ?? 'command'} ${index + 1}`"
        :aria-label="`Remove ${props.ariaLabel ?? 'command'} ${index + 1}`"
        @click="removeCommand(index)"
      >
        <X :size="14" />
      </button>
    </div>
    <button
      type="button"
      class="btn btn-sm btn-ghost"
      :aria-label="props.ariaLabel ? `+ Add command (${props.ariaLabel})` : undefined"
      :disabled="props.addDisabled"
      @click="addCommand()"
    >
      + Add command
    </button>
  </div>
</template>

<style scoped>
.cmd-list-editor {
  display: flex;
  flex-direction: column;
  gap: var(--space-4);
}

.cmd-list-row {
  display: flex;
  gap: var(--space-4);
  align-items: flex-start;
}

.cmd-list-body {
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
  gap: var(--space-2);
}

.cmd-list-script {
  min-height: 60px;
  resize: vertical;
  font-family: var(--mono);
  font-size: var(--fs-sm);
  line-height: 1.5;
}

.cmd-list-timeout {
  display: flex;
  align-items: center;
  gap: var(--space-3);
  flex-wrap: wrap;
}

.cmd-list-row .btn {
  flex-shrink: 0;
  margin-top: var(--space-1);
}
</style>
