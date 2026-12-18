<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { computed } from 'vue'
import { Info, TriangleAlert } from '@lucide/vue'
import CommandListEditor from './CommandListEditor.vue'
import FileChangePatternsEditor from './FileChangePatternsEditor.vue'
import {
  HOOKS_DIR,
  hookCommandWarnings,
  hookRestrictions,
  sourceWarnings,
  type HostHookTarget,
} from '../utils/hostPolicy'
import type { HookCommand } from '../types/generated'

/**
 * What a backup reads as files: paths, excludes (with optional include
 * exceptions), file change patterns, and the commands that run around it.
 *
 * One form for both places that define a file set: a host's Sources › Files,
 * and a schedule that sets its own files instead of taking each host's. They
 * mean the same thing, so they look and behave the same. Textareas hold one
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
  }>(),
  { defaultTimeoutSeconds: undefined, hookTargets: () => [] },
)

const paths = defineModel<string>('paths', { required: true })
const excludes = defineModel<string>('excludes', { required: true })
const includes = defineModel<string>('includes', { required: true })
const fileChangePatterns = defineModel<string>('fileChangePatterns', { required: true })
const preCommands = defineModel<HookCommand[]>('preCommands', { required: true })
const postCommands = defineModel<HookCommand[]>('postCommands', { required: true })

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
</script>

<template>
  <div class="file-sources-editor">
    <div class="file-sources-field">
      <label
        class="group-label group-label--lg"
        :for="`${props.idPrefix}-paths`"
        >Backup paths</label
      >
      <!-- A caller that splits paths by host swaps the textarea for its own fields. -->
      <slot name="paths">
        <textarea
          :id="`${props.idPrefix}-paths`"
          v-model="paths"
          class="input file-sources-area"
          placeholder="Directories to back up, one per line"
          spellcheck="false"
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

    <div class="file-sources-field">
      <label
        class="group-label group-label--lg"
        :for="`${props.idPrefix}-excludes`"
        >Exclude patterns</label
      >
      <textarea
        :id="`${props.idPrefix}-excludes`"
        v-model="excludes"
        class="input file-sources-area"
        placeholder="Exclude patterns, one per line&#10;# Lines starting with # are comments&#10;e.g. *.cache&#10;*/__pycache__"
        spellcheck="false"
      />
    </div>

    <div class="file-sources-field">
      <label
        class="group-label group-label--lg"
        :for="`${props.idPrefix}-includes`"
        >Include patterns</label
      >
      <textarea
        :id="`${props.idPrefix}-includes`"
        v-model="includes"
        class="input file-sources-area"
        placeholder="Exceptions to the excludes, one per line&#10;e.g. /home/keep&#10;pp:/var/keep"
        spellcheck="false"
      />
      <span class="field-hint">
        Checked first: a path matching one of these is backed up even if an exclude covers it.
      </span>
    </div>

    <div class="file-sources-field">
      <span class="group-label group-label--lg">File change patterns</span>
      <FileChangePatternsEditor v-model="fileChangePatterns">
        <template #hint>
          Glob patterns matched against the full warning message, with actions:
          <code>ignore</code> (no warning), <code>warn</code> (default), <code>fatal</code> (fail
          backup). <code>*</code> does not match <code>/</code> - to cover every file under a
          directory, end the pattern with <code>**</code>, e.g. <code>/data/wal/**</code>.
        </template>
      </FileChangePatternsEditor>
    </div>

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

    <fieldset class="file-sources-cmds">
      <legend class="group-label group-label--lg">Pre-backup commands</legend>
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

    <fieldset class="file-sources-cmds">
      <legend class="group-label group-label--lg">Post-backup commands</legend>
      <CommandListEditor
        v-model="postCommands"
        :placeholder="hooks.local.length > 0 ? 'e.g. post-backup.sh' : 'e.g. systemctl start myapp'"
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
  </div>
</template>

<style scoped>
.file-sources-editor {
  display: flex;
  flex-direction: column;
  gap: var(--space-7);
}

.file-sources-field {
  display: flex;
  flex-direction: column;
  gap: var(--space-3);
  min-width: 0;
}

.file-sources-area {
  min-height: 80px;
  resize: vertical;
  font-family: var(--mono);
  font-size: var(--fs-sm);
  line-height: 1.5;
}

/* A native fieldset/legend groups a command list's variable-length fields
   under one accessible name, since a single `<label for>` can't target more
   than one field. Reset to blend in: without `min-width: 0`, a fieldset's
   UA-default intrinsic sizing can force it wider than its container. */
.file-sources-cmds {
  display: flex;
  flex-direction: column;
  gap: var(--space-6);
  border: 0;
  margin: 0;
  padding: 0;
  min-width: 0;
}
</style>
