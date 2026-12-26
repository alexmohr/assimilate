<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { computed } from 'vue'
import { storeToRefs } from 'pinia'
import { useAuthStore } from '../stores/auth'
import type { ReportRow } from '../types/report'

/**
 * Leads from a run its pre- or post-backup command failed to the place that
 * command is defined. A host and a schedule can both define commands while
 * only one of the two sets runs, so the run says which one it was. Nothing is
 * shown for a run that failed otherwise, or whose schedule is gone. The
 * commands are open on arrival, which `FileSourcesView` sees to.
 */
const props = defineProps<{ report: ReportRow }>()

const { isAdmin } = storeToRefs(useAuthStore())

const target = computed<string | null>(() => {
  const { failed_command_source: source, schedule_id: scheduleId, hostname } = props.report
  switch (source) {
    case 'schedule':
      return scheduleId === null
        ? null
        : `/schedules/${scheduleId}?tab=settings&section=sources&open=commands`
    case 'host':
      return hostname === null
        ? null
        : `/agents/${encodeURIComponent(hostname)}?tab=sources&open=commands`
    case undefined:
      return null
  }
})
</script>

<template>
  <RouterLink
    v-if="target"
    :to="target"
    class="btn btn-sm btn-ghost failed-command-link"
    >{{ isAdmin ? 'Edit command' : 'View command' }}</RouterLink
  >
</template>

<style scoped>
.failed-command-link {
  margin-top: var(--space-3);
}
</style>
