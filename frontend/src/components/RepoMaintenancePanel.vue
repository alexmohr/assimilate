<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { runMaintenance, updateMaintenance } from '../api/appendOnly'
import { extractError } from '../utils/error'
import { formatDate } from '../utils/format'
import { cronToHuman } from '../utils/cron'
import { useKeepArchive } from '../composables/useKeepArchive'
import { useToast } from '../composables/useToast'
import { useSystemModeStore } from '../stores/systemMode'
import { MAX_DELETION_DELAY_DAYS } from '../utils/appendOnly'
import CronBuilder from './CronBuilder.vue'
import DeleteArchiveNowDialog from './DeleteArchiveNowDialog.vue'
import PaneRow from './PaneRow.vue'
import RepoMaintenanceRuns from './RepoMaintenanceRuns.vue'
import RepoMaintenanceSnapshot from './RepoMaintenanceSnapshot.vue'
import RepoMaintenanceStopped from './RepoMaintenanceStopped.vue'
import RepoUndoStatus from './RepoUndoStatus.vue'
import ToggleSwitch from './ToggleSwitch.vue'
import type { AppendOnlyStatusResponse, MaintenanceSettingsResponse } from '../types/generated'

/**
 * Maintenance for an append-only repository: the server connects with its
 * full-access key, compares borg's archive list with its own, checks the
 * repository, applies each schedule's retention and compacts. If an archive
 * vanished that Assimilate did not delete, it stops before writing anything.
 */
const props = defineProps<{
  repoId: number
  status: AppendOnlyStatusResponse
  maintenance: MaintenanceSettingsResponse
  /** Whether a maintenance run is in progress right now. */
  running: boolean
}>()

const emit = defineEmits<{ status: [value: AppendOnlyStatusResponse]; changed: [] }>()

const { success: toastSuccess, error: toastError } = useToast()

const cron = ref(props.maintenance.cron_expression)
const checkBeforePrune = ref(props.maintenance.check_before_prune)
/** Empty while the field is, which a number input reports as ''. */
const delayDays = ref<number | ''>(props.maintenance.deletion_delay_days)
const password = ref('')
const saving = ref(false)
const saveError = ref<string | null>(null)
const starting = ref(false)
const { keeping, keep: keepQueued } = useKeepArchive()
const systemMode = useSystemModeStore()
/** The queued archive to delete without waiting any longer. */
const deletingNow = ref<string | null>(null)

// Undoing deletes and maintenance both work on the whole repository.
const busy = computed<boolean>(() => props.running || props.status.undo?.state === 'running')

// A refresh from the server replaces what the form shows, unless the user is
// part-way through an edit - that is what `dirty` is for.
const dirty = computed<boolean>(
  () =>
    cron.value !== props.maintenance.cron_expression ||
    checkBeforePrune.value !== props.maintenance.check_before_prune ||
    delayDays.value !== props.maintenance.deletion_delay_days,
)

const delayValid = computed<boolean>(
  () =>
    Number.isInteger(delayDays.value) &&
    Number(delayDays.value) >= 0 &&
    Number(delayDays.value) <= MAX_DELETION_DELAY_DAYS,
)

// Shortening it would let a stolen session delete archives sooner, so the
// server asks for the password. The desktop app has none anybody knows.
const needsPassword = computed<boolean>(
  () =>
    delayValid.value &&
    Number(delayDays.value) < props.maintenance.deletion_delay_days &&
    !systemMode.isDesktop,
)

watch(
  () => props.maintenance,
  (next, prev) => {
    if (
      cron.value === prev.cron_expression &&
      checkBeforePrune.value === prev.check_before_prune &&
      delayDays.value === prev.deletion_delay_days
    ) {
      cron.value = next.cron_expression
      checkBeforePrune.value = next.check_before_prune
      delayDays.value = next.deletion_delay_days
    }
  },
)

async function save(): Promise<void> {
  saving.value = true
  saveError.value = null
  try {
    emit(
      'status',
      await updateMaintenance(props.repoId, {
        cron_expression: cron.value,
        check_before_prune: checkBeforePrune.value,
        deletion_delay_days: Number(delayDays.value),
        current_password: needsPassword.value ? password.value : null,
      }),
    )
    password.value = ''
    toastSuccess('Maintenance schedule saved.')
  } catch (e: unknown) {
    saveError.value = extractError(e)
  } finally {
    saving.value = false
  }
}

function discard(): void {
  cron.value = props.maintenance.cron_expression
  checkBeforePrune.value = props.maintenance.check_before_prune
  delayDays.value = props.maintenance.deletion_delay_days
  password.value = ''
  saveError.value = null
}

async function runNow(): Promise<void> {
  starting.value = true
  try {
    await runMaintenance(props.repoId)
    toastSuccess('Maintenance started.')
    emit('changed')
  } catch (e: unknown) {
    toastError(extractError(e))
  } finally {
    starting.value = false
  }
}

function keep(archiveName: string): Promise<void> {
  return keepQueued(props.repoId, archiveName, () => emit('changed'))
}
</script>

<template>
  <div class="panel-stack">
    <div class="pane-head">
      <p class="pane-lede">
        The server connects with the maintenance key, compares borg's archive list with
        Assimilate's, checks the repository, applies every schedule's retention policy and compacts.
        If something was deleted that Assimilate did not delete, it stops before writing anything.
      </p>
      <button
        type="button"
        class="btn btn-primary"
        :disabled="starting || busy || maintenance.stopped !== null"
        :title="maintenance.stopped ? 'Undo or accept the deletes first' : undefined"
        @click="runNow"
      >
        {{ starting || running ? 'Running...' : 'Run maintenance now' }}
      </button>
    </div>

    <RepoMaintenanceStopped
      v-if="maintenance.stopped"
      :repo-id="repoId"
      :stopped="maintenance.stopped"
      :busy="busy"
      @status="emit('status', $event)"
      @changed="emit('changed')"
    />
    <RepoUndoStatus
      v-if="status.undo"
      :repo-id="repoId"
      :undo="status.undo"
      @changed="emit('changed')"
    />

    <div class="pane-rows">
      <PaneRow
        title="Run"
        stack
        help="maintenance schedule"
      >
        <template #help>
          When the server prunes, compacts and checks the repository. Server time. Archives you
          delete do not wait for this, only for the days below.
        </template>
        <CronBuilder v-model="cron" />
        <p class="field-hint">{{ cronToHuman(cron) || cron }}</p>
      </PaneRow>
      <PaneRow
        title="Check before pruning"
        hint="borg check --repository-only"
      >
        <ToggleSwitch
          v-model="checkBeforePrune"
          label="Check before pruning"
        />
      </PaneRow>
      <PaneRow
        title="Keep deleted archives for"
        label-for="deletion-delay-days"
        hint="days"
        help="keeping deleted archives"
      >
        <template #help>
          An archive somebody deletes is only really deleted after this many days. Until then you
          can keep it, or delete it now to free its space. 0 deletes right away. A change applies to
          archives deleted from then on.
        </template>
        <input
          id="deletion-delay-days"
          v-model.number="delayDays"
          class="input"
          type="number"
          min="0"
          :max="MAX_DELETION_DELAY_DAYS"
          step="1"
        />
      </PaneRow>
      <PaneRow
        v-if="needsPassword"
        title="Your password"
        label-for="deletion-delay-password"
        hint="Needed to keep deleted archives for less time"
      >
        <input
          id="deletion-delay-password"
          v-model="password"
          class="input"
          type="password"
          autocomplete="current-password"
        />
      </PaneRow>
      <PaneRow title="Next run">
        <span v-if="maintenance.next_run_at">{{ formatDate(maintenance.next_run_at) }}</span>
        <span
          v-else
          class="muted"
        >
          Not scheduled
        </span>
      </PaneRow>
      <PaneRow title="Last run">
        <span v-if="maintenance.last_run_at">{{ formatDate(maintenance.last_run_at) }}</span>
        <span
          v-else
          class="muted"
        >
          Never
        </span>
      </PaneRow>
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
        type="button"
        class="btn btn-primary"
        :disabled="saving || !delayValid || (needsPassword && password === '')"
        @click="save"
      >
        {{ saving ? 'Saving...' : 'Save schedule' }}
      </button>
    </div>

    <RepoMaintenanceSnapshot
      :repo-id="repoId"
      :status="status"
      :snapshot="maintenance.snapshot"
      @status="emit('status', $event)"
    />

    <RepoMaintenanceRuns
      :pending="status.pending_deletions"
      :runs="status.recent_runs"
      :busy="keeping"
      @keep="keep"
      @delete-now="deletingNow = $event"
    />

    <DeleteArchiveNowDialog
      :repo-id="repoId"
      :archive-name="deletingNow"
      @close="deletingNow = null"
      @started="emit('changed')"
    />
  </div>
</template>
