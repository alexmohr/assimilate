<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { badgeClass } from '../utils/badge'
import { formatBytes, formatDate } from '../utils/format'
import { serverBackupBadge } from '../utils/serverBackup'
import type { ServerBackupRunResponse } from '../types/generated'

/** What the latest server backups did, one row per repository. */
defineProps<{ runs: ServerBackupRunResponse[] }>()
</script>

<template>
  <div class="panel">
    <h2 class="panel-title">Recent runs</h2>
    <p
      v-if="runs.length === 0"
      class="muted"
    >
      The server has not been backed up yet.
    </p>
    <div
      v-else
      class="table-wrap"
    >
      <table class="data-table data-table--stack">
        <thead>
          <tr>
            <th>Started</th>
            <th>Repository</th>
            <th>Result</th>
            <th>Archive</th>
            <th>Size</th>
          </tr>
        </thead>
        <tbody>
          <tr
            v-for="run in runs"
            :key="run.id"
          >
            <td class="cell-date">{{ formatDate(run.started_at) }}</td>
            <td data-label="Repository">{{ run.repo_name }}</td>
            <td data-label="Result">
              <span
                class="badge"
                :class="badgeClass(serverBackupBadge(run.outcome).tone)"
              >
                {{ serverBackupBadge(run.outcome).label }}
              </span>
              <span
                v-if="run.error"
                class="muted run-error"
              >
                {{ run.error }}
              </span>
            </td>
            <td
              data-label="Archive"
              class="cell-mono"
            >
              {{ run.archive_name ?? 'None' }}
            </td>
            <td
              data-label="Size"
              class="cell-size"
            >
              {{ run.size_bytes === null ? 'Unknown' : formatBytes(run.size_bytes) }}
            </td>
          </tr>
        </tbody>
      </table>
    </div>
  </div>
</template>

<style scoped>
.run-error {
  margin-left: var(--space-3);
  overflow-wrap: anywhere;
}
</style>
