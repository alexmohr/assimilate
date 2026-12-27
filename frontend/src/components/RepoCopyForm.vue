<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { computed, onMounted, ref, watch } from 'vue'
import { updateRepoCopy } from '../api/repoCopy'
import { listRepos } from '../api/repos'
import { useAsyncAction } from '../composables/useAsyncAction'
import { useToast } from '../composables/useToast'
import CronBuilder from './CronBuilder.vue'
import PaneRow from './PaneRow.vue'
import ToggleSwitch from './ToggleSwitch.vue'
import type { Repo } from '../types/repo'
import type { RepoCopyResponse, UpdateRepoCopyRequest } from '../types/generated'

/** Which repository the archives are copied to, and when. */
const props = defineProps<{
  repoId: number
  /** What is stored, or null while nothing is set up. */
  copy: RepoCopyResponse | null
}>()

const emit = defineEmits<{ saved: [value: RepoCopyResponse | null]; remove: [] }>()

interface CopyForm extends Omit<UpdateRepoCopyRequest, 'target_repo_id' | 'max_lag_hours'> {
  target_repo_id: number | ''
  max_lag_hours: number | ''
}

const NEW_COPY: CopyForm = {
  target_repo_id: '',
  enabled: true,
  after_backup: true,
  cron_expression: '0 5 * * *',
  max_lag_hours: 48,
}

function stored(copy: RepoCopyResponse | null): CopyForm {
  if (!copy) return { ...NEW_COPY }
  const { target_repo_id, enabled, after_backup, cron_expression, max_lag_hours } = copy
  return {
    target_repo_id,
    enabled,
    after_backup,
    cron_expression,
    max_lag_hours: max_lag_hours ?? '',
  }
}

const { success: toastSuccess } = useToast()
const { loading: saving, error: saveError, run } = useAsyncAction()
const { error: reposError, run: loadRepos } = useAsyncAction()

const draft = ref<CopyForm>(stored(props.copy))
const repos = ref<Repo[]>([])
const targets = computed<Repo[]>(() => repos.value.filter((repo) => repo.id !== props.repoId))

const differs = (copy: RepoCopyResponse | null): boolean =>
  JSON.stringify(draft.value) !== JSON.stringify(stored(copy))
const dirty = computed<boolean>(() => differs(props.copy))
const movesAway = computed<boolean>(
  () => props.copy !== null && draft.value.target_repo_id !== props.copy.target_repo_id,
)

// A refresh from the server must not overwrite an edit in progress.
watch(
  () => props.copy,
  (_next, prev) => {
    if (!differs(prev)) draft.value = stored(props.copy)
  },
)

onMounted(() =>
  loadRepos(async () => {
    repos.value = await listRepos()
  }),
)

function reset(): void {
  draft.value = stored(props.copy)
  saveError.value = null
}

async function save(): Promise<void> {
  const { target_repo_id, max_lag_hours, ...rest } = draft.value
  if (target_repo_id === '') return
  await run(async () => {
    const saved = await updateRepoCopy(props.repoId, {
      ...rest,
      target_repo_id,
      max_lag_hours: max_lag_hours === '' ? null : max_lag_hours,
    })
    draft.value = stored(saved)
    emit('saved', saved)
    toastSuccess('Repository copy saved.')
  })
}
</script>

<template>
  <form
    class="panel-stack"
    @submit.prevent="save"
  >
    <div class="pane-rows">
      <PaneRow
        title="Copy to"
        label-for="repo-copy-target"
        :hint="movesAway ? 'Every archive is copied again to another repository' : undefined"
      >
        <select
          id="repo-copy-target"
          v-model="draft.target_repo_id"
          class="input select-input"
          required
        >
          <option
            value=""
            disabled
          >
            Choose a repository
          </option>
          <option
            v-for="target in targets"
            :key="target.id"
            :value="target.id"
          >
            {{ target.name }}
          </option>
        </select>
      </PaneRow>
      <PaneRow
        title="Copy by itself"
        help="copying by itself"
      >
        <template #help>
          Switched off, archives are only copied when you press Copy now, and no alert is sent when
          the copy gets old.
        </template>
        <ToggleSwitch
          v-model="draft.enabled"
          label="Copy by itself"
        />
      </PaneRow>
      <PaneRow title="Copy after each backup">
        <ToggleSwitch
          v-model="draft.after_backup"
          label="Copy after each backup"
        />
      </PaneRow>
      <PaneRow
        title="Copy"
        stack
        hint="Server time"
      >
        <CronBuilder v-model="draft.cron_expression" />
      </PaneRow>
      <PaneRow
        title="Alert when behind"
        label-for="repo-copy-lag"
        hint="Hours since every archive was copied. Leave empty for no alert"
      >
        <input
          id="repo-copy-lag"
          v-model.number="draft.max_lag_hours"
          class="input"
          type="number"
          min="1"
          max="8760"
        />
      </PaneRow>
    </div>
    <div
      v-if="saveError ?? reposError"
      class="form-error"
      role="alert"
    >
      {{ saveError ?? reposError }}
    </div>
    <div class="panel-actions">
      <button
        v-if="copy"
        type="button"
        class="btn btn-danger"
        :disabled="saving"
        @click="emit('remove')"
      >
        Remove
      </button>
      <button
        v-if="dirty"
        type="button"
        class="btn btn-ghost"
        :disabled="saving"
        @click="reset"
      >
        Cancel
      </button>
      <button
        type="submit"
        class="btn btn-primary"
        :disabled="saving || !dirty"
      >
        {{ saving ? 'Saving...' : 'Save' }}
      </button>
    </div>
  </form>
</template>
