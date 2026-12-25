<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { updateOffsiteCopy } from '../api/offsite'
import { extractError } from '../utils/error'
import { useToast } from '../composables/useToast'
import CronBuilder from './CronBuilder.vue'
import PaneRow from './PaneRow.vue'
import ToggleSwitch from './ToggleSwitch.vue'
import type { RepoWithStats } from '../types/repo'
import type { OffsiteCopyResponse } from '../types/generated'

/** Where and when a repository is copied offsite. The secret is write-only. */
const props = defineProps<{
  repo: RepoWithStats
  /** What is stored, or null while nothing is set up. */
  copy: OffsiteCopyResponse | null
}>()

const emit = defineEmits<{ saved: [value: OffsiteCopyResponse | null]; remove: [] }>()

interface OffsiteForm {
  enabled: boolean
  endpoint: string
  region: string
  bucket: string
  prefix: string
  access_key_id: string
  cron_expression: string
  after_maintenance: boolean
  max_lag_hours: number | ''
}

const { success: toastSuccess } = useToast()

function stored(copy: OffsiteCopyResponse | null): OffsiteForm {
  return {
    enabled: copy?.enabled ?? true,
    endpoint: copy?.endpoint ?? '',
    region: copy?.region ?? 'us-east-1',
    bucket: copy?.bucket ?? '',
    prefix: copy?.prefix ?? `assimilate/repo-${props.repo.id}`,
    access_key_id: copy?.access_key_id ?? '',
    cron_expression: copy?.cron_expression ?? '0 5 * * *',
    after_maintenance: copy?.after_maintenance ?? true,
    max_lag_hours: copy ? (copy.max_lag_hours ?? '') : 48,
  }
}

const draft = ref<OffsiteForm>(stored(props.copy))
const secret = ref('')
const saving = ref(false)
const saveError = ref<string | null>(null)

function isDirty(copy: OffsiteCopyResponse | null): boolean {
  return secret.value !== '' || JSON.stringify(draft.value) !== JSON.stringify(stored(copy))
}

const dirty = computed<boolean>(() => isDirty(props.copy))

// The stored secret is only used with the server it was entered for.
const needsSecret = computed<boolean>(() => draft.value.endpoint !== props.copy?.endpoint)

function reset(): void {
  draft.value = stored(props.copy)
  secret.value = ''
  saveError.value = null
}

// A refresh from the server must not overwrite an edit in progress.
watch(
  () => props.copy,
  (_next, prev) => {
    if (!isDirty(prev)) reset()
  },
)

async function save(): Promise<void> {
  saving.value = true
  saveError.value = null
  try {
    const saved = await updateOffsiteCopy(props.repo.id, {
      ...draft.value,
      secret_access_key: secret.value === '' ? null : secret.value,
      max_lag_hours: draft.value.max_lag_hours === '' ? null : draft.value.max_lag_hours,
    })
    secret.value = ''
    draft.value = stored(saved)
    emit('saved', saved)
    toastSuccess('Offsite copy saved.')
  } catch (e: unknown) {
    saveError.value = extractError(e)
  } finally {
    saving.value = false
  }
}
</script>

<template>
  <form
    class="panel-stack"
    @submit.prevent="save"
  >
    <div class="pane-rows">
      <PaneRow
        title="Scheduled copies"
        help="scheduled copies"
      >
        <template #help>
          Switched off, the repository is only copied when you press Copy now, and no alert is sent
          when the copy gets old.
        </template>
        <ToggleSwitch
          v-model="draft.enabled"
          label="Scheduled copies"
        />
      </PaneRow>
      <PaneRow
        title="Endpoint"
        label-for="offsite-endpoint"
        hint="Without the bucket, for example https://s3.eu-central-1.amazonaws.com"
      >
        <input
          id="offsite-endpoint"
          v-model.trim="draft.endpoint"
          class="input"
          type="url"
          required
          placeholder="https://s3.example.com"
        />
      </PaneRow>
      <PaneRow
        title="Region"
        label-for="offsite-region"
        hint="us-east-1 if the provider names none"
      >
        <input
          id="offsite-region"
          v-model.trim="draft.region"
          class="input"
          type="text"
          required
        />
      </PaneRow>
      <PaneRow
        title="Bucket"
        label-for="offsite-bucket"
      >
        <input
          id="offsite-bucket"
          v-model.trim="draft.bucket"
          class="input"
          type="text"
          required
        />
      </PaneRow>
      <PaneRow
        title="Folder"
        label-for="offsite-prefix"
        help="folder in the bucket"
      >
        <template #help>
          Belongs to this repository alone and must be empty before the first copy. Another folder
          starts over with a full copy; the old one stays in the bucket.
        </template>
        <input
          id="offsite-prefix"
          v-model.trim="draft.prefix"
          class="input"
          type="text"
          required
        />
      </PaneRow>
      <PaneRow
        title="Access key ID"
        label-for="offsite-key-id"
      >
        <input
          id="offsite-key-id"
          v-model.trim="draft.access_key_id"
          class="input"
          type="text"
          required
          autocomplete="off"
        />
      </PaneRow>
      <PaneRow
        title="Secret access key"
        label-for="offsite-secret"
        :hint="needsSecret ? undefined : 'Leave empty to keep the stored one'"
      >
        <input
          id="offsite-secret"
          v-model="secret"
          class="input"
          type="password"
          :required="needsSecret"
          autocomplete="new-password"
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
        title="Copy after maintenance"
        help="copying after maintenance"
      >
        <template #help>
          Also copies once the server's own maintenance of an append-only repository succeeded.
        </template>
        <ToggleSwitch
          v-model="draft.after_maintenance"
          label="Copy after maintenance"
        />
      </PaneRow>
      <PaneRow
        title="Alert when behind"
        label-for="offsite-lag"
        hint="Hours since the last copy. Leave empty for no alert"
      >
        <input
          id="offsite-lag"
          v-model.number="draft.max_lag_hours"
          class="input"
          type="number"
          min="1"
          max="8760"
        />
      </PaneRow>
    </div>
    <div
      v-if="saveError"
      class="form-error"
      role="alert"
    >
      {{ saveError }}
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
