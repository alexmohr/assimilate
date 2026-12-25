<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { ref } from 'vue'
import { runRestoreTestNow } from '../api/restoreTests'
import { useRestoreTests } from '../composables/useRestoreTests'
import { useToast } from '../composables/useToast'
import type { RestoreTestTarget } from '../types/generated'
import { badgeClass } from '../utils/badge'
import { extractError } from '../utils/error'
import { formatDateShort } from '../utils/format'
import { restoreTestResult, restoreTestStateLabel, restoreTestTone } from '../utils/restoreTest'

/**
 * The restore tests of one schedule: what the latest one of each host and
 * repository found. Shown only for a schedule that tests its archives.
 */
const props = defineProps<{
  scheduleId: number
  /** How often the archives are tested, in days. */
  intervalDays: number
}>()

const targets = useRestoreTests(() => ({ scheduleId: props.scheduleId }))
const { success: toastSuccess, error: toastError } = useToast()
const starting = ref(false)

function stateClass(target: RestoreTestTarget): string {
  return badgeClass(target.running ? 'accent' : restoreTestTone(target.state))
}

function stateLabel(target: RestoreTestTarget): string {
  return target.running ? 'Testing...' : restoreTestStateLabel(target.state, target.verified_at)
}

async function testNow(): Promise<void> {
  starting.value = true
  try {
    await runRestoreTestNow(props.scheduleId)
    toastSuccess('Restore test started. It runs once the repository is free.')
  } catch (e: unknown) {
    toastError(extractError(e))
  } finally {
    starting.value = false
  }
}
</script>

<template>
  <div
    class="panel"
    data-testid="restore-tests"
  >
    <div class="panel-header">
      <h2 class="panel-title">Restore tests</h2>
      <div class="panel-actions">
        <button
          class="btn btn-sm btn-ghost"
          type="button"
          :disabled="starting"
          @click="testNow"
        >
          {{ starting ? 'Starting...' : 'Test now' }}
        </button>
      </div>
    </div>
    <p class="restore-tests-note">
      A random sample of files from the newest archive is extracted and compared with the archive
      {{ intervalDays === 1 ? 'every day' : `every ${intervalDays} days` }}.
    </p>
    <div
      v-if="targets.length > 0"
      class="table-wrap"
    >
      <table class="data-table">
        <thead>
          <tr>
            <th>Host</th>
            <th>Repository</th>
            <th>State</th>
            <th>Latest test</th>
            <th>Result</th>
          </tr>
        </thead>
        <tbody>
          <tr
            v-for="target in targets"
            :key="`${target.agent_id}-${target.repo_id}`"
          >
            <td>{{ target.hostname }}</td>
            <td>{{ target.repo_name }}</td>
            <td>
              <span
                class="badge"
                :class="stateClass(target)"
              >
                <span class="badge-dot" />
                {{ stateLabel(target) }}
              </span>
            </td>
            <td :title="target.last_archive_name ?? undefined">
              {{ formatDateShort(target.last_finished_at, 'Never') }}
            </td>
            <td>{{ restoreTestResult(target) }}</td>
          </tr>
        </tbody>
      </table>
    </div>
  </div>
</template>

<style scoped>
.restore-tests-note {
  margin: 0 0 var(--space-5);
  color: var(--text-muted);
  font-size: var(--fs-xs);
}
</style>
