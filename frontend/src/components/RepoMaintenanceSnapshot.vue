<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { Copy } from '@lucide/vue'
import { setMaintenanceSnapshot, takeSnapshotNow } from '../api/appendOnly'
import { extractError } from '../utils/error'
import { useClipboard } from '../composables/useClipboard'
import { useToast } from '../composables/useToast'
import PaneRow from './PaneRow.vue'
import ToggleSwitch from './ToggleSwitch.vue'
import type { AppendOnlyStatusResponse, SnapshotLogin } from '../types/generated'

/**
 * The storage snapshot maintenance has taken before it writes anything: the
 * SSH login to ask for it, the line that login needs, and a way to try it.
 */
const props = defineProps<{
  repoId: number
  status: AppendOnlyStatusResponse
  /** The login that is saved, or null while no snapshots are taken. */
  snapshot: SnapshotLogin | null
}>()

const emit = defineEmits<{ status: [value: AppendOnlyStatusResponse] }>()

const { success: toastSuccess } = useToast()
const { copied, copy } = useClipboard()

const enabled = ref(false)
const host = ref('')
const port = ref(22)
const user = ref('')
const saving = ref(false)
const taking = ref(false)
const error = ref<string | null>(null)

/** Shows what is saved. The storage is most often the repository's own host. */
function reset(): void {
  enabled.value = props.snapshot !== null
  host.value = props.snapshot?.ssh_host ?? props.status.login.ssh_host
  port.value = props.snapshot?.ssh_port ?? 22
  user.value = props.snapshot?.ssh_user ?? ''
  error.value = null
}
reset()

const entered = computed<SnapshotLogin>(() => ({
  ssh_host: host.value.trim(),
  ssh_port: port.value,
  ssh_user: user.value.trim(),
}))
const complete = computed<boolean>(
  () => Boolean(entered.value.ssh_host) && Boolean(entered.value.ssh_user) && port.value > 0,
)

function isEntered(saved: SnapshotLogin | null): boolean {
  if (saved === null || !enabled.value) return (saved !== null) === enabled.value
  const { ssh_host: h, ssh_port: p, ssh_user: u } = entered.value
  return h === saved.ssh_host && p === saved.ssh_port && u === saved.ssh_user
}
const dirty = computed<boolean>(() => !isEntered(props.snapshot))

// A refresh from the server replaces what the form shows, unless the user is
// part-way through an edit.
watch(
  () => props.snapshot,
  (_, before) => {
    if (isEntered(before)) reset()
  },
)

/** What the storage's `authorized_keys` needs, but for the dataset's name. */
const line = computed<string | null>(() =>
  props.status.maintenance_key
    ? 'command="/usr/sbin/zfs snapshot -r POOL/DATASET@assimilate-$(date +%Y-%m-%d_00-00-%6N)",' +
      `restrict ${props.status.maintenance_key.authorized_keys_line}`
    : null,
)

async function save(): Promise<void> {
  saving.value = true
  error.value = null
  try {
    const login = enabled.value ? entered.value : null
    emit('status', await setMaintenanceSnapshot(props.repoId, { login }))
    toastSuccess(login ? 'Maintenance takes a snapshot first.' : 'Snapshots turned off.')
  } catch (e: unknown) {
    error.value = extractError(e)
  } finally {
    saving.value = false
  }
}

async function takeNow(): Promise<void> {
  taking.value = true
  error.value = null
  try {
    const { output } = await takeSnapshotNow(props.repoId, entered.value)
    toastSuccess(output ? `Snapshot taken: ${output}` : 'Snapshot taken.')
  } catch (e: unknown) {
    error.value = extractError(e)
  } finally {
    taking.value = false
  }
}
</script>

<template>
  <div class="panel">
    <h3 class="panel-title">Storage snapshot</h3>
    <div class="pane-rows">
      <PaneRow
        title="Take a snapshot first"
        help="snapshot before maintenance"
      >
        <template #help>
          Before a run deletes, prunes or compacts, the server logs in to the storage and has it
          take a snapshot. If that fails, the run writes nothing. The storage decides how long
          snapshots are kept and removes them.
        </template>
        <ToggleSwitch
          v-model="enabled"
          label="Take a snapshot first"
        />
      </PaneRow>
      <template v-if="enabled">
        <PaneRow
          title="Storage host"
          label-for="snapshot-host"
        >
          <input
            id="snapshot-host"
            v-model="host"
            class="input"
            type="text"
          />
        </PaneRow>
        <PaneRow
          title="SSH port"
          label-for="snapshot-port"
        >
          <input
            id="snapshot-port"
            v-model.number="port"
            class="input"
            type="number"
            min="1"
            max="65535"
          />
        </PaneRow>
        <PaneRow
          title="SSH user"
          label-for="snapshot-user"
          :hint="`Not ${status.login.ssh_user}, the repository's own`"
        >
          <input
            id="snapshot-user"
            v-model="user"
            class="input"
            type="text"
          />
        </PaneRow>
        <PaneRow
          v-if="line"
          title="Line for this user"
          hint="authorized_keys on the storage; put in your dataset"
          stack
        >
          <pre class="detail-pre">{{ line }}</pre>
          <button
            type="button"
            class="btn btn-sm"
            @click="copy(line)"
          >
            <Copy :size="14" />
            {{ copied ? 'Copied' : 'Copy line' }}
          </button>
        </PaneRow>
      </template>
    </div>
    <div
      v-if="error"
      class="form-error"
      role="alert"
    >
      {{ error }}
    </div>
    <div
      v-if="enabled || dirty"
      class="panel-actions"
    >
      <button
        v-if="enabled"
        type="button"
        class="btn btn-ghost"
        :disabled="taking || saving || !complete"
        @click="takeNow"
      >
        {{ taking ? 'Taking a snapshot...' : 'Take a snapshot now' }}
      </button>
      <template v-if="dirty">
        <button
          type="button"
          class="btn btn-ghost"
          :disabled="saving"
          @click="reset"
        >
          Cancel
        </button>
        <button
          type="button"
          class="btn btn-primary"
          :disabled="saving || (enabled && !complete)"
          @click="save"
        >
          {{ saving ? 'Saving...' : 'Save snapshot settings' }}
        </button>
      </template>
    </div>
  </div>
</template>
