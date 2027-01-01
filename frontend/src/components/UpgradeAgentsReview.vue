<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { computed } from 'vue'
import { ArrowRight, ShieldCheck } from '@lucide/vue'
import BaseSegmented, { type SegmentedOption } from './BaseSegmented.vue'
import UpgradeSshFields from './UpgradeSshFields.vue'
import type { UpgradeCandidate, UpgradePace, UpgradeSshForm } from '../utils/agentUpgrade'
import { refusesSshInstall } from '../utils/hostPolicy'

/**
 * The review step of the upgrade dialog: what runs now and what it becomes,
 * one row per host that is behind with how it will be upgraded, an SSH login
 * for each host that needs one, and how many to upgrade at once.
 */
const props = defineProps<{
  candidates: readonly UpgradeCandidate[]
  targetVersion: string
  /** Whether the server holds a signed build agents can update themselves to. */
  signedAgentAvailable: boolean
}>()

const selected = defineModel<number[]>('selected', { required: true })
const sshForms = defineModel<Record<number, UpgradeSshForm>>('sshForms', { required: true })
const pace = defineModel<UpgradePace>('pace', { required: true })

const PACE_OPTIONS: readonly SegmentedOption<UpgradePace>[] = [
  { value: 'one', label: 'One at a time' },
  { value: 'two', label: '2 at a time' },
  { value: 'all', label: 'All at once' },
]

/** Every version the hosts run now, oldest last, each once. */
const installedVersions = computed<string[]>(() => {
  const versions = new Set<string>()
  for (const c of props.candidates) {
    if (c.agent.agent_version !== null) versions.add(c.agent.agent_version)
  }
  return [...versions].sort((a, b) => b.localeCompare(a, undefined, { numeric: true }))
})

const selectable = computed(() => props.candidates.filter((c) => c.plan.kind !== 'locked'))

const selfUpdating = computed(
  () =>
    props.candidates.filter(
      (c) => c.plan.kind === 'self_update' && selected.value.includes(c.agent.id),
    ).length,
)

function isSelected(candidate: UpgradeCandidate): boolean {
  return selected.value.includes(candidate.agent.id)
}

function toggle(candidate: UpgradeCandidate, on: boolean): void {
  const id = candidate.agent.id
  selected.value = on ? [...selected.value, id] : selected.value.filter((s) => s !== id)
}

function needsLogin(candidate: UpgradeCandidate): boolean {
  return candidate.plan.kind === 'ssh' && isSelected(candidate)
}

function updatesOff(candidate: UpgradeCandidate): boolean {
  return candidate.agent.host_policy?.policy.updates === 'off'
}

function methodLabel(candidate: UpgradeCandidate): string {
  switch (candidate.plan.kind) {
    case 'self_update':
      return 'Self-update'
    case 'ssh':
      return `SSH · ${sshForms.value[candidate.agent.id]?.user || 'root'}`
    case 'locked':
      return refusesSshInstall(candidate.agent.host_policy) && !updatesOff(candidate)
        ? 'By hand'
        : 'Locked by host'
  }
}

function methodClass(candidate: UpgradeCandidate): string {
  switch (candidate.plan.kind) {
    case 'self_update':
      return 'badge--success'
    case 'ssh':
      return 'badge--warning'
    case 'locked':
      return 'badge--neutral'
  }
}

function hostLabel(candidate: UpgradeCandidate): string {
  const { hostname, domain } = candidate.agent
  return domain ? `${hostname} (${domain})` : hostname
}
</script>

<template>
  <div class="upgrade-review">
    <div class="upgrade-all-hero">
      <div class="upgrade-all-hero-side">
        <span class="group-label">Installed versions</span>
        <span class="upgrade-all-hero-from mono">{{ installedVersions.join(', ') }}</span>
      </div>
      <ArrowRight
        :size="16"
        class="upgrade-all-hero-arrow"
      />
      <div class="upgrade-all-hero-side">
        <span class="group-label">Upgrade to</span>
        <span class="upgrade-all-hero-to mono">{{ targetVersion }}</span>
      </div>
      <span
        class="upgrade-all-hero-count muted"
        data-testid="upgrade-selected-count"
        >{{ selected.length }} of {{ candidates.length }} hosts selected</span
      >
    </div>

    <div
      v-if="selfUpdating > 0"
      class="callout callout--success"
      data-testid="upgrade-self-update-note"
    >
      <ShieldCheck :size="16" />
      <p>
        No credentials needed for {{ selfUpdating }} {{ selfUpdating === 1 ? 'host' : 'hosts' }}.
        Each agent fetches <span class="mono">{{ targetVersion }}</span> from this server; a
        root-owned updater on the host, or on Windows the agent's service, checks the signature
        against the release key built into the agent, then swaps the binary. The server relays
        updates but cannot forge them.
      </p>
    </div>

    <fieldset class="upgrade-hosts">
      <legend class="group-label">Hosts</legend>
      <div
        v-for="candidate in candidates"
        :key="candidate.agent.id"
        class="upgrade-host"
        :class="{ 'upgrade-host--locked': candidate.plan.kind === 'locked' }"
        :data-hostname="candidate.agent.hostname"
      >
        <label class="upgrade-host-row">
          <input
            type="checkbox"
            :checked="isSelected(candidate)"
            :disabled="candidate.plan.kind === 'locked'"
            :aria-label="`Upgrade ${hostLabel(candidate)}`"
            @change="toggle(candidate, ($event.target as HTMLInputElement).checked)"
          />
          <span class="upgrade-host-text">
            <span class="upgrade-host-name"
              >{{ candidate.agent.hostname
              }}<span
                v-if="candidate.agent.domain"
                class="muted"
              >
                ({{ candidate.agent.domain }})</span
              ></span
            >
            <span class="field-hint">{{ candidate.note }}</span>
            <span
              v-if="candidate.sshReason && candidate.sshReason !== candidate.note"
              class="field-hint"
              >{{ candidate.sshReason }}</span
            >
          </span>
          <span class="mono upgrade-host-version">{{ candidate.agent.agent_version }}</span>
          <span
            class="badge"
            :class="methodClass(candidate)"
            >{{ methodLabel(candidate) }}</span
          >
        </label>
        <UpgradeSshFields
          v-if="needsLogin(candidate) && sshForms[candidate.agent.id]"
          v-model="sshForms[candidate.agent.id]"
          :id-prefix="`upgrade-ssh-${candidate.agent.id}`"
          :host="hostLabel(candidate)"
          :default-host="candidate.agent.hostname"
          class="upgrade-host-ssh"
        />
      </div>
      <p
        v-if="selectable.some((c) => c.plan.kind === 'ssh')"
        class="field-hint"
      >
        <template v-if="signedAgentAvailable">
          One upgrade over SSH installs the updater; later updates need no credentials on Linux
          hosts with systemd.
        </template>
        <template v-else>
          This server's agent build is not signed, so every upgrade needs an SSH login until the
          server ships a signed one.
        </template>
        Leave Host empty to connect to the agent's hostname, or enter the name or address it is
        reached at, such as a fully qualified domain name. The password is used for this run only
        and never stored.
      </p>
    </fieldset>

    <div
      v-if="candidates.length > 1"
      class="upgrade-pace"
    >
      <span class="group-label">Rollout pace</span>
      <BaseSegmented
        v-model="pace"
        :options="PACE_OPTIONS"
        label="Rollout pace"
      />
      <p class="field-hint">
        A host that fails doesn't stop the others; retry it from the progress view. Hosts backing up
        update once the backup finishes.
      </p>
    </div>
  </div>
</template>

<style scoped>
.upgrade-review {
  display: flex;
  flex-direction: column;
  gap: var(--space-6);
}

.upgrade-all-hero {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: var(--space-5) var(--space-6);
  padding: var(--space-6);
  border: 1px solid var(--border);
  border-radius: var(--radius);
  background: var(--accent-subtle);
}

.upgrade-all-hero-side {
  display: flex;
  flex-direction: column;
  gap: var(--space-2);
  min-width: 0;
}

.upgrade-all-hero-from {
  font-size: var(--fs-md);
  font-weight: 600;
  color: var(--text-secondary);
  overflow-wrap: anywhere;
}

.upgrade-all-hero-to {
  font-size: var(--fs-md);
  font-weight: 600;
  color: var(--accent);
}

.upgrade-all-hero-arrow {
  color: var(--text-muted);
  flex: none;
}

.upgrade-all-hero-count {
  margin-left: auto;
}

.upgrade-hosts {
  display: flex;
  flex-direction: column;
  gap: var(--space-3);
  border: 0;
  margin: 0;
  padding: 0;
  min-width: 0;
}

.upgrade-host {
  border-bottom: 1px solid var(--border-subtle);
  padding: var(--space-3) 0;
}

.upgrade-host-row {
  display: flex;
  align-items: center;
  gap: var(--space-5);
  cursor: pointer;
}

.upgrade-host--locked .upgrade-host-row {
  cursor: default;
  opacity: 0.7;
}

.upgrade-host-text {
  display: flex;
  flex-direction: column;
  gap: var(--space-1);
  flex: 1;
  min-width: 0;
}

.upgrade-host-name {
  font-weight: 500;
  color: var(--text-primary);
}

.upgrade-host-version {
  font-size: var(--fs-sm);
  color: var(--text-secondary);
}

.upgrade-host-ssh {
  margin: var(--space-4) 0 var(--space-2) var(--space-9);
}

.upgrade-pace {
  display: flex;
  flex-direction: column;
  align-items: flex-start;
  gap: var(--space-3);
}
</style>
