<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { computed, nextTick, ref, useId, watch } from 'vue'
import { ArrowDown, ArrowUp, ChevronDown, GripVertical } from '@lucide/vue'
import DurationInput from './DurationInput.vue'
import { TIMEOUT_UNITS, humanizeTimeout } from '../utils/duration'
import {
  MAX_HOOK_COMMAND_TIMEOUT_SECONDS,
  commandPreview,
  sameCommands,
} from '../utils/hookCommands'
import { fieldRows } from '../utils/fieldRows'
import { useDragReorder } from '../composables/useDragReorder'
import type { HookCommand } from '../types/generated'

/**
 * A list of hook commands, each its own resizable multi-line field with its
 * own optional timeout. One command's contents used to be one line in a single
 * shared textarea, which made a real multi-statement script unreadable and
 * impossible to write. A command is still just a shell string executed via
 * `sh -c`, so a list entry may itself contain newlines - it is a whole script,
 * not a line.
 *
 * Each command is one line until opened, and the list runs top to bottom, so
 * its rows can be put in another order: by dragging, or with the arrows, which
 * also work by keyboard and on a phone.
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
  open: boolean
}

// A plain counter rather than crypto.randomUUID(): the id only needs to be
// unique among sibling rows for Vue's :key, not globally or cryptographically
// random, and randomUUID is restricted to secure contexts (HTTPS/localhost) -
// this app documents plain-HTTP deployment as supported
// (ASSIMILATE_SECURE_COOKIES=false, docker-compose's unencrypted :8080),
// where randomUUID is undefined and would throw on every mount.
let nextRowId = 0

function makeRow(command: HookCommand, open: boolean): CommandRow {
  return {
    id: nextRowId++,
    value: command.command,
    timeoutSeconds: command.timeout_seconds,
    open,
  }
}

function toCommand(row: CommandRow): HookCommand {
  return { command: row.value, timeout_seconds: row.timeoutSeconds }
}

// Keyed on a stable per-row id rather than array index: with an index key,
// removing a row from the middle/start makes Vue reuse DOM nodes by
// position, force-patching the wrong textarea's content (and stealing focus
// from whichever one the user was actually editing).
const rows = ref<CommandRow[]>(
  // A lone command has nothing to tell it apart from, so it needs no folding.
  commands.value.map((command) => makeRow(command, commands.value.length === 1)),
)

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
  if (sameCommands(value, rows.value.map(toCommand))) return
  rows.value = value.map((command, index) => {
    const existing = rows.value[index]
    const unchanged =
      existing !== undefined &&
      existing.value === command.command &&
      Object.is(existing.timeoutSeconds, command.timeout_seconds)
    return unchanged ? existing : makeRow(command, existing?.open ?? false)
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
    if (sameCommands(next, commands.value)) return
    commands.value = next
  },
  { deep: true },
)

function addCommand(): void {
  rows.value = [...rows.value, makeRow({ command: '', timeout_seconds: null }, true)]
}

function removeCommand(index: number): void {
  const next = [...rows.value]
  next.splice(index, 1)
  rows.value = next
}

const list = ref<HTMLElement | null>(null)

function rowElements(): HTMLElement[] {
  return Array.from(list.value?.querySelectorAll<HTMLElement>('.cmd-list-row') ?? [])
}

function move(index: number, by: -1 | 1): void {
  const next = [...rows.value]
  const [row] = next.splice(index, 1)
  next.splice(index + by, 0, row)
  rows.value = next
}

/** Moves a command and keeps the focus on its arrow, so it can be moved again. */
async function moveByButton(index: number, by: -1 | 1): Promise<void> {
  move(index, by)
  await nextTick()
  const [up, down] = rowElements()[index + by].querySelectorAll<HTMLButtonElement>('.order-btn')
  const [same, other] = by === -1 ? [up, down] : [down, up]
  // At the end of the list that arrow is off, and the other one takes over.
  const target = same.disabled ? other : same
  target.focus()
}

const { dragging, startDrag } = useDragReorder<number>({
  rows: rowElements,
  indexOf: (id) => rows.value.findIndex((row) => row.id === id),
  move,
})

function sizeLabel(script: string): string {
  const lines = script.split('\n').length
  return `${lines} ${lines === 1 ? 'line' : 'lines'}`
}

function timeoutLabel(seconds: number | null): string {
  if (seconds === null) return 'Default timeout'
  return Number.isNaN(seconds) ? 'Invalid timeout' : `Max ${humanizeTimeout(seconds)}`
}

const idPrefix = useId()

/** The picker's 0 is "Schedule default", stored as `null`: inherit, not "no timeout". */
function updateTimeout(row: CommandRow, seconds: number): void {
  row.timeoutSeconds = seconds === 0 ? null : seconds
}

const inheritedText = computed<string | null>(() =>
  props.defaultTimeoutSeconds
    ? `The schedule default is ${humanizeTimeout(props.defaultTimeoutSeconds)}.`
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
      v-if="rows.length > 0"
      ref="list"
      class="cmd-list"
    >
      <div
        v-for="(row, index) in rows"
        :key="row.id"
        class="cmd-list-row"
        :class="{ 'cmd-list-row--dragging': dragging === row.id }"
      >
        <div class="cmd-list-head">
          <!-- For the pointer only: the arrows do the same by keyboard. -->
          <span
            v-if="rows.length > 1"
            class="cmd-list-grip"
            title="Drag to reorder"
            aria-hidden="true"
            @pointerdown="startDrag($event, row.id)"
          >
            <GripVertical :size="14" />
          </span>
          <button
            type="button"
            class="cmd-list-toggle"
            :aria-expanded="row.open"
            @click="row.open = !row.open"
          >
            <ChevronDown
              :size="14"
              class="cmd-list-chevron"
              :class="{ 'cmd-list-chevron--open': row.open }"
            />
            <span class="cmd-list-meta">{{ index + 1 }}</span>
            <span class="cmd-list-preview">{{ commandPreview(row.value) || 'New command' }}</span>
            <span class="cmd-list-meta cmd-list-meta--wide">{{ sizeLabel(row.value) }}</span>
            <span class="cmd-list-meta cmd-list-meta--wide">{{
              timeoutLabel(row.timeoutSeconds)
            }}</span>
          </button>
          <span
            v-if="rows.length > 1"
            class="cmd-list-order"
          >
            <button
              type="button"
              class="order-btn"
              :disabled="index === 0"
              title="Move up"
              :aria-label="`Move ${props.ariaLabel ?? 'command'} ${index + 1} up`"
              @click="moveByButton(index, -1)"
            >
              <ArrowUp :size="12" />
            </button>
            <button
              type="button"
              class="order-btn"
              :disabled="index === rows.length - 1"
              title="Move down"
              :aria-label="`Move ${props.ariaLabel ?? 'command'} ${index + 1} down`"
              @click="moveByButton(index, 1)"
            >
              <ArrowDown :size="12" />
            </button>
          </span>
        </div>
        <div
          v-show="row.open"
          class="cmd-list-body"
        >
          <textarea
            v-model="row.value"
            class="input cmd-list-script"
            :placeholder="placeholder ?? 'e.g. systemctl stop myapp'"
            :aria-label="props.ariaLabel ? `${props.ariaLabel} ${index + 1}` : undefined"
            spellcheck="false"
            :rows="fieldRows(row.value)"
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
            <button
              type="button"
              class="btn btn-sm btn-danger btn-danger--quiet cmd-list-remove"
              :title="`Remove ${props.ariaLabel ?? 'command'} ${index + 1}`"
              :aria-label="`Remove ${props.ariaLabel ?? 'command'} ${index + 1}`"
              @click="removeCommand(index)"
            >
              Remove command
            </button>
          </div>
        </div>
      </div>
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
  align-items: flex-start;
  gap: var(--space-5);
}

.cmd-list {
  width: 100%;
  border: 1px solid var(--border);
  border-radius: var(--radius-sm);
  overflow: clip;
}

.cmd-list-row + .cmd-list-row {
  border-top: 1px solid var(--border);
}

.cmd-list-row--dragging {
  background: var(--bg-hover);
}

.cmd-list-head {
  display: flex;
  align-items: center;
  padding-right: var(--space-4);
}

.cmd-list-grip {
  flex: none;
  display: flex;
  padding: var(--space-5) 0 var(--space-5) var(--space-4);
  color: var(--text-muted);
  cursor: grab;
  touch-action: none;
}

.cmd-list-grip:hover {
  color: var(--text-primary);
}

.cmd-list-row--dragging .cmd-list-grip {
  cursor: grabbing;
}

.cmd-list-toggle {
  flex: 1;
  min-width: 0;
  min-height: 2.75rem;
  display: flex;
  align-items: center;
  gap: var(--space-4);
  padding: var(--space-4) var(--space-5);
  border: none;
  background: none;
  color: var(--text-primary);
  font: inherit;
  text-align: left;
  cursor: pointer;
}

.cmd-list-toggle:hover {
  background: var(--bg-hover);
}

.cmd-list-chevron {
  flex: none;
  color: var(--text-muted);
  transform: rotate(-90deg);
  transition: transform var(--duration-base);
}

.cmd-list-chevron--open {
  transform: none;
}

.cmd-list-preview {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  font-family: var(--mono);
  font-size: var(--fs-sm);
}

.cmd-list-meta {
  flex: none;
  color: var(--text-secondary);
  font-size: var(--fs-sm);
}

.cmd-list-order {
  flex: none;
  display: flex;
  gap: var(--space-2);
}

.cmd-list-body {
  display: flex;
  flex-direction: column;
  gap: var(--space-4);
  padding: 0 var(--space-5) var(--space-5);
}

.cmd-list-script {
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

.cmd-list-remove {
  margin-left: auto;
}

/* The name of the command needs the room; the arrows reorder it. */
@media (max-width: 640px) {
  .cmd-list-meta--wide,
  .cmd-list-grip {
    display: none;
  }

  .cmd-list-order .order-btn {
    padding: var(--space-5);
  }
}
</style>
