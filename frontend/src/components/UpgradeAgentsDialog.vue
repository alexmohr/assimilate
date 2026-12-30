<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { computed, ref } from 'vue'
import BaseModal from './BaseModal.vue'
import ModalFormActions from './ModalFormActions.vue'
import UpgradeAgentsProgress from './UpgradeAgentsProgress.vue'
import UpgradeAgentsReview from './UpgradeAgentsReview.vue'
import {
  concurrencyFor,
  defaultSshForm,
  rolloutTitle,
  sshCredentials,
  sshReason,
  upgradeNote,
  upgradePlan,
  type UpgradeCandidate,
  type UpgradePace,
  type UpgradeSshForm,
} from '../utils/agentUpgrade'
import type { UseAgentUpgradeRolloutReturn } from '../composables/useAgentUpgradeRollout'
import type { AgentRow } from '../types/agent'
import type { UpgradeHostRequest, UpgradeSshCredentials } from '../types/generated'

/**
 * Upgrades every agent that is behind the server, in one rollout the server
 * runs. Opens on a review of the hosts - how each is upgraded and the SSH
 * login for those that need one - and once started follows the rollout
 * until it is done; reopened while one runs, it opens on that.
 *
 * The rollout itself is the caller's (`rollout`), so the Agents page can
 * show its progress with the dialog closed.
 */
const props = withDefaults(
  defineProps<{
    /** The agents behind the server's version. */
    agents: readonly AgentRow[]
    /** The version the hosts are upgraded to. */
    targetVersion: string
    /** Whether the server holds a signed build agents can update themselves to. */
    signedAgentAvailable: boolean
    /** Whether it holds the signed package Windows agents update themselves to. */
    signedWindowsAgentAvailable?: boolean
    /** Whether the user may upgrade over SSH. */
    canSsh: boolean
    /** The ids of agents running a backup now. */
    backingUp: ReadonlySet<number>
    rollout: UseAgentUpgradeRolloutReturn
    /** Which agents start selected; every one that can be upgraded when absent. */
    preselect?: readonly number[] | null
    /** Whether to offer the caller's SSH upgrade in place of a self-update (`useSsh`). */
    offerSsh?: boolean
  }>(),
  { signedWindowsAgentAvailable: false, preselect: null, offerSsh: false },
)

const emit = defineEmits<{ close: []; useSsh: [] }>()

const { status, starting, busy, error } = props.rollout

const candidates = computed<UpgradeCandidate[]>(() =>
  props.agents.map((agent) => {
    const plan = upgradePlan(agent, {
      signedAgentAvailable: props.signedAgentAvailable,
      signedWindowsAgentAvailable: props.signedWindowsAgentAvailable,
      canSsh: props.canSsh,
    })
    return {
      agent,
      plan,
      note: upgradeNote(agent, plan, props.backingUp.has(agent.id)),
      sshReason: sshReason(agent, plan),
    }
  }),
)

const selected = ref<number[]>(
  candidates.value
    .filter((c) => c.plan.kind !== 'locked')
    .map((c) => c.agent.id)
    .filter((id) => props.preselect === null || props.preselect.includes(id)),
)

const sshForms = ref<Record<number, UpgradeSshForm>>(
  Object.fromEntries(
    candidates.value
      .filter((c) => c.plan.kind === 'ssh')
      .map((c) => [c.agent.id, defaultSshForm(c.agent)]),
  ),
)

const pace = ref<UpgradePace>('two')

/** The review until a rollout exists: one already running, or the one started here. */
const showProgress = computed(() => status.value !== null)

/** Not while a rollout runs: it may be upgrading this very host. */
const showSshOffer = computed(
  () => props.offerSsh && (status.value === null || status.value.state === 'finished'),
)

const title = computed(() =>
  status.value === null ? 'Upgrade agents' : rolloutTitle(status.value),
)

const submitLabel = computed(() =>
  selected.value.length === 1 ? 'Upgrade 1 agent' : `Upgrade ${selected.value.length} agents`,
)

function hostRequest(candidate: UpgradeCandidate): UpgradeHostRequest | null {
  const id = candidate.agent.id
  switch (candidate.plan.kind) {
    case 'locked':
      return null
    case 'self_update':
      return { agent_id: id, method: 'self_update', ssh: null }
    case 'ssh':
      return {
        agent_id: id,
        method: 'ssh',
        ssh: sshCredentials(sshForms.value[id] ?? defaultSshForm(candidate.agent)),
      }
  }
}

async function start(): Promise<void> {
  const hosts = candidates.value
    .filter((c) => selected.value.includes(c.agent.id))
    .map(hostRequest)
    .filter((h): h is UpgradeHostRequest => h !== null)
  if (hosts.length === 0) return
  await props.rollout.start({ hosts, concurrency: concurrencyFor(pace.value, hosts.length) })
}

function retry(agentId: number, ssh: UpgradeSshCredentials | null): void {
  void props.rollout.retry(agentId, ssh)
}

/** "Done" forgets a finished rollout, so the Agents page stops showing it. */
async function done(): Promise<void> {
  await props.rollout.dismiss()
  emit('close')
}
</script>

<template>
  <BaseModal
    :open="true"
    :title="title"
    docs="agentUpgrade"
    size="lg"
    @close="emit('close')"
  >
    <UpgradeAgentsProgress
      v-if="showProgress && status"
      :rollout="status"
      :ssh-defaults="sshForms"
      :busy="busy"
      @retry="retry"
    />
    <UpgradeAgentsReview
      v-else
      v-model:selected="selected"
      v-model:ssh-forms="sshForms"
      v-model:pace="pace"
      :candidates="candidates"
      :target-version="targetVersion"
      :signed-agent-available="signedAgentAvailable"
    />
    <div
      v-if="showSshOffer"
      class="upgrade-ssh-offer"
    >
      <span class="field-hint">
        The host cannot fetch the build from this server, or needs a new bundled borg?
      </span>
      <button
        type="button"
        class="btn btn-sm btn-ghost"
        @click="emit('useSsh')"
      >
        Upgrade over SSH instead
      </button>
    </div>

    <template #footer>
      <ModalFormActions
        v-if="!showProgress"
        :submitting="starting"
        :disabled="selected.length === 0"
        :error="error"
        :submit-label="submitLabel"
        submitting-label="Starting..."
        type="button"
        @cancel="emit('close')"
        @confirm="start"
      />
      <template v-else-if="status">
        <div
          v-if="error"
          class="form-error"
        >
          {{ error }}
        </div>
        <template v-if="status.state === 'finished'">
          <button
            type="button"
            class="btn btn-primary"
            @click="done"
          >
            Done
          </button>
        </template>
        <template v-else>
          <button
            type="button"
            class="btn"
            :disabled="busy || status.state === 'stopping'"
            @click="rollout.stop"
          >
            {{ status.state === 'stopping' ? 'Stopping...' : 'Stop after current hosts' }}
          </button>
          <button
            type="button"
            class="btn btn-ghost"
            @click="emit('close')"
          >
            Close
          </button>
        </template>
      </template>
    </template>
  </BaseModal>
</template>

<style scoped>
.upgrade-ssh-offer {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: var(--space-3);
  margin-top: var(--space-6);
}
</style>
