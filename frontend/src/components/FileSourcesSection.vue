<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { computed, ref, useSlots } from 'vue'
import { useRoute } from 'vue-router'
import EditableSection from './EditableSection.vue'
import FileSourcesEditor from './FileSourcesEditor.vue'
import FileSourcesView from './FileSourcesView.vue'
import { parseLines, parsePatternLines } from '../utils/validation'
import { opensCommands, sameCommands } from '../utils/hookCommands'
import type { FilePart, FileSet, OpenFileParts } from '../types/fileSet'
import type { HookCommand } from '../types/generated'
import type { HostHookTarget } from '../utils/hostPolicy'

/**
 * A file set as one section: the saved values, an Edit button, the edit form,
 * Cancel and Save. A host's Sources › Files and a schedule's own files are
 * the same thing, so both render exactly this; only what Save does differs,
 * and that is the caller's.
 *
 * The form edits a copy, so Cancel leaves the saved values alone.
 */
const props = withDefaults(
  defineProps<{
    value: FileSet
    lede?: string
    canEdit?: boolean
    saving?: boolean
    error?: string | null
    /** The timeout a command without its own inherits, in seconds, if one is known. */
    defaultTimeoutSeconds?: number
    /** What that inherited timeout is, in words, for the read-only view. */
    inheritedTimeout?: string
    /** The hosts the commands run on, for what their policies allow. */
    hookTargets?: readonly HostHookTarget[]
  }>(),
  {
    lede: undefined,
    canEdit: true,
    saving: false,
    error: null,
    defaultTimeoutSeconds: undefined,
    inheritedTimeout: undefined,
    hookTargets: () => [],
  },
)

const FILE_PARTS: readonly FilePart[] = [
  'paths',
  'excludes',
  'includes',
  'fileChangePatterns',
  'preCommands',
  'postCommands',
]

const emit = defineEmits<{ save: [value: FileSet] }>()

/** Owned by the caller only through `close()`, so a failed save keeps the form open. */
const editing = ref(false)

const paths = ref('')
const excludes = ref('')
const includes = ref('')
const fileChangePatterns = ref('')
const preCommands = ref<HookCommand[]>([])
const postCommands = ref<HookCommand[]>([])

/** The parts open in the view stay open when it turns into the form. */
const openParts = ref<OpenFileParts>({})
const route = useRoute()

function startEdit(): void {
  paths.value = props.value.paths
  excludes.value = props.value.excludes
  includes.value = props.value.includes
  fileChangePatterns.value = props.value.fileChangePatterns
  preCommands.value = [...props.value.preCommands]
  postCommands.value = [...props.value.postCommands]
  // A link to a failed command has the commands open without anyone toggling them.
  const commandsOpen = opensCommands(route.query.open)
  openParts.value = {
    preCommands: commandsOpen,
    postCommands: commandsOpen,
    ...openParts.value,
  }
  editing.value = true
}

const timeoutInvalid = computed(() =>
  [...preCommands.value, ...postCommands.value].some((cmd) => Number.isNaN(cmd.timeout_seconds)),
)

function save(): void {
  emit('save', {
    paths: paths.value,
    excludes: excludes.value,
    includes: includes.value,
    fileChangePatterns: fileChangePatterns.value,
    preCommands: preCommands.value,
    postCommands: postCommands.value,
  })
}

/** The caller closes the form once its save went through. */
function close(): void {
  editing.value = false
  openParts.value = {}
}

const edited = computed<FilePart[]>(() => {
  const changed: Record<FilePart, boolean> = {
    paths: paths.value !== props.value.paths,
    excludes: excludes.value !== props.value.excludes,
    includes: includes.value !== props.value.includes,
    fileChangePatterns: fileChangePatterns.value !== props.value.fileChangePatterns,
    preCommands: !sameCommands(preCommands.value, props.value.preCommands),
    postCommands: !sameCommands(postCommands.value, props.value.postCommands),
  }
  return FILE_PARTS.filter((part) => changed[part])
})

const slots = useSlots()
const status = computed<string | undefined>(() => {
  // Paths split by host are the caller's, so what changed cannot all be counted here.
  if (slots.editPaths) return undefined
  if (edited.value.length === 0) return 'No changes'
  return `${edited.value.length} ${edited.value.length === 1 ? 'part' : 'parts'} changed, not saved`
})

defineExpose({ close, editing })
</script>

<template>
  <EditableSection
    :lede="lede"
    :editing="editing"
    :can-edit="canEdit"
    :saving="saving"
    :invalid="timeoutInvalid"
    :error="error"
    :status="status"
    sticky-actions
    @edit="startEdit"
    @cancel="close"
    @save="save"
  >
    <template #view>
      <FileSourcesView
        v-model:open-parts="openParts"
        :paths="parseLines(value.paths)"
        :excludes="parsePatternLines(value.excludes)"
        :includes="parsePatternLines(value.includes)"
        :file-change-patterns-raw="value.fileChangePatterns"
        :pre-commands="value.preCommands"
        :post-commands="value.postCommands"
        :inherited-timeout="inheritedTimeout"
      >
        <template
          v-if="$slots.viewPaths"
          #paths
        >
          <slot name="viewPaths" />
        </template>
      </FileSourcesView>
    </template>

    <template
      v-if="$slots.hint"
      #hint
    >
      <slot name="hint" />
    </template>

    <template #edit>
      <FileSourcesEditor
        v-model:paths="paths"
        v-model:excludes="excludes"
        v-model:includes="includes"
        v-model:file-change-patterns="fileChangePatterns"
        v-model:pre-commands="preCommands"
        v-model:post-commands="postCommands"
        v-model:open-parts="openParts"
        :edited="edited"
        id-prefix="file-sources"
        :default-timeout-seconds="defaultTimeoutSeconds"
        :hook-targets="hookTargets"
      >
        <template
          v-if="$slots.editPaths"
          #paths
        >
          <slot name="editPaths" />
        </template>
      </FileSourcesEditor>
    </template>
  </EditableSection>
</template>
