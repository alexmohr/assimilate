<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import DetailHeader from './DetailHeader.vue'
import OverflowMenu from './OverflowMenu.vue'
import RestoreTestBadge from './RestoreTestBadge.vue'
import { scheduleCronError, scheduleDisabledLabel } from '../utils/scheduleStatus'
import type { ScheduleView } from '../types/schedule'

/**
 * The schedule detail page's identity block, shown above the tab strip and so
 * present on every tab. Follows the same grammar as every other detail page:
 * one accented slot for the thing that is actionable right now (Run now /
 * Cancel backup), everything else - the destructive Delete - behind the
 * overflow menu. Before this, Logs was a trailing tab-strip link, then an
 * overflow item pointing at the Activity page; it's a tab of its own now,
 * the same run history the agent detail page's Logs tab renders, so it no
 * longer needs a header affordance. Delete used to sit in a full-width
 * Danger Zone card below the form.
 */
defineProps<{
  schedule: ScheduleView
  /** "Backup" / "Integrity check" / "Verify (extract dry-run)", already resolved by the parent. */
  typeLabel: string
  /** Cron expression rendered in words, e.g. "Daily at 02:00". */
  cronSummary: string
  backupRunning: boolean
  /** The run is held for a host that is offline, not underway. */
  backupQueued: boolean
  runNowLoading: boolean
  cancelLoading: boolean
  /** How many of this schedule's targets are currently overdue. */
  overdueCount: number
  /** How many of this schedule's runs currently show as failed. */
  failedReportCount: number
  /**
   * "Waiting for nas-media" while a run skipped for a dependency waits for it
   * to answer; null when nothing is waiting.
   */
  dependencyWait?: string | null
}>()

const emit = defineEmits<{
  runNow: []
  cancelBackup: []
  delete: []
  cleanFailedReports: []
}>()
</script>

<template>
  <DetailHeader
    :name="schedule.name || typeLabel"
    docs="scheduleDetail"
    :subtitle="`${typeLabel} · ${cronSummary}`"
  >
    <template #badges>
      <span
        class="badge"
        :class="schedule.enabled ? 'badge--success' : 'badge--neutral'"
      >
        <span class="badge-dot" />
        {{ scheduleDisabledLabel(schedule) }}
      </span>
      <span
        v-if="scheduleCronError(schedule) !== null"
        class="badge badge--danger"
        :title="scheduleCronError(schedule) ?? undefined"
      >
        <span class="badge-dot" />
        Invalid cron expression
      </span>
      <span
        v-if="backupRunning"
        class="badge"
        :class="backupQueued ? 'badge--warning' : 'badge--accent'"
      >
        <span class="badge-dot" />
        {{ backupQueued ? 'Queued' : 'Running' }}
      </span>
      <span
        v-if="overdueCount > 0"
        class="badge badge--warning"
      >
        {{ overdueCount }} target{{ overdueCount === 1 ? '' : 's' }} overdue
      </span>
      <span
        v-if="dependencyWait"
        class="badge badge--warning"
      >
        <span class="badge-dot" />
        {{ dependencyWait }}
      </span>
      <RestoreTestBadge :scope="{ scheduleId: schedule.id }" />
    </template>

    <template #actions>
      <button
        v-if="backupRunning"
        class="btn btn-sm btn-danger"
        :disabled="cancelLoading"
        @click="emit('cancelBackup')"
      >
        {{ cancelLoading ? 'Cancelling...' : 'Cancel backup' }}
      </button>
      <button
        v-else
        class="btn btn-sm btn-primary"
        :disabled="runNowLoading"
        @click="emit('runNow')"
      >
        {{ runNowLoading ? 'Starting...' : 'Run now' }}
      </button>

      <OverflowMenu
        v-slot="{ run }"
        label="More schedule actions"
      >
        <button
          v-if="failedReportCount > 0"
          class="overflow-menu-item overflow-menu-item--danger"
          role="menuitem"
          type="button"
          @click="run(() => emit('cleanFailedReports'))"
        >
          Clean up failed backups ({{ failedReportCount }})
        </button>
        <button
          class="overflow-menu-item overflow-menu-item--danger"
          role="menuitem"
          type="button"
          @click="run(() => emit('delete'))"
        >
          Delete schedule
        </button>
      </OverflowMenu>
    </template>
  </DetailHeader>
</template>
