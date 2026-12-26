<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { computed } from 'vue'
import { useRoute } from 'vue-router'
import FileSourcesGroup from './FileSourcesGroup.vue'
import ShellScript from './ShellScript.vue'
import { parseFileChangePatterns } from '../utils/fileChangePatterns'
import { humanizeTimeout } from '../utils/duration'
import { commandPreview } from '../utils/hookCommands'
import type { HookCommand } from '../types/generated'

/**
 * The read-only face of `FileSourcesEditor`: a file set's paths, excludes,
 * file change patterns and commands, as a host or a schedule has saved them.
 * Each part is a row that shows its values in one line and opens to all of them.
 * The commands start open under `?open=commands`, where a failed one leads.
 */
const props = withDefaults(
  defineProps<{
    paths: readonly string[]
    excludes: readonly string[]
    includes: readonly string[]
    fileChangePatternsRaw: string
    preCommands: readonly HookCommand[]
    postCommands: readonly HookCommand[]
    /** What a command without its own timeout runs under, in words. */
    inheritedTimeout?: string
  }>(),
  { inheritedTimeout: "the schedule's hook command timeout" },
)

function isCommands(value: unknown): value is 'commands' {
  return value === 'commands'
}

const route = useRoute()
const commandsOpen = computed<boolean>(() => isCommands(route.query.open))

const fileChangePatterns = computed(() => parseFileChangePatterns(props.fileChangePatternsRaw))

function timeoutLabel(cmd: HookCommand): string {
  return cmd.timeout_seconds === null
    ? `Timeout: ${props.inheritedTimeout}`
    : `Timeout: ${humanizeTimeout(cmd.timeout_seconds)}`
}
</script>

<template>
  <div class="flush-rows">
    <FileSourcesGroup
      v-if="$slots.paths"
      title="Backup paths"
    >
      <slot name="paths" />
    </FileSourcesGroup>
    <FileSourcesGroup
      v-else
      title="Backup paths"
      :values="paths"
    >
      <div class="paths-list paths-list--plain">
        <code
          v-for="(p, idx) in paths"
          :key="idx"
          class="path-item mono"
          >{{ p }}</code
        >
      </div>
    </FileSourcesGroup>
    <FileSourcesGroup
      title="Exclude patterns"
      :values="excludes"
    >
      <div class="paths-list paths-list--plain">
        <code
          v-for="(p, idx) in excludes"
          :key="idx"
          class="path-item mono"
          >{{ p }}</code
        >
      </div>
    </FileSourcesGroup>
    <FileSourcesGroup
      title="Include patterns"
      :values="includes"
    >
      <div class="paths-list paths-list--plain">
        <code
          v-for="(p, idx) in includes"
          :key="idx"
          class="path-item mono"
          >{{ p }}</code
        >
      </div>
    </FileSourcesGroup>
    <FileSourcesGroup
      title="File change patterns"
      :values="fileChangePatterns.map((p) => p.path)"
    >
      <div class="paths-list paths-list--plain">
        <code
          v-for="(p, idx) in fileChangePatterns"
          :key="idx"
          class="path-item mono"
        >
          {{ p.path }} <span class="fcp-action-badge">{{ p.action }}</span>
        </code>
      </div>
    </FileSourcesGroup>
    <FileSourcesGroup
      title="Pre-backup commands"
      :values="preCommands.map((c) => commandPreview(c.command))"
      :start-open="commandsOpen"
    >
      <div class="cmd-view-list">
        <div
          v-for="(cmd, idx) in preCommands"
          :key="idx"
          class="cmd-view-entry"
        >
          <ShellScript :source="cmd.command" />
          <span class="field-hint">{{ timeoutLabel(cmd) }}</span>
        </div>
      </div>
    </FileSourcesGroup>
    <FileSourcesGroup
      title="Post-backup commands"
      :values="postCommands.map((c) => commandPreview(c.command))"
      :start-open="commandsOpen"
    >
      <div class="cmd-view-list">
        <div
          v-for="(cmd, idx) in postCommands"
          :key="idx"
          class="cmd-view-entry"
        >
          <ShellScript :source="cmd.command" />
          <span class="field-hint">{{ timeoutLabel(cmd) }}</span>
        </div>
      </div>
    </FileSourcesGroup>
  </div>
</template>

<style scoped>
.cmd-view-list {
  display: flex;
  flex-direction: column;
  gap: var(--space-5);
}

.cmd-view-entry {
  display: flex;
  flex-direction: column;
  gap: var(--space-2);
}

.fcp-action-badge {
  font-family: var(--font-sans);
  font-size: var(--fs-2xs);
  font-weight: 600;
  color: var(--text-muted);
  text-transform: uppercase;
  letter-spacing: 0.04em;
}
</style>
