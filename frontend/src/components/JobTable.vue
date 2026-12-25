<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { computed } from 'vue'
import { useElapsedClock } from '../composables/useElapsedTimer'
import type { QueuedJobResponse } from '../types/generated'
import { formatDate } from '../utils/format'
import { elapsedSince, jobKindLabel, jobOriginLabel, waitText } from '../utils/jobQueue'

/** Jobs of the server's queue that wait, or those that have their turn. */
const props = defineProps<{
  title: string
  /** Shown in place of the table while `jobs` is empty. */
  emptyText: string
  jobs: readonly QueuedJobResponse[]
  /** Jobs whose cancel was asked for and not answered yet. */
  cancelling: readonly string[]
}>()

defineEmits<{
  cancel: [job: QueuedJobResponse]
}>()

const { now } = useElapsedClock(computed(() => props.jobs.length > 0))

function statusText(job: QueuedJobResponse): string {
  switch (job.state) {
    case 'waiting':
      return waitText(job)
    case 'starting':
      return 'Checks and wakes the hosts it needs'
    case 'running':
      return 'Running'
  }
}

/** How long it has been where it is: running once it runs, else in the queue. */
function timeText(job: QueuedJobResponse): string {
  return elapsedSince(job.started_at ?? job.queued_at, now.value)
}
</script>

<template>
  <section
    class="panel"
    :aria-label="title"
  >
    <div class="panel-header">
      <h2 class="panel-title">{{ title }} ({{ jobs.length }})</h2>
    </div>
    <p
      v-if="jobs.length === 0"
      class="muted"
    >
      {{ emptyText }}
    </p>
    <div
      v-else
      class="table-wrap"
    >
      <table class="data-table data-table--stack">
        <thead>
          <tr>
            <th>Job</th>
            <th>Agent</th>
            <th>Repository</th>
            <th>Status</th>
            <th>For</th>
            <th>Actions</th>
          </tr>
        </thead>
        <tbody>
          <tr
            v-for="job in jobs"
            :key="job.id"
            :data-job-id="job.id"
          >
            <td>
              <div>{{ jobKindLabel(job.kind) }}</div>
              <div class="muted">
                <RouterLink
                  v-if="job.schedule_id !== null"
                  :to="`/schedules/${job.schedule_id}`"
                  >{{ job.schedule_name ?? `Schedule ${job.schedule_id}` }}</RouterLink
                >
                {{ jobOriginLabel(job.origin) }}
              </div>
            </td>
            <td data-label="Agent">
              <RouterLink
                v-if="job.hostname !== null"
                :to="`/agents/${encodeURIComponent(job.hostname)}`"
                >{{ job.hostname }}</RouterLink
              >
              <template v-else>Server</template>
            </td>
            <td data-label="Repository">
              <RouterLink :to="`/repos/${job.repo_id}`">{{ job.repo_name }}</RouterLink>
            </td>
            <td data-label="Status">{{ statusText(job) }}</td>
            <td
              data-label="For"
              class="cell-date"
              :title="`Due ${formatDate(job.due_at)}, queued ${formatDate(job.queued_at)}`"
            >
              {{ timeText(job) }}
            </td>
            <td>
              <button
                v-if="job.can_cancel"
                class="btn btn-sm btn-ghost btn-danger-text"
                type="button"
                :disabled="cancelling.includes(job.id)"
                :aria-label="`Cancel ${jobKindLabel(job.kind).toLowerCase()} of ${job.repo_name}`"
                @click="$emit('cancel', job)"
              >
                {{ cancelling.includes(job.id) ? 'Cancelling...' : 'Cancel' }}
              </button>
            </td>
          </tr>
        </tbody>
      </table>
    </div>
  </section>
</template>
