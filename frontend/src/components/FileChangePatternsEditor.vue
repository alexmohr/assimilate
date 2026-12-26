<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { ref, watch } from 'vue'
import { X } from '@lucide/vue'
import {
  FileChangeAction,
  parseFileChangePatterns,
  serializeFileChangePatterns,
  type FileChangePatternRow,
} from '../utils/fileChangePatterns'
import HelpHint from './HelpHint.vue'

const props = defineProps<{
  modelValue: string
  placeholder?: string
}>()

const emit = defineEmits<{
  'update:modelValue': [value: string]
}>()

const rows = ref<FileChangePatternRow[]>(parseFileChangePatterns(props.modelValue))

let syncing = false

watch(
  () => props.modelValue,
  (raw) => {
    // Our own emit echoing back through v-model: re-parsing it would drop
    // rows that serialize to nothing (e.g. a freshly added empty row).
    if (syncing || raw === serializeFileChangePatterns(rows.value)) return
    syncing = true
    rows.value = parseFileChangePatterns(raw)
    syncing = false
  },
)

watch(
  rows,
  (value) => {
    if (syncing) return
    syncing = true
    emit('update:modelValue', serializeFileChangePatterns(value))
    syncing = false
  },
  { deep: true },
)

function addRow(): void {
  rows.value = [...rows.value, { path: '', action: FileChangeAction.Warn }]
}

function removeRow(index: number): void {
  const next = [...rows.value]
  next.splice(index, 1)
  rows.value = next
}
</script>

<template>
  <div class="fcp-editor">
    <div
      v-for="(row, index) in rows"
      :key="index"
      class="fcp-row"
    >
      <input
        v-model="row.path"
        type="text"
        class="input fcp-input"
        :placeholder="
          props.placeholder ?? 'Glob against warning text, e.g. /etc/config* or /data/wal/**'
        "
        spellcheck="false"
      />
      <select
        v-model="row.action"
        class="input fcp-input fcp-select"
      >
        <option :value="FileChangeAction.Warn">warn</option>
        <option :value="FileChangeAction.Ignore">ignore</option>
        <option :value="FileChangeAction.Fatal">fatal</option>
      </select>
      <button
        class="btn btn-sm btn-danger btn-danger--quiet"
        title="Remove"
        aria-label="Remove pattern"
        @click="removeRow(index)"
      >
        <X :size="14" />
      </button>
    </div>
    <div class="fcp-footer">
      <button
        class="btn btn-sm btn-ghost"
        @click="addRow()"
      >
        + Add pattern
      </button>
      <HelpHint label="file change patterns">
        <slot name="hint">
          Glob patterns matched against the full warning message, with actions:
          <code>ignore</code> (no warning), <code>warn</code> (default, current behavior),
          <code>fatal</code> (fail backup). A bare path will not match - the message continues past
          it with <code>: file changed while we backed it up</code>, so end the pattern with
          <code>*</code>, e.g. <code>/etc/config*</code>. <code>*</code> does not match
          <code>/</code> - to cover every file under a directory, end the pattern with
          <code>**</code>, e.g. <code>/data/wal/**</code>. Unconfigured files still produce
          warnings.
        </slot>
      </HelpHint>
    </div>
  </div>
</template>

<style scoped>
.fcp-editor {
  display: flex;
  flex-direction: column;
  gap: var(--space-4);
}

.fcp-footer {
  display: flex;
  align-items: center;
  gap: var(--space-4);
}

.fcp-row {
  display: flex;
  gap: var(--space-4);
  align-items: center;
}

.fcp-input {
  padding: var(--space-4) var(--space-5);
  background: var(--bg-field);
  border: 1px solid transparent;
  border-radius: var(--radius-sm);
  color: var(--text-primary);
  font-size: var(--fs-base);
  outline: none;
  transition: border-color var(--duration-base);
  box-sizing: border-box;
}

.fcp-input:focus {
  border-color: var(--accent);
}

.fcp-row .fcp-input:first-child {
  flex: 1;
  width: auto;
  min-width: 0;
}

.fcp-select {
  width: auto;
  min-width: 6rem;
  flex-shrink: 0;
}

.fcp-row .btn {
  flex-shrink: 0;
}
</style>
