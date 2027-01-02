<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { computed, onMounted, ref, watch } from 'vue'
import { RefreshCw } from '@lucide/vue'
import {
  acceptRepoHostKey,
  listHostProviders,
  scanRepoHostKey,
  updateRepoHost,
  type RepoHost,
} from '../api/repoHosts'
import type { HostProvider, ProviderPreset } from '../types/generated'
import { extractError } from '../utils/error'
import { PROVIDER_DOCS } from '../utils/docs'
import { PROVIDER_LABELS } from '../utils/hostProvider'
import { useHostKeyCheck } from '../composables/useHostKeyCheck'
import { useToast } from '../composables/useToast'
import DocsLink from './DocsLink.vue'
import BaseModal from './BaseModal.vue'
import EditableSection from './EditableSection.vue'
import PaneRow from './PaneRow.vue'

/**
 * Where a repository host is reached, and the SSH host key that proves it is
 * the machine it was.
 *
 * Both belong to the machine rather than to any repository on it: a host has
 * one address, one port and one key, and a key accepted here is the one every
 * repository on the host is verified against. After a reinstall the new key is
 * accepted once, here, instead of once per repository - and never silently:
 * a key that does not match is refused until someone looks at it.
 */
const props = defineProps<{
  host: RepoHost
  canEdit: boolean
}>()

const emit = defineEmits<{ saved: [host: RepoHost] }>()

const { success: toastSuccess, error: toastError } = useToast()

const editing = ref(false)
const saving = ref(false)
const error = ref<string | null>(null)
const sshHost = ref('')
const sshPort = ref(22)
const provider = ref<HostProvider>('generic')
/** Empty until loaded: the provider can only be changed once its defaults are known. */
const presets = ref<ProviderPreset[]>([])
/** The port the chosen provider fixes, if it fixes one; the server refuses any other. */
const lockedPort = computed(
  () => presets.value.find((p) => p.provider === provider.value)?.defaults.ssh_port ?? null,
)
const providerOptions = computed<HostProvider[]>(() =>
  presets.value.length > 0 ? presets.value.map((p) => p.provider) : [props.host.provider],
)

const repoCount = computed(() => props.host.repositories.length)

const addressHint = computed(() =>
  repoCount.value === 1
    ? 'Applies to the 1 repository on this host. The host key is checked again on the next connection.'
    : `Applies to all ${repoCount.value} repositories on this host. The host key is checked again on the next connection.`,
)

function startEdit(): void {
  sshHost.value = props.host.ssh_host
  sshPort.value = props.host.ssh_port
  provider.value = props.host.provider
  error.value = null
  presets.value = []
  editing.value = true
  void loadPresets()
}

async function loadPresets(): Promise<void> {
  try {
    presets.value = await listHostProviders()
  } catch {
    // The server still refuses a wrong port; the field just stays editable.
    presets.value = []
  }
}

function useProviderPort(): void {
  sshPort.value = lockedPort.value ?? props.host.ssh_port
}

async function save(): Promise<void> {
  saving.value = true
  error.value = null
  try {
    const updated = await updateRepoHost(props.host.id, {
      ssh_host: sshHost.value.trim(),
      ssh_port: sshPort.value,
      ...(provider.value === props.host.provider ? {} : { provider: provider.value }),
    })
    editing.value = false
    emit('saved', updated)
  } catch (e: unknown) {
    error.value = extractError(e)
  } finally {
    saving.value = false
  }
}

/** `ssh-ed25519 AAAA...` splits into the key type and the key itself. */
const keyType = computed(() => props.host.ssh_host_key?.split(' ')[0] ?? null)
const keyBody = computed(() => props.host.ssh_host_key?.split(' ').slice(1).join(' ') ?? null)

const scanning = ref(false)
const scannedKey = ref<string | null>(null)
const accepting = ref(false)
const acceptError = ref<string | null>(null)

// The quiet scan this card runs when it opens; see `useHostKeyCheck`.
const { changedKey, check: checkKey } = useHostKeyCheck(() => ({
  hostId: props.host.id,
  pinnedKey: props.host.ssh_host_key,
  enabled: props.canEdit,
}))

watch(() => props.host.id, checkKey)
onMounted(checkKey)

function reviewChangedKey(): void {
  acceptError.value = null
  scannedKey.value = changedKey.value
}

async function scanKey(): Promise<void> {
  scanning.value = true
  try {
    const { ssh_host_key: key } = await scanRepoHostKey(props.host.id)
    if (key === props.host.ssh_host_key) {
      toastSuccess('The host presents the key already pinned for it')
      return
    }
    acceptError.value = null
    scannedKey.value = key
  } catch (e: unknown) {
    toastError(extractError(e))
  } finally {
    scanning.value = false
  }
}

async function acceptKey(): Promise<void> {
  const key = scannedKey.value
  if (!key) return
  accepting.value = true
  acceptError.value = null
  try {
    await acceptRepoHostKey(props.host.id, key)
    scannedKey.value = null
    changedKey.value = null
    toastSuccess('SSH host key accepted')
    emit('saved', { ...props.host, ssh_host_key: key })
  } catch (e: unknown) {
    acceptError.value = extractError(e)
  } finally {
    accepting.value = false
  }
}
</script>

<template>
  <div>
    <EditableSection
      label="Address"
      :editing="editing"
      :can-edit="canEdit"
      :saving="saving"
      :error="error"
      @edit="startEdit"
      @cancel="editing = false"
      @save="save"
    >
      <template #view>
        <dl class="info-grid">
          <dt>Hostname</dt>
          <dd class="mono">{{ host.ssh_host }}</dd>
          <dt>SSH port</dt>
          <dd class="mono">{{ host.ssh_port }}</dd>
          <dt>Provider</dt>
          <dd class="provider">
            <span data-testid="host-provider">{{ PROVIDER_LABELS[host.provider] }}</span>
            <DocsLink :topic="PROVIDER_DOCS[host.provider]" />
          </dd>
        </dl>
      </template>
      <template #edit>
        <div class="pane-rows">
          <PaneRow
            title="Hostname"
            label-for="repo-host-hostname"
            :hint="addressHint"
            stack
          >
            <input
              id="repo-host-hostname"
              v-model="sshHost"
              class="input mono"
              placeholder="nas.example.com"
            />
          </PaneRow>
          <PaneRow
            title="Provider"
            label-for="repo-host-provider"
            hint="Applies to every repository on this host."
          >
            <select
              id="repo-host-provider"
              v-model="provider"
              class="input"
              :disabled="presets.length === 0"
              @change="useProviderPort"
            >
              <option
                v-for="option in providerOptions"
                :key="option"
                :value="option"
              >
                {{ PROVIDER_LABELS[option] }}
              </option>
            </select>
          </PaneRow>
          <PaneRow
            title="SSH port"
            label-for="repo-host-port"
            :hint="lockedPort !== null ? 'Fixed by the provider.' : undefined"
          >
            <input
              id="repo-host-port"
              v-model.number="sshPort"
              class="input field-narrow"
              :disabled="lockedPort !== null"
              type="number"
              min="1"
              max="65535"
            />
          </PaneRow>
        </div>
      </template>
    </EditableSection>
  </div>

  <section class="pane-section">
    <div class="pane-section-head">
      <p class="group-label">SSH host key</p>
      <button
        v-if="canEdit"
        type="button"
        class="btn btn-sm btn-ghost"
        :disabled="scanning"
        @click="scanKey"
      >
        <RefreshCw
          :size="14"
          :class="{ spinning: scanning }"
        />
        {{ scanning ? 'Scanning...' : 'Scan key' }}
      </button>
    </div>
    <p
      v-if="changedKey"
      class="state-msg state-msg--inline state-warning"
    >
      The host now presents a different key than the one pinned for it.
      <button
        type="button"
        class="btn btn-sm btn-ghost btn-warning-text"
        @click="reviewChangedKey"
      >
        Review key
      </button>
    </p>
    <dl class="info-grid">
      <template v-if="host.ssh_host_key">
        <dt>Type</dt>
        <dd class="mono">{{ keyType }}</dd>
        <dt>Key</dt>
        <dd class="mono host-key">{{ keyBody }}</dd>
      </template>
      <template v-else>
        <dt>Key</dt>
        <dd>Not pinned yet</dd>
      </template>
    </dl>
    <p class="field-hint">
      Every repository on this host is verified against this key. A connection that presents another
      one is refused until the new key is accepted here.
    </p>
  </section>

  <BaseModal
    :open="scannedKey !== null"
    title="Accept SSH host key"
    docs="hostKeyChanged"
    @close="scannedKey = null"
  >
    <p>
      <code>{{ host.ssh_host }}</code> presents
      {{ host.ssh_host_key ? 'a different key than the one pinned for it' : 'this key' }}. Verify it
      before accepting: every repository on the host will trust it.
    </p>
    <div class="ssh-key-box mono">{{ scannedKey }}</div>
    <div
      v-if="acceptError"
      class="form-error"
    >
      {{ acceptError }}
    </div>
    <template #footer>
      <button
        class="btn btn-ghost"
        type="button"
        @click="scannedKey = null"
      >
        Cancel
      </button>
      <button
        class="btn btn-primary"
        type="button"
        :disabled="accepting"
        @click="acceptKey"
      >
        {{ accepting ? 'Accepting...' : 'Accept key' }}
      </button>
    </template>
  </BaseModal>
</template>

<style scoped>
.provider {
  display: flex;
  align-items: center;
  gap: var(--space-3);
}

.host-key {
  word-break: break-all;
}

.ssh-key-box {
  margin-top: var(--space-5);
  padding: var(--space-5);
  border: 1px solid var(--border);
  border-radius: var(--radius-sm);
  background: var(--bg-card);
  font-size: var(--fs-sm);
  line-height: 1.5;
  word-break: break-all;
}
</style>
