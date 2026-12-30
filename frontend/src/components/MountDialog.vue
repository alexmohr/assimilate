<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import BaseModal from './BaseModal.vue'
import ModalFormActions from './ModalFormActions.vue'
import { listAgents } from '../api/agents'
import { mountArchive } from '../api/mounts'
import { useAsyncAction } from '../composables/useAsyncAction'
import { useSystemModeStore } from '../stores/systemMode'
import type { AgentRow } from '../types/agent'
import type { ArchiveEntryResponse, ArchiveMount, RestorePolicy } from '../types/generated'
import { resolveArchiveDomain, resolveArchiveHost } from '../utils/archiveHost'
import {
  DEFAULT_IDLE_MINUTES,
  idleTimeoutError,
  MAX_IDLE_MINUTES,
  MIN_IDLE_MINUTES,
  mountPointError,
} from '../utils/mounts'

/**
 * Where an archive is mounted: on which connected agent, one archive or all
 * of the repository's, and for how long it may go unread. It opens on the
 * machine the archive came from.
 */
const props = defineProps<{
  open: boolean
  repoId: number
  archive: ArchiveEntryResponse
}>()

const emit = defineEmits<{ close: []; mounted: [mount: ArchiveMount] }>()

const systemMode = useSystemModeStore()
const agents = ref<AgentRow[]>([])
const agentId = ref<number | null>(null)
const wholeRepo = ref(false)
const mountPoint = ref('')
const idleMinutes = ref<number | string>(DEFAULT_IDLE_MINUTES)
const { loading: agentsLoading, error: agentsError, run: runAgentsLoad } = useAsyncAction()
const { loading: submitting, error, run: runSubmit } = useAsyncAction()

function agentLabel(agent: AgentRow): string {
  const name = agent.display_name ?? agent.hostname
  return agent.domain ? `${name} (${agent.domain})` : name
}

function restorePolicy(agent: AgentRow | undefined): RestorePolicy {
  return agent?.host_policy?.policy.restore ?? 'anywhere'
}

/** Why `agent` cannot mount anything now, or null when it can. */
function unavailable(agent: AgentRow): string | null {
  if (!agent.is_connected) return 'offline'
  return restorePolicy(agent) === 'off' ? "turned off in the host's policy" : null
}

const picked = computed(() => agents.value.find((agent) => agent.id === agentId.value))

/** A host that restores into its staging directory only picks the place itself. */
const placeIsFixed = computed(() => restorePolicy(picked.value) === 'staging')

const mountPointProblem = computed(() =>
  placeIsFixed.value ? null : mountPointError(mountPoint.value),
)

/** The desktop app's agent runs as its user, not as root, and mounts below the app's data. */
const mountPointHint = computed(() =>
  systemMode.isDesktop
    ? 'Left empty, the app makes one in its data folder. Only you can read the files.'
    : 'Left empty, the agent makes one under /run/assimilate/mounts. Only root can read the files.',
)

/** Where a host whose policy fixes the place mounts, since there is no field to say it. */
const fixedPlaceHint = computed(() =>
  systemMode.isDesktop
    ? "This host's policy lets the app mount only in its data folder. Only you can read the files."
    : "This host's policy lets the agent mount only in its own directory, by default under /run/assimilate/mounts. Only root can read the files.",
)

const idleProblem = computed(() => idleTimeoutError(idleMinutes.value))

const canSubmit = computed(
  () =>
    picked.value !== undefined && mountPointProblem.value === null && idleProblem.value === null,
)

async function loadAgents(): Promise<void> {
  await runAgentsLoad(async () => {
    agents.value = await listAgents()
    const host = resolveArchiveHost(props.archive)
    const domain = resolveArchiveDomain(props.archive) ?? null
    agentId.value =
      agents.value.find(
        (agent) =>
          agent.hostname === host &&
          (agent.domain ?? null) === domain &&
          unavailable(agent) === null,
      )?.id ?? null
  })
}

watch(
  () => props.open,
  (open) => {
    if (open) void loadAgents()
  },
  { immediate: true },
)

async function submit(): Promise<void> {
  const agent = picked.value
  if (agent === undefined || !canSubmit.value) return
  await runSubmit(async () => {
    const place = mountPoint.value.trim()
    const mount = await mountArchive(props.repoId, {
      agent_id: agent.id,
      ...(wholeRepo.value ? {} : { archive_name: props.archive.name }),
      ...(placeIsFixed.value || place === '' ? {} : { mount_point: place }),
      idle_timeout_minutes: Number(idleMinutes.value),
    })
    emit('mounted', mount)
    emit('close')
  })
}
</script>

<template>
  <BaseModal
    :open="open"
    title="Mount archive"
    docs="mounts"
    form
    @close="emit('close')"
    @submit="submit"
  >
    <div class="field">
      <label
        class="field-label"
        for="mount-agent"
        >Agent</label
      >
      <select
        id="mount-agent"
        v-model="agentId"
        class="input"
        :disabled="agentsLoading"
      >
        <option
          :value="null"
          disabled
        >
          {{ agentsLoading ? 'Loading...' : 'Pick an agent' }}
        </option>
        <option
          v-for="agent in agents"
          :key="agent.id"
          :value="agent.id"
          :disabled="unavailable(agent) !== null"
        >
          {{ agentLabel(agent) }}{{ unavailable(agent) === null ? '' : ` - ${unavailable(agent)}` }}
        </option>
      </select>
      <p class="field-hint">A Linux host with FUSE that backs up into this repository.</p>
    </div>

    <div class="field">
      <label
        class="field-label"
        for="mount-what"
        >What to mount</label
      >
      <select
        id="mount-what"
        v-model="wholeRepo"
        class="input"
      >
        <option :value="false">{{ archive.name }}</option>
        <option :value="true">All archives, one folder each</option>
      </select>
    </div>

    <div
      v-if="!placeIsFixed"
      class="field"
    >
      <label
        class="field-label"
        for="mount-point"
        >Mount point</label
      >
      <input
        id="mount-point"
        v-model="mountPoint"
        class="input mono"
        type="text"
        placeholder="Chosen by the agent"
        spellcheck="false"
        autocomplete="off"
        :aria-invalid="mountPointProblem !== null"
      />
      <p
        v-if="mountPointProblem"
        class="form-error"
      >
        {{ mountPointProblem }}
      </p>
      <p
        v-else
        class="field-hint"
      >
        {{ mountPointHint }}
      </p>
    </div>
    <div
      v-else
      class="field"
      data-testid="mount-fixed-place"
    >
      <span class="field-label">Mount point</span>
      <p class="field-hint">{{ fixedPlaceHint }}</p>
    </div>

    <div class="field">
      <label
        class="field-label"
        for="mount-idle"
        >Unmount when unused for (minutes)</label
      >
      <input
        id="mount-idle"
        v-model.number="idleMinutes"
        class="input field-narrow"
        type="number"
        :min="MIN_IDLE_MINUTES"
        :max="MAX_IDLE_MINUTES"
        :aria-invalid="idleProblem !== null"
      />
      <p
        v-if="idleProblem"
        class="form-error"
      >
        {{ idleProblem }}
      </p>
    </div>

    <p class="field-hint">
      While it is mounted, borg keeps the repository locked: backups and maintenance wait until it
      is unmounted. A mount ends after 8 hours at the latest.
    </p>

    <template #footer>
      <ModalFormActions
        :submitting="submitting"
        :disabled="!canSubmit"
        :error="error ?? agentsError"
        submit-label="Mount"
        submitting-label="Mounting..."
        @cancel="emit('close')"
      />
    </template>
  </BaseModal>
</template>
