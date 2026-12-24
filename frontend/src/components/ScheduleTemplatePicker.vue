<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { computed, ref } from 'vue'
import {
  editedGroups,
  fillGroups,
  otherGroups,
  templateGroupLabel,
  type TemplateGroup,
} from '../utils/scheduleTemplate'
import type { ScheduleFormState } from '../types/scheduleForm'
import type { ScheduleTemplate, ScheduleTemplateId } from '../types/generated'

/**
 * Picks a workload template and fills the new schedule's form from it.
 *
 * Whatever the user already changed is left as it is and named, with a button
 * to take the template's values after all, so picking one never replaces
 * something typed without a word.
 */
const props = defineProps<{ templates: readonly ScheduleTemplate[] }>()

const template = defineModel<ScheduleTemplate | null>('template', { required: true })
const form = defineModel<ScheduleFormState>('form', { required: true })
const usePerHostPaths = defineModel<boolean>('usePerHostPaths', { required: true })

const kept = ref<TemplateGroup[]>([])
const keptText = computed(() => kept.value.map(templateGroupLabel).join(', '))

function pick(id: ScheduleTemplateId | null): void {
  const next = props.templates.find((candidate) => candidate.id === id) ?? null
  const edited = editedGroups(form.value, template.value, usePerHostPaths.value)
  form.value = fillGroups(form.value, next, otherGroups(edited))
  template.value = next
  kept.value = next === null ? [] : edited
}

const selected = computed<ScheduleTemplateId | null>({
  get: () => template.value?.id ?? null,
  set: pick,
})

function replaceKept(): void {
  form.value = fillGroups(form.value, template.value, kept.value)
  if (kept.value.includes('sources')) usePerHostPaths.value = false
  kept.value = []
}
</script>

<template>
  <div class="field">
    <label
      class="field-label"
      for="schedule-template"
      >Template</label
    >
    <select
      id="schedule-template"
      v-model="selected"
      class="input"
    >
      <option :value="null">None</option>
      <option
        v-for="option in templates"
        :key="option.id"
        :value="option.id"
      >
        {{ option.name }}
      </option>
    </select>
    <span class="field-hint">
      <template v-if="template">
        {{ template.description }} The next steps show what was filled in, and you can change all of
        it.
      </template>
      <template v-else>
        Fills in paths, excludes, timing and retention for a common kind of host.
      </template>
    </span>
  </div>
  <div
    v-if="kept.length > 0"
    class="notice-bar"
    role="status"
    data-testid="template-kept"
  >
    <div class="notice-bar-text">
      <span class="notice-bar-title">Your own values were kept</span>
      <span>You had already changed {{ keptText }}, so the template did not replace it.</span>
    </div>
    <button
      type="button"
      class="btn btn-sm btn-ghost"
      @click="replaceKept"
    >
      Use the template's values
    </button>
  </div>
</template>
