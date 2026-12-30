<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref } from 'vue'
import { ListOrdered } from '@lucide/vue'
import { cancelJob, getJobQueue } from '../api/jobs'
import DocsLink from '../components/DocsLink.vue'
import AsyncSection from '../components/AsyncSection.vue'
import EmptyState from '../components/EmptyState.vue'
import JobTable from '../components/JobTable.vue'
import { useToast } from '../composables/useToast'
import { useWebSocket } from '../composables/useWebSocket'
import type { JobQueueResponse, QueuedJobResponse } from '../types/generated'
import { extractError } from '../utils/error'
import { limitsText } from '../utils/jobQueue'

/**
 * What the server runs now, and what waits for its turn and why. Read again
 * every few seconds, because a job moves up without anything else changing.
 */
const REFRESH_MS = 5_000

const queue = ref<JobQueueResponse | null>(null)
const loading = ref(true)
const loadError = ref<string | null>(null)
/** Jobs whose cancel was asked for; they leave the list once it took effect. */
const cancelling = ref<readonly string[]>([])
const { success: toastSuccess, error: toastError } = useToast()
const { onMessage } = useWebSocket()

const jobs = computed(() => queue.value?.jobs ?? [])
const waiting = computed(() => jobs.value.filter((job) => job.state === 'waiting'))
const running = computed(() => jobs.value.filter((job) => job.state !== 'waiting'))

let latest = 0

async function load(): Promise<void> {
  const mine = ++latest
  try {
    const read = await getJobQueue()
    // Reads overlap when an event follows a refresh; only the newest counts.
    if (mine !== latest) return
    queue.value = read
    loadError.value = null
  } catch (e: unknown) {
    if (mine === latest) loadError.value = extractError(e, 'Failed to load the job queue')
  } finally {
    loading.value = false
  }
}

async function cancel(job: QueuedJobResponse): Promise<void> {
  cancelling.value = [...cancelling.value, job.id]
  try {
    await cancelJob(job.id)
    toastSuccess(job.state === 'running' ? 'Stopping the backup' : 'Job taken out of the queue')
    await load()
  } catch (e: unknown) {
    toastError(extractError(e, 'Failed to cancel the job'))
  } finally {
    cancelling.value = cancelling.value.filter((id) => id !== job.id)
  }
}

function refresh(): void {
  void load()
}

onMessage('DataChanged', refresh)
onMessage('BackupStarted', refresh)
onMessage('BackupCompleted', refresh)
onMessage('BackupStopped', refresh)

let timer: ReturnType<typeof setInterval> | undefined

onMounted(() => {
  refresh()
  timer = setInterval(refresh, REFRESH_MS)
})

onUnmounted(() => {
  clearInterval(timer)
})
</script>

<template>
  <div class="queue-view">
    <div class="page-header">
      <h1 class="page-title">Queue</h1>
      <DocsLink topic="queue" />
    </div>
    <p class="page-description">
      Backups, checks, verifies and repository maintenance that run now or wait for their turn.
      Restores never wait here.
    </p>

    <AsyncSection
      :loading="loading"
      :error="loadError"
      :empty="jobs.length === 0"
    >
      <template #empty>
        <EmptyState
          :icon="ListOrdered"
          title="Nothing runs or waits"
          description="Jobs show up here while they run, and while they wait for a limit or a repository."
        />
      </template>
      <div class="panel-stack">
        <JobTable
          title="Waiting"
          empty-text="No job waits."
          :jobs="waiting"
          :cancelling="cancelling"
          @cancel="cancel"
        />
        <JobTable
          title="Running"
          empty-text="No job runs."
          :jobs="running"
          :cancelling="cancelling"
          @cancel="cancel"
        />
      </div>
    </AsyncSection>
    <p
      v-if="queue"
      class="field-hint queue-limits"
      data-testid="job-limits"
    >
      {{ limitsText(queue.limits) }}
    </p>
  </div>
</template>

<style scoped>
.queue-view {
  max-width: 1100px;
}

.queue-limits {
  margin-top: var(--space-5);
}
</style>
