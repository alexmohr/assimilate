<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { computed } from 'vue'
import { ChevronDown } from '@lucide/vue'

/**
 * A labelled section that opens and closes.
 *
 * There were five of these, no two alike: one set `aria-expanded`, two rotated
 * a chevron without it, and one drew its caret as a literal character. This
 * is the one shape: the toggle state announced, the chevron rotating on the shared
 * duration token, and an optional badge saying what is inside without opening
 * it (Default / Customized, a count, a status).
 *
 * `flush` is the same thing as a row of a card that is split by hairlines: no
 * box of its own, a chevron pointing at the title, and a one-line `preview` of
 * the contents while it is closed.
 */
const props = withDefaults(
  defineProps<{
    title: string
    /** The title's id, for a group that is named by it. */
    titleId?: string
    /** Short state shown on the closed head, e.g. "Default" or "3 warnings". */
    badge?: string | null
    /** Tone for that badge; neutral unless the state deserves attention. */
    badgeTone?: 'neutral' | 'warning' | 'danger' | 'info'
    /**
     * Starts open. For a section that is part of the task rather than a
     * detail of it - the deploy dialog's service unit on a first-time
     * install, where there is no established default yet.
     */
    defaultOpen?: boolean
    /** A row in a ruled card instead of a box of its own. */
    flush?: boolean
    /** The contents in one line, under the title while closed; cut off where it runs out of room. */
    preview?: string | null
    /** How many entries are inside, or a word for none, at the end of the head. */
    count?: number | string | null
  }>(),
  {
    titleId: undefined,
    badge: null,
    badgeTone: 'neutral',
    defaultOpen: false,
    flush: false,
    preview: null,
    count: null,
  },
)

/** Whether it is open, for a caller that also opens it itself; `defaultOpen` until then. */
const model = defineModel<boolean | undefined>('open', { default: undefined })
const open = computed<boolean>(() => model.value ?? props.defaultOpen)
</script>

<template>
  <div>
    <!-- Controls beside the head, not in it: a button cannot hold another. -->
    <div class="disclosure-row">
      <button
        type="button"
        class="disclosure-head"
        :class="{ 'disclosure-head--flush': flush }"
        :aria-expanded="open"
        @click="model = !open"
      >
        <ChevronDown
          :size="14"
          class="disclosure-chevron"
          :class="{ 'disclosure-chevron--open': open }"
        />
        <span class="disclosure-label">
          <span
            :id="titleId"
            class="disclosure-title"
            >{{ title }}</span
          >
          <span
            v-if="preview && !open"
            class="disclosure-preview"
            >{{ preview }}</span
          >
        </span>
        <span
          v-if="badge"
          class="badge"
          :class="`badge--${badgeTone}`"
          >{{ badge }}</span
        >
        <span
          v-if="count !== null"
          class="disclosure-count"
          >{{ count }}</span
        >
      </button>
      <slot name="aside" />
    </div>
    <div
      v-show="open"
      class="disclosure-body"
      :class="{ 'disclosure-body--flush': flush }"
    >
      <slot />
    </div>
  </div>
</template>
