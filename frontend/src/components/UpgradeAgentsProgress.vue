<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { computed, reactive, ref } from 'vue'
import { ArrowRight, Check, X } from '@lucide/vue'
import BaseSpinner from './BaseSpinner.vue'
import UpgradeSshFields from './UpgradeSshFields.vue'
import {
  DEFAULT_SSH_PORT,
  hostStateLabel,
  isHostBusy,
  rolloutSummary,
  sshCredentials,
  type UpgradeSshForm,
} from '../utils/agentUpgrade'
import type {
  UpgradeHostStatus,
  UpgradeRolloutResponse,
  UpgradeSshCredentials,
} from '../types/generated'

/**
 * The progress step of the upgrade dialog: how many hosts are done, and where
 * each one stands, with a Retry on each that failed. A host upgraded over SSH
 * can take a new login for its retry - the first one may be why it failed.
 */
const props = defineProps<{
  rollout: UpgradeRolloutResponse
  /** The login each SSH host started with, to prefill its retry. */
  sshDefaults: Readonly<Record<number, UpgradeSshForm>>
  /** True while a retry or stop is in flight. */
  busy: boolean
}>()

const emit = defineEmits<{
  retry: [agentId: number, ssh: UpgradeSshCredentials | null]
}>()

const summary = computed(() => rolloutSummary(props.rollout))

const percent = computed(() =>
  summary.value.total === 0 ? 0 : Math.round((summary.value.done / summary.value.total) * 100),
)

/** The SSH host whose retry login is open, if any; one at a time. */
const editing = ref<number | null>(null)
const retryForms = reactive<Record<number, UpgradeSshForm>>({})

function hostLabel(host: UpgradeHostStatus): string {
  return host.domain ? `${host.hostname} (${host.domain})` : host.hostname
}

function retry(host: UpgradeHostStatus): void {
  if (host.method === 'self_update') {
    emit('retry', host.agent_id, null)
    return
  }
  if (editing.value !== host.agent_id) {
    retryForms[host.agent_id] = {
      ...(props.sshDefaults[host.agent_id] ?? {
        user: 'root',
        password: '',
        port: DEFAULT_SSH_PORT,
      }),
    }
    editing.value = host.agent_id
    return
  }
  emit('retry', host.agent_id, sshCredentials(retryForms[host.agent_id]))
  editing.value = null
}

function versionFrom(host: UpgradeHostStatus): string {
  return host.from_version ?? 'unknown'
}
</script>

<template>
  <div class="upgrade-progress">
    <div class="upgrade-progress-summary">
      <span data-testid="upgrade-summary"
        >{{ summary.done }} of {{ summary.total }} upgraded to
        <span class="mono">{{ rollout.target_version }}</span></span
      >
      <div
        class="progress-track"
        role="progressbar"
        aria-label="Hosts upgraded"
        :aria-valuenow="summary.done"
        aria-valuemin="0"
        :aria-valuemax="summary.total"
      >
        <div
          class="progress-bar"
          :class="{ 'progress-bar--warning': summary.failed > 0 }"
          :style="{ width: `${percent}%` }"
        />
      </div>
    </div>

    <ul class="upgrade-progress-hosts">
      <li
        v-for="host in rollout.hosts"
        :key="host.agent_id"
        class="upgrade-progress-host"
        :data-hostname="host.hostname"
        :data-state="host.state"
      >
        <div class="upgrade-progress-row">
          <span class="upgrade-progress-icon">
            <BaseSpinner
              v-if="isHostBusy(host.state)"
              size="sm"
              :label="hostStateLabel(host)"
            />
            <Check
              v-else-if="host.state === 'done'"
              :size="16"
              class="upgrade-progress-icon--done"
            />
            <X
              v-else-if="host.state === 'failed'"
              :size="16"
              class="upgrade-progress-icon--failed"
            />
            <span
              v-else
              class="status-dot"
            />
          </span>
          <span class="upgrade-progress-text">
            <span class="upgrade-progress-name">{{ hostLabel(host) }}</span>
            <span
              class="field-hint"
              :class="{ 'upgrade-progress-error': host.state === 'failed' }"
              >{{ hostStateLabel(host) }}</span
            >
          </span>
          <span class="upgrade-progress-versions mono">
            {{ versionFrom(host) }}
            <ArrowRight :size="12" />
            {{ rollout.target_version }}
          </span>
          <button
            v-if="host.state === 'failed'"
            type="button"
            class="btn btn-sm"
            :disabled="busy"
            :aria-label="`Retry ${hostLabel(host)}`"
            @click="retry(host)"
          >
            {{ editing === host.agent_id ? 'Retry with this login' : 'Retry' }}
          </button>
        </div>
        <UpgradeSshFields
          v-if="host.state === 'failed' && editing === host.agent_id && retryForms[host.agent_id]"
          v-model="retryForms[host.agent_id]"
          :id-prefix="`upgrade-retry-${host.agent_id}`"
          :host="hostLabel(host)"
          :default-host="host.hostname"
          class="upgrade-progress-ssh"
        />
      </li>
    </ul>

    <p class="field-hint">
      The rollout runs on the server. Close this dialog any time; the Agents page shows its
      progress, and each step lands in the audit log.
    </p>
  </div>
</template>

<style scoped>
.upgrade-progress {
  display: flex;
  flex-direction: column;
  gap: var(--space-6);
}

.upgrade-progress-summary {
  display: flex;
  flex-direction: column;
  gap: var(--space-3);
  font-size: var(--fs-base);
  color: var(--text-primary);
}

.upgrade-progress-hosts {
  list-style: none;
  margin: 0;
  padding: 0;
  border-top: 1px solid var(--border);
}

.upgrade-progress-host {
  padding: var(--space-4) 0;
  border-bottom: 1px solid var(--border-subtle);
}

.upgrade-progress-row {
  display: flex;
  align-items: center;
  gap: var(--space-5);
}

.upgrade-progress-icon {
  display: flex;
  justify-content: center;
  width: var(--space-7);
  flex: none;
}

.upgrade-progress-icon--done {
  color: var(--success);
}

.upgrade-progress-icon--failed {
  color: var(--danger);
}

.upgrade-progress-text {
  display: flex;
  flex-direction: column;
  gap: var(--space-1);
  flex: 1;
  min-width: 0;
}

.upgrade-progress-name {
  font-weight: 500;
}

.upgrade-progress-error {
  color: var(--danger);
}

.upgrade-progress-versions {
  display: inline-flex;
  align-items: center;
  gap: var(--space-2);
  font-size: var(--fs-sm);
  color: var(--text-secondary);
}

.upgrade-progress-ssh {
  margin: var(--space-4) 0 0 var(--space-9);
}
</style>
