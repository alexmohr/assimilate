<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { formatBytes, formatDate, formatDuration } from '../utils/format'
import { badgeClass } from '../utils/badge'
import {
  deletionDateText,
  maintenanceOutcomeBadge,
  maintenanceRunLabel,
  maintenanceRunSeconds,
} from '../utils/appendOnly'
import type { MaintenanceRunResponse, PendingDeletionResponse } from '../types/generated'

/**
 * The two tables under the maintenance schedule: archives whose hand-requested
 * deletion has not been carried out yet, and what past runs did.
 * Retention-driven deletions are not listed in advance - they are decided when
 * a run starts.
 */
defineProps<{
  pending: PendingDeletionResponse[]
  runs: MaintenanceRunResponse[]
  busy: boolean
}>()

const emit = defineEmits<{ keep: [archiveName: string]; deleteNow: [archiveName: string] }>()

function statusText(item: PendingDeletionResponse): string {
  switch (item.state) {
    case 'scheduled':
      return deletionDateText(item.due_at)
    case 'deleting':
      return 'Deleting'
    case 'left_waiting':
      return item.waiting_reason ?? 'Waiting for the next run'
  }
}
</script>

<template>
  <div class="panel">
    <h3 class="panel-title">Pending deletions</h3>
    <p
      v-if="pending.length === 0"
      class="muted runs-empty"
    >
      Nothing is waiting. Archives you delete are listed here until they are really deleted.
    </p>
    <div
      v-else
      class="table-wrap"
    >
      <table class="data-table">
        <thead>
          <tr>
            <th>Archive</th>
            <th>Requested by</th>
            <th>Requested at</th>
            <th>Status</th>
            <th></th>
          </tr>
        </thead>
        <tbody>
          <tr
            v-for="item in pending"
            :key="item.archive_name"
          >
            <td class="cell-mono">
              {{ item.archive_name }}
              <span
                v-if="item.forced"
                class="badge badge--warning"
                title="Deleted even if borg cannot read the archive's metadata"
              >
                Forced
              </span>
            </td>
            <td>{{ item.requested_by ?? 'Unknown' }}</td>
            <td class="cell-date">{{ formatDate(item.requested_at) }}</td>
            <td :class="{ muted: item.state !== 'deleting' }">{{ statusText(item) }}</td>
            <td>
              <div
                v-if="item.state !== 'deleting'"
                class="panel-actions"
              >
                <button
                  type="button"
                  class="btn btn-xs btn-ghost"
                  :disabled="busy"
                  :aria-label="`Keep ${item.archive_name}`"
                  @click="emit('keep', item.archive_name)"
                >
                  Keep
                </button>
                <button
                  type="button"
                  class="btn btn-xs btn-ghost btn-danger-text"
                  :aria-label="`Delete ${item.archive_name} now`"
                  @click="emit('deleteNow', item.archive_name)"
                >
                  Delete now
                </button>
              </div>
            </td>
          </tr>
        </tbody>
      </table>
    </div>
  </div>

  <div class="panel">
    <h3 class="panel-title">Recent runs</h3>
    <p
      v-if="runs.length === 0"
      class="muted runs-empty"
    >
      No maintenance run yet.
    </p>
    <div
      v-else
      class="table-wrap"
    >
      <table class="data-table">
        <thead>
          <tr>
            <th>Started</th>
            <th>Run</th>
            <th>Result</th>
            <th>Archives removed</th>
            <th>Space freed</th>
            <th>Took</th>
          </tr>
        </thead>
        <tbody>
          <tr
            v-for="run in runs"
            :key="run.id"
          >
            <td class="cell-date">{{ formatDate(run.started_at) }}</td>
            <td>{{ maintenanceRunLabel(run.kind) }}</td>
            <td>
              <span
                class="badge"
                :class="badgeClass(maintenanceOutcomeBadge(run).tone)"
              >
                {{ maintenanceOutcomeBadge(run).label }}
              </span>
              <span
                v-if="run.detail"
                class="muted run-detail"
              >
                {{ run.detail }}
              </span>
            </td>
            <td>{{ run.archives_removed }}</td>
            <td class="cell-size">{{ formatBytes(run.bytes_freed) }}</td>
            <td>
              {{
                maintenanceRunSeconds(run) === null
                  ? 'Running'
                  : formatDuration(maintenanceRunSeconds(run) ?? 0)
              }}
            </td>
          </tr>
        </tbody>
      </table>
    </div>
  </div>
</template>

<style scoped>
.runs-empty {
  margin: var(--space-4) 0 0;
}

.run-detail {
  margin-left: var(--space-3);
}
</style>
