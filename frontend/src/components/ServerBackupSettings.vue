<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { updateServerBackup } from '../api/serverBackup'
import { extractError } from '../utils/error'
import { formatDate } from '../utils/format'
import { serverBackupRepoNote } from '../utils/serverBackup'
import { useToast } from '../composables/useToast'
import CronBuilder from './CronBuilder.vue'
import PaneRow from './PaneRow.vue'
import ToggleSwitch from './ToggleSwitch.vue'
import type { ServerBackupResponse, UpdateServerBackupRequest } from '../types/generated'

/** When the server backs itself up, into which repositories, and what it keeps. */
const props = defineProps<{ status: ServerBackupResponse }>()
const emit = defineEmits<{ status: [value: ServerBackupResponse] }>()

const { success: toastSuccess } = useToast()

function stored(status: ServerBackupResponse): UpdateServerBackupRequest {
  return {
    enabled: status.enabled,
    cron_expression: status.cron_expression,
    keep_daily: status.keep_daily,
    keep_weekly: status.keep_weekly,
    keep_monthly: status.keep_monthly,
    repo_ids: status.repos.filter((repo) => repo.selected).map((repo) => repo.repo_id),
  }
}

function sameSettings(a: UpdateServerBackupRequest, b: UpdateServerBackupRequest): boolean {
  const comparable = (settings: UpdateServerBackupRequest): string =>
    JSON.stringify({ ...settings, repo_ids: [...settings.repo_ids].sort((x, y) => x - y) })
  return comparable(a) === comparable(b)
}

const form = ref<UpdateServerBackupRequest>(stored(props.status))
const saving = ref(false)
const saveError = ref<string | null>(null)

const dirty = computed<boolean>(() => !sameSettings(form.value, stored(props.status)))

// A refresh from the server replaces what the form shows, unless the admin is
// part-way through an edit.
watch(
  () => props.status,
  (next, prev) => {
    if (sameSettings(form.value, stored(prev))) form.value = stored(next)
  },
)

async function save(): Promise<void> {
  saving.value = true
  saveError.value = null
  try {
    const next = await updateServerBackup(form.value)
    form.value = stored(next)
    emit('status', next)
    toastSuccess('Server backup saved.')
  } catch (e: unknown) {
    saveError.value = extractError(e)
  } finally {
    saving.value = false
  }
}

function discard(): void {
  form.value = stored(props.status)
  saveError.value = null
}
</script>

<template>
  <form
    class="panel-stack"
    @submit.prevent="save"
  >
    <div class="panel">
      <h2 class="panel-title">Repositories</h2>
      <p class="pane-lede">
        Choose at least one, ideally a repository no host backs up into and on another machine than
        this server.
      </p>
      <p
        v-if="status.repos.length === 0"
        class="muted"
      >
        There is no repository yet. Add one on the Repositories page first.
      </p>
      <div
        v-else
        class="table-wrap"
      >
        <table class="data-table">
          <thead>
            <tr>
              <th>Repository</th>
              <th>Encryption</th>
              <th>Last server backup</th>
              <th>Note</th>
            </tr>
          </thead>
          <tbody>
            <tr
              v-for="repo in status.repos"
              :key="repo.repo_id"
            >
              <td>
                <label class="repo-choice">
                  <input
                    v-model="form.repo_ids"
                    type="checkbox"
                    :value="repo.repo_id"
                    :disabled="repo.refused !== null && !repo.selected"
                  />
                  {{ repo.name }}
                </label>
              </td>
              <td class="cell-mono">{{ repo.encryption }}</td>
              <td class="cell-date">
                {{ repo.last_success_at ? formatDate(repo.last_success_at) : 'Never' }}
              </td>
              <td class="muted">{{ serverBackupRepoNote(repo) }}</td>
            </tr>
          </tbody>
        </table>
      </div>
    </div>

    <div class="panel">
      <h2 class="panel-title">Schedule</h2>
      <div class="pane-rows">
        <PaneRow title="Back up on a schedule">
          <ToggleSwitch
            v-model="form.enabled"
            label="Back up on a schedule"
          />
        </PaneRow>
        <PaneRow
          title="Run"
          stack
        >
          <CronBuilder v-model="form.cron_expression" />
        </PaneRow>
        <PaneRow
          title="Keep daily"
          label-for="server-backup-daily"
          hint="0 to skip"
        >
          <input
            id="server-backup-daily"
            v-model.number="form.keep_daily"
            class="input keep-count"
            type="number"
            min="0"
            required
          />
        </PaneRow>
        <PaneRow
          title="Keep weekly"
          label-for="server-backup-weekly"
          hint="0 to skip"
        >
          <input
            id="server-backup-weekly"
            v-model.number="form.keep_weekly"
            class="input keep-count"
            type="number"
            min="0"
            required
          />
        </PaneRow>
        <PaneRow
          title="Keep monthly"
          label-for="server-backup-monthly"
          hint="0 to skip"
        >
          <input
            id="server-backup-monthly"
            v-model.number="form.keep_monthly"
            class="input keep-count"
            type="number"
            min="0"
            required
          />
        </PaneRow>
        <PaneRow title="Next run">
          <span v-if="status.next_run_at">{{ formatDate(status.next_run_at) }}</span>
          <span
            v-else
            class="muted"
          >
            Not scheduled
          </span>
        </PaneRow>
      </div>
    </div>

    <div
      v-if="saveError"
      class="form-error"
    >
      {{ saveError }}
    </div>
    <div
      v-if="dirty"
      class="panel-actions"
    >
      <button
        type="button"
        class="btn btn-ghost"
        :disabled="saving"
        @click="discard"
      >
        Cancel
      </button>
      <button
        type="submit"
        class="btn btn-primary"
        :disabled="saving"
      >
        {{ saving ? 'Saving...' : 'Save changes' }}
      </button>
    </div>
  </form>
</template>

<style scoped>
.repo-choice {
  display: inline-flex;
  align-items: center;
  gap: var(--space-4);
}

.keep-count {
  max-width: 8rem;
}
</style>
