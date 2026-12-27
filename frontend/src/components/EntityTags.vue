<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { computed, onMounted, ref, watch } from 'vue'
import { X } from '@lucide/vue'
import { createTag, listEntityTags, listTags, setEntityTags } from '../api/tags'
import type { TagScope } from '../api/tags'
import { useToast } from '../composables/useToast'
import { logger } from '../utils/logger'
import type { TagRow } from '../types/tag'

/**
 * Tag editor for a repository or an agent. Both had a verbatim copy of this
 * markup and these four handlers, differing only in the endpoint and the tag
 * scope.
 */
const props = defineProps<{
  /** Which tag namespace to list and create in. */
  scope: TagScope
  /** Collection path for this entity's tags, e.g. `/repos/12` or `/agents/web-01`. */
  entityPath: string
  /**
   * Extra query params for the entity's own tag requests (e.g. `domain`, to
   * disambiguate an agent hostname shared by more than one agent). Never
   * applied to the `/tags` namespace request.
   */
  entityParams?: Record<string, string>
  /**
   * Header form: the chips and a "+ Tag" button that reveals the add row,
   * with no empty-state line.
   */
  compact?: boolean
}>()

const toast = useToast()
const adding = ref(false)

const DEFAULT_TAG_COLOR = '#6b7280'

const allTags = ref<TagRow[]>([])
const assignedIds = ref<number[]>([])
/**
 * Whether `assignedIds` is what this entity holds. Saving replaces the whole
 * set, so nothing is saved on top of tags that could not be loaded.
 */
let assignedKnown = false
const newTagName = ref('')
const newTagColor = ref(DEFAULT_TAG_COLOR)
const createTagLoading = ref(false)

const assigned = computed<TagRow[]>(() =>
  allTags.value.filter((t) => assignedIds.value.includes(t.id)),
)

const available = computed<TagRow[]>(() =>
  allTags.value.filter((t) => !assignedIds.value.includes(t.id)),
)

let loads = 0

async function load(): Promise<void> {
  const mine = ++loads
  try {
    const [tags, ownTags] = await Promise.all([
      listTags(props.scope),
      // A failure here is not fatal: the picker still works, it just starts
      // with nothing assigned rather than blanking the whole panel.
      listEntityTags(props.entityPath, props.entityParams).catch((e: unknown) => {
        logger.error('load tags failed', e)
        return null
      }),
    ])
    if (mine !== loads) return
    allTags.value = tags
    assignedKnown = ownTags !== null
    assignedIds.value = (ownTags ?? []).map((t) => t.id)
  } catch (e: unknown) {
    logger.error('loadTags failed', e)
  }
}

/** Saves what `change` makes of the entity's tags, loading them first if that failed before. */
async function save(change: (ids: number[]) => number[]): Promise<void> {
  const mine = loads
  const path = props.entityPath
  const params = props.entityParams
  let current = assignedIds.value
  if (!assignedKnown) {
    try {
      current = (await listEntityTags(path, params)).map((t) => t.id)
    } catch (e: unknown) {
      toast.error('Nothing was changed: the tags already assigned could not be loaded.')
      throw e
    }
  }
  const updated = change(current)
  await setEntityTags(path, updated, params)
  if (mine !== loads) return
  assignedKnown = true
  assignedIds.value = updated
}

async function addTag(tagId: number): Promise<void> {
  try {
    await save((ids) => [...ids.filter((id) => id !== tagId), tagId])
  } catch (e: unknown) {
    logger.error('addTag failed', e)
  }
}

async function removeTag(tagId: number): Promise<void> {
  try {
    await save((ids) => ids.filter((id) => id !== tagId))
  } catch (e: unknown) {
    logger.error('removeTag failed', e)
  }
}

async function createAndAddTag(): Promise<void> {
  if (!newTagName.value.trim()) return
  createTagLoading.value = true
  try {
    const created = await createTag(newTagName.value.trim(), newTagColor.value, props.scope)
    allTags.value.push(created)
    await addTag(created.id)
    newTagName.value = ''
    newTagColor.value = DEFAULT_TAG_COLOR
  } catch (e: unknown) {
    logger.error('createAndAddTag failed', e)
  } finally {
    createTagLoading.value = false
  }
}

function onSelectExisting(e: Event): void {
  const select = e.target as HTMLSelectElement
  const id = Number(select.value)
  if (id) void addTag(id)
  select.value = ''
}

// Two agents can share a hostname, so the params name the entity as much as the path.
watch([() => props.entityPath, () => JSON.stringify(props.entityParams)], () => {
  assignedKnown = false
  assignedIds.value = []
  void load()
})
onMounted(load)

defineExpose({ reload: load })
</script>

<template>
  <div
    class="tags-section"
    :class="{ 'tags-section--compact': compact }"
  >
    <div
      v-if="assigned.length > 0 || compact"
      class="tag-list"
    >
      <span
        v-for="tag in assigned"
        :key="tag.id"
        class="tag-pill"
        :style="{
          background: tag.color + '22',
          color: tag.color,
          borderColor: tag.color + '44',
        }"
      >
        {{ tag.name }}
        <button
          class="tag-remove"
          :aria-label="`Remove tag ${tag.name}`"
          @click="removeTag(tag.id)"
        >
          <X :size="12" />
        </button>
      </span>
      <button
        v-if="compact"
        type="button"
        class="tag-add-toggle"
        :aria-expanded="adding"
        @click="adding = !adding"
      >
        + Tag
      </button>
    </div>
    <span
      v-else
      class="muted"
      >No tags assigned.</span
    >

    <div
      v-if="!compact || adding"
      class="tag-add-row"
    >
      <select
        v-if="available.length > 0"
        class="input input-sm"
        aria-label="Add existing tag"
        @change="onSelectExisting"
      >
        <option value="">Add existing tag...</option>
        <option
          v-for="t in available"
          :key="t.id"
          :value="t.id"
        >
          {{ t.name }}
        </option>
      </select>
      <div class="tag-create-inline">
        <input
          v-model="newTagName"
          class="input input-sm"
          placeholder="New tag name"
          aria-label="New tag name"
        />
        <input
          v-model="newTagColor"
          class="input color-input"
          type="color"
          aria-label="New tag colour"
        />
        <button
          class="btn btn-sm btn-ghost"
          :disabled="!newTagName.trim() || createTagLoading"
          @click="createAndAddTag"
        >
          {{ createTagLoading ? '...' : '+ Create' }}
        </button>
      </div>
    </div>
  </div>
</template>

<style scoped>
.tags-section--compact {
  gap: var(--space-3);
}

.tag-add-toggle {
  font: inherit;
  font-size: var(--fs-2xs);
  padding: var(--space-1) var(--space-4);
  border: 1px dashed var(--border);
  border-radius: var(--radius-pill);
  background: none;
  color: var(--text-secondary);
  cursor: pointer;
}

.tag-add-toggle:hover {
  color: var(--text-primary);
  border-color: var(--text-muted);
}

.color-input {
  width: 2.5rem;
  padding: var(--space-1);
  cursor: pointer;
}
</style>
