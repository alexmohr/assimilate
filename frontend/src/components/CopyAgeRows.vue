<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { formatDate, relativeTime } from '../utils/format'
import PaneRow from './PaneRow.vue'

/** How old an offsite copy of a repository is, and when the next one is made. */
defineProps<{
  lastSyncedAt: string | null
  behind: boolean
  nextRunAt: string | null
}>()
</script>

<template>
  <PaneRow title="Last synced">
    <span>
      <span
        v-if="lastSyncedAt"
        :title="formatDate(lastSyncedAt)"
      >
        {{ relativeTime(lastSyncedAt) }}
      </span>
      <span
        v-else
        class="muted"
      >
        Never
      </span>
      {{ ' ' }}
      <span
        v-if="behind"
        class="badge badge--warning"
      >
        Behind
      </span>
    </span>
  </PaneRow>
  <slot />
  <PaneRow title="Next copy">
    <span v-if="nextRunAt">{{ formatDate(nextRunAt) }}</span>
    <span
      v-else
      class="muted"
    >
      Not scheduled
    </span>
  </PaneRow>
</template>
