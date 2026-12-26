<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { computed, useSlots } from 'vue'
import { Info, TriangleAlert } from '@lucide/vue'
import BaseDisclosure from './BaseDisclosure.vue'
import CommandListEditor from './CommandListEditor.vue'
import FileChangePatternsEditor from './FileChangePatternsEditor.vue'
import {
  HOOKS_DIR,
  hookCommandWarnings,
  hookRestrictions,
  sourceWarnings,
  type HostHookTarget,
} from '../utils/hostPolicy'
import { parseFileChangePatterns } from '../utils/fileChangePatterns'
import { commandPreview } from '../utils/hookCommands'
import { fieldRows } from '../utils/fieldRows'
import { moveIncludeToPaths, unreachedIncludes } from '../utils/includePatterns'
import { parseLines, parsePatternLines } from '../utils/validation'
import type { FilePart, OpenFileParts } from '../types/fileSet'
import type { HookCommand } from '../types/generated'

/**
 * What a backup reads as files: paths, excludes (with optional include
 * exceptions), file change patterns, and the commands that run around it.
 *
 * One form for both places that define a file set: a host's Sources › Files,
 * and a schedule that sets its own files instead of taking each host's. They
 * mean the same thing, so they look and behave the same. It keeps the rows of
 * the read-only `FileSourcesView`, each opening to its field in place, so
 * starting to edit does not turn the section into another page. Textareas hold one
 * entry per line; the caller parses them.
 */
const props = withDefaults(
  defineProps<{
    /** Prefix for element ids, so two editors on one page do not clash. */
    idPrefix: string
    /** The timeout a command without its own inherits, shown in its placeholder. */
    defaultTimeoutSeconds?: number
    /**
     * The hosts the commands run on, with the policy each reported, so the
     * form can say which refuse commands or run only their own scripts.
     */
    hookTargets?: readonly HostHookTarget[]
    /** The parts that differ from what is saved, marked on their rows. */
    edited?: readonly FilePart[]
  }>(),
  { defaultTimeoutSeconds: undefined, hookTargets: () => [], edited: () => [] },
)

const slots = useSlots()

const paths = defineModel<string>('paths', { required: true })
const excludes = defineModel<string>('excludes', { required: true })
const includes = defineModel<string>('includes', { required: true })
const fileChangePatterns = defineModel<string>('fileChangePatterns', { required: true })
const preCommands = defineModel<HookCommand[]>('preCommands', { required: true })
const postCommands = defineModel<HookCommand[]>('postCommands', { required: true })
const openParts = defineModel<OpenFileParts>('openParts', { default: () => ({}) })

/** Nothing is backed up without paths, and paths split by host have no preview. */
const startsAtPaths = slots.paths !== undefined || paths.value.trim() === ''

function setOpen(part: FilePart, open: boolean | undefined): void {
  openParts.value = { ...openParts.value, [part]: open }
}

/** Include patterns that keep nothing, unless a caller splits the paths by host. */
const unreached = computed(() =>
  slots.paths ? [] : unreachedIncludes(includes.value, paths.value),
)

function moveToPaths(pattern: string, path: string): void {
  const moved = moveIncludeToPaths({ pattern, path }, includes.value, paths.value)
  includes.value = moved.includes
  paths.value = moved.paths
  setOpen('paths', true)
}

const hooks = computed(() => hookRestrictions(props.hookTargets))

function listHosts(hosts: readonly string[]): string {
  return hosts.join(', ')
}

/** Paths a host that backs up only some folders refuses. */
const pathWarnings = computed(() => sourceWarnings(paths.value.split('\n'), props.hookTargets))

const preWarnings = computed(() =>
  hookCommandWarnings(
    preCommands.value.map((c) => c.command),
    hooks.value.local,
  ),
)
const postWarnings = computed(() =>
  hookCommandWarnings(
    postCommands.value.map((c) => c.command),
    hooks.value.local,
  ),
)

interface PartHead {
  title: string
  flush: true
  open: boolean
  'onUpdate:open': (open: boolean | undefined) => void
  preview: string
  count: number | string | null
  badge: string | null
  badgeTone: 'warning' | 'danger' | 'info'
}

/** What needs a look inside a part, else whether it was changed, said while it is closed too. */
function partBadge(
  part: FilePart,
  warnings: number,
  invalid: boolean,
): Pick<PartHead, 'badge' | 'badgeTone'> {
  if (invalid) return { badge: 'Invalid timeout', badgeTone: 'danger' }
  if (warnings > 0)
    return { badge: `${warnings} ${warnings === 1 ? 'warning' : 'warnings'}`, badgeTone: 'warning' }
  return { badge: props.edited.includes(part) ? 'Edited' : null, badgeTone: 'info' }
}

function head(
  part: FilePart,
  title: string,
  values: readonly string[],
  warnings = 0,
  invalid = false,
): PartHead {
  return {
    title,
    flush: true,
    open: openParts.value[part] ?? (part === 'paths' && startsAtPaths),
    'onUpdate:open': (open) => setOpen(part, open),
    preview: values.filter((value) => value !== '').join(', '),
    count: values.length || 'None',
    ...partBadge(part, warnings, invalid),
  }
}

function commandsHead(
  part: 'preCommands' | 'postCommands',
  title: string,
  commands: readonly HookCommand[],
  warnings: number,
): PartHead {
  return head(
    part,
    title,
    commands.map((c) => commandPreview(c.command)),
    warnings,
    commands.some((c) => Number.isNaN(c.timeout_seconds)),
  )
}

/** The head of each part's row. Paths split by host fit no line, so that row only has a title. */
const heads = computed<Record<FilePart, PartHead>>(() => ({
  paths: slots.paths
    ? { ...head('paths', 'Backup paths', []), count: null }
    : head('paths', 'Backup paths', parseLines(paths.value), pathWarnings.value.length),
  excludes: head('excludes', 'Exclude patterns', parsePatternLines(excludes.value)),
  includes: head(
    'includes',
    'Include patterns',
    parsePatternLines(includes.value),
    unreached.value.length,
  ),
  fileChangePatterns: head(
    'fileChangePatterns',
    'File change patterns',
    parseFileChangePatterns(fileChangePatterns.value).map((pattern) => pattern.path),
  ),
  preCommands: commandsHead(
    'preCommands',
    'Pre-backup commands',
    preCommands.value,
    preWarnings.value.length,
  ),
  postCommands: commandsHead(
    'postCommands',
    'Post-backup commands',
    postCommands.value,
    postWarnings.value.length,
  ),
}))
</script>

<template>
  <div class="flush-rows">
    <BaseDisclosure
      v-bind="heads.paths"
      class="flush-row"
    >
      <div class="file-sources-field">
        <!-- A caller that splits paths by host swaps the textarea for its own fields. -->
        <slot name="paths">
          <label
            class="sr-only"
            :for="`${props.idPrefix}-paths`"
            >Backup paths</label
          >
          <p class="field-hint">Folders to back up, one per line.</p>
          <textarea
            :id="`${props.idPrefix}-paths`"
            v-model="paths"
            class="input file-sources-area"
            placeholder="Directories to back up, one per line"
            spellcheck="false"
            :rows="fieldRows(paths)"
          />
        </slot>
        <p
          v-for="warning in pathWarnings"
          :key="warning"
          class="field-hint state-warning"
          data-testid="source-outside-policy"
        >
          {{ warning }}
        </p>
      </div>
    </BaseDisclosure>
    <BaseDisclosure
      v-bind="heads.excludes"
      class="flush-row"
    >
      <div class="file-sources-field">
        <label
          class="sr-only"
          :for="`${props.idPrefix}-excludes`"
          >Exclude patterns</label
        >
        <p class="field-hint">
          Skips whatever matches, one pattern per line. Lines starting with # are comments.
        </p>
        <textarea
          :id="`${props.idPrefix}-excludes`"
          v-model="excludes"
          class="input file-sources-area"
          placeholder="e.g. *.cache&#10;*/__pycache__"
          spellcheck="false"
          :rows="fieldRows(excludes)"
        />
      </div>
    </BaseDisclosure>
    <BaseDisclosure
      v-bind="heads.includes"
      class="flush-row"
    >
      <div class="file-sources-field">
        <label
          class="sr-only"
          :for="`${props.idPrefix}-includes`"
          >Include patterns</label
        >
        <p class="field-hint">
          Checked first: a path matching one of these is backed up even if an exclude covers it.
        </p>
        <textarea
          :id="`${props.idPrefix}-includes`"
          v-model="includes"
          class="input file-sources-area"
          placeholder="Exceptions to the excludes, one per line&#10;e.g. /home/keep"
          spellcheck="false"
          :rows="fieldRows(includes)"
        />
        <div
          v-for="{ pattern, path } in unreached"
          :key="pattern"
          class="callout callout--warning file-sources-unreached"
          data-testid="include-outside-paths"
        >
          <TriangleAlert :size="16" />
          <p>
            <span class="mono">{{ pattern }}</span> is not inside any backup path, so it will not be
            backed up.
          </p>
          <button
            v-if="path !== null"
            type="button"
            class="btn btn-sm btn-warning-text"
            @click="moveToPaths(pattern, path)"
          >
            Move to backup paths
          </button>
        </div>
      </div>
    </BaseDisclosure>
    <BaseDisclosure
      v-bind="heads.fileChangePatterns"
      class="flush-row"
    >
      <div class="file-sources-field">
        <p class="field-hint">What to do when a file changes while it is backed up.</p>
        <FileChangePatternsEditor v-model="fileChangePatterns">
          <template #hint>
            Glob patterns matched against the full warning message, with actions:
            <code>ignore</code> (no warning), <code>warn</code> (default), <code>fatal</code> (fail
            backup). <code>*</code> does not match <code>/</code> - to cover every file under a
            directory, end the pattern with <code>**</code>, e.g. <code>/data/wal/**</code>.
          </template>
        </FileChangePatternsEditor>
      </div>
    </BaseDisclosure>

    <div
      v-if="hooks.off.length > 0 || hooks.local.length > 0"
      class="flush-row file-sources-notices"
    >
      <div
        v-if="hooks.off.length > 0"
        class="callout callout--warning"
        data-testid="hooks-off-notice"
      >
        <TriangleAlert :size="16" />
        <p>
          {{ listHosts(hooks.off) }} {{ hooks.off.length === 1 ? 'refuses' : 'refuse' }} hook
          commands: the host's policy turns them off, so any command here makes
          {{ hooks.off.length === 1 ? 'its' : 'their' }} backups fail.
          <template v-if="hooks.allOff">Remove the commands below.</template>
        </p>
      </div>
      <div
        v-for="target in hooks.local"
        :key="target.host"
        class="callout callout--info"
        data-testid="hooks-local-notice"
      >
        <Info :size="16" />
        <p>
          {{ target.host }} runs only scripts in <span class="mono">{{ HOOKS_DIR }}</span>{{
            target.scripts.length === 0 ? ', and has none there.' : ':'
          }}
          <span
            v-if="target.scripts.length > 0"
            class="mono"
            >{{ target.scripts.join(', ') }}.</span
          >
          Enter a script's name as the command.
        </p>
      </div>
    </div>

    <BaseDisclosure
      v-bind="heads.preCommands"
      class="flush-row"
    >
      <fieldset class="file-sources-cmds">
        <legend class="sr-only">Pre-backup commands</legend>
        <p class="field-hint">Run in order before the backup starts.</p>
        <CommandListEditor
          v-model="preCommands"
          :placeholder="hooks.local.length > 0 ? 'e.g. pre-backup.sh' : 'e.g. systemctl stop myapp'"
          aria-label="Pre-backup commands"
          :default-timeout-seconds="defaultTimeoutSeconds"
          :add-disabled="hooks.allOff"
        />
        <p
          v-for="warning in preWarnings"
          :key="warning"
          class="field-hint state-warning"
        >
          {{ warning }}
        </p>
      </fieldset>
    </BaseDisclosure>
    <BaseDisclosure
      v-bind="heads.postCommands"
      class="flush-row"
    >
      <fieldset class="file-sources-cmds">
        <legend class="sr-only">Post-backup commands</legend>
        <p class="field-hint">Run in order after a backup that succeeded.</p>
        <CommandListEditor
          v-model="postCommands"
          :placeholder="
            hooks.local.length > 0 ? 'e.g. post-backup.sh' : 'e.g. systemctl start myapp'
          "
          aria-label="Post-backup commands"
          :default-timeout-seconds="defaultTimeoutSeconds"
          :add-disabled="hooks.allOff"
        />
        <p
          v-for="warning in postWarnings"
          :key="warning"
          class="field-hint state-warning"
        >
          {{ warning }}
        </p>
      </fieldset>
    </BaseDisclosure>
  </div>
</template>

<style scoped>
.flush-row :deep(.disclosure-preview) {
  font-family: var(--mono);
}

.file-sources-field {
  display: flex;
  flex-direction: column;
  gap: var(--space-4);
  min-width: 0;
}

.file-sources-area {
  resize: vertical;
  font-family: var(--mono);
  font-size: var(--fs-sm);
  line-height: 1.5;
}

.file-sources-unreached {
  align-items: center;
  flex-wrap: wrap;
}

.file-sources-unreached > p {
  flex: 1 1 240px;
}

.file-sources-notices {
  display: flex;
  flex-direction: column;
  gap: var(--space-4);
  padding-block: var(--space-5);
}

/* A native fieldset/legend groups a command list's variable-length fields
   under one accessible name, since a single `<label for>` can't target more
   than one field. Reset to blend in: without `min-width: 0`, a fieldset's
   UA-default intrinsic sizing can force it wider than its container. */
.file-sources-cmds {
  display: flex;
  flex-direction: column;
  gap: var(--space-4);
  border: 0;
  margin: 0;
  padding: 0;
  min-width: 0;
}
</style>
