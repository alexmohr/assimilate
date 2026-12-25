<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { ref, watch } from 'vue'
import BaseDisclosure from './BaseDisclosure.vue'
import HelpHint from './HelpHint.vue'
import ToggleSwitch from './ToggleSwitch.vue'

/**
 * One place a host looks for databases, as a row of the settings form: a
 * switch beside a title that opens to the settings only this place has.
 * Turning it on opens them and turning it off folds them away.
 */
const props = defineProps<{
  title: string
  /** What the switch does, for assistive tech; the title alone does not say. */
  toggleLabel: string
  /** `HelpHint`'s short label; its sentence is the `help` slot. */
  help: string
  /** The settings in one line, shown while folded. */
  preview: string
}>()

const on = defineModel<boolean>({ required: true })
const open = ref(on.value)
watch(on, (value) => {
  open.value = value
})
</script>

<template>
  <BaseDisclosure
    v-model:open="open"
    class="flush-row"
    :title="props.title"
    :preview="props.preview"
    flush
  >
    <template #aside>
      <HelpHint
        :label="props.help"
        align="end"
      >
        <slot name="help" />
      </HelpHint>
      <ToggleSwitch
        v-model="on"
        :label="props.toggleLabel"
      />
    </template>
    <div
      v-if="open"
      class="pane-fields"
    >
      <slot />
    </div>
  </BaseDisclosure>
</template>
