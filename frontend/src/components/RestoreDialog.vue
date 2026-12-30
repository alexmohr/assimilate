<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import BaseModal from './BaseModal.vue'
import BaseSpinner from './BaseSpinner.vue'
import { useAsyncAction } from '../composables/useAsyncAction'
import { listAgents } from '../api/agents'
import { restoreArchiveFiles } from '../api/archives'
import { resolveArchiveDomain, resolveArchiveHost } from '../utils/archiveHost'
import { formatDate } from '../utils/format'
import {
  destinationOf,
  folderError,
  pathWithoutDrive,
  stagingFolder,
  targetPath,
  withoutTrailingSlash,
  type RestoreLocation,
} from '../utils/restoreDestination'
import { RESTORE_STAGING_DIR, isInStagingDir, isWindowsHost } from '../utils/hostPolicy'
import type { ArchiveEntryResponse, RestorePolicy, RestoreRun } from '../types/generated'
import type { AgentRow } from '../types/agent'

/**
 * Where a restore goes, asked once, right before it starts: which agent, and
 * where on it - back where every path came from, or under one folder - with
 * the exact destination of each path spelled out underneath.
 *
 * It opens on the machine the archive was backed up from, original paths,
 * which is what a restore usually is; another agent or a folder is a choice
 * made here, in the open, rather than a field filled in somewhere else.
 */
const props = defineProps<{
  open: boolean
  repoId: number
  archive: ArchiveEntryResponse
  /** Archive paths to restore; empty restores the whole archive. */
  paths: readonly string[]
}>()

const emit = defineEmits<{ close: []; restored: [run: RestoreRun] }>()

/** How many destinations the preview spells out before summing up the rest. */
const PREVIEW_LIMIT = 5

const agents = ref<AgentRow[]>([])
const { loading: agentsLoading, error: agentsError, run: runAgentsLoad } = useAsyncAction()
const agentId = ref<number | null>(null)
const locationKind = ref<RestoreLocation['kind']>('original')
const folder = ref('')
const { loading: submitting, error, run: runSubmit } = useAsyncAction()

const sourceHost = computed(() => resolveArchiveHost(props.archive))
const sourceDomain = computed(() => resolveArchiveDomain(props.archive))

function isSource(agent: AgentRow): boolean {
  return (
    agent.hostname === sourceHost.value && (agent.domain ?? null) === (sourceDomain.value ?? null)
  )
}

/** Where the agent's host lets it restore to; an agent that never said allows anywhere. */
function restorePolicyOf(agent: AgentRow): RestorePolicy {
  return agent.host_policy?.policy.restore ?? 'anywhere'
}

function restoresOff(agent: AgentRow): boolean {
  return restorePolicyOf(agent) === 'off'
}

function agentLabel(agent: AgentRow): string {
  const name = agent.display_name ?? agent.hostname
  return agent.domain ? `${name} (${agent.domain})` : name
}

/** The machine the backup came from first, then whoever is online. */
const agentChoices = computed<AgentRow[]>(() =>
  [...agents.value].sort(
    (a, b) =>
      Number(isSource(b)) - Number(isSource(a)) ||
      Number(b.is_connected) - Number(a.is_connected) ||
      agentLabel(a).localeCompare(agentLabel(b)),
  ),
)

const agent = computed<AgentRow | null>(
  () => agents.value.find((a) => a.id === agentId.value) ?? null,
)

const restorePolicy = computed<RestorePolicy>(() =>
  agent.value ? restorePolicyOf(agent.value) : 'anywhere',
)

const windows = computed(() => agent.value !== null && isWindowsHost(agent.value.host_policy))

const folderProblem = computed<string | null>(() =>
  locationKind.value === 'folder' ? folderError(folder.value, windows.value) : null,
)

/** A path that was on no drive has no original place on a Windows host. */
const driveProblem = computed<string | null>(() => {
  const path =
    windows.value && locationKind.value === 'original' ? pathWithoutDrive(props.paths) : null
  return path === null
    ? null
    : `${path} was not backed up from a drive, so its original path on Windows is unknown. Restore it into a folder.`
})

/** A staging-only host refuses any folder outside its staging directory. */
const stagingWarning = computed<string | null>(() =>
  restorePolicy.value === 'staging' &&
  locationKind.value === 'folder' &&
  folderProblem.value === null &&
  !isInStagingDir(folder.value)
    ? `This host's policy only restores into ${RESTORE_STAGING_DIR}/; it will refuse this folder.`
    : null,
)

// A staging-only host cannot restore to the original paths: switch it to a
// folder under its staging directory, unless one is typed there already.
watch(agent, (picked) => {
  if (picked === null || restorePolicyOf(picked) !== 'staging') return
  locationKind.value = 'folder'
  if (!isInStagingDir(folder.value)) {
    folder.value = stagingFolder(RESTORE_STAGING_DIR, props.archive.name)
  }
})

const location = computed<RestoreLocation>(() =>
  locationKind.value === 'folder'
    ? { kind: 'folder', path: withoutTrailingSlash(folder.value.trim(), windows.value) }
    : { kind: 'original' },
)

const preview = computed<{ from: string; to: string }[]>(() =>
  props.paths.slice(0, PREVIEW_LIMIT).map((path) => ({
    from: `/${path.replace(/^\/+/, '')}`,
    to: destinationOf(path, location.value, windows.value),
  })),
)

const hiddenCount = computed(() => Math.max(0, props.paths.length - PREVIEW_LIMIT))

const what = computed(() =>
  props.paths.length === 0
    ? 'The whole archive'
    : props.paths.length === 1
      ? '1 item'
      : `${props.paths.length} items`,
)

const canSubmit = computed(
  () =>
    agent.value !== null &&
    restorePolicy.value !== 'off' &&
    !(restorePolicy.value === 'staging' && locationKind.value === 'original') &&
    folderProblem.value === null &&
    driveProblem.value === null &&
    !submitting.value,
)

async function loadAgents(): Promise<void> {
  await runAgentsLoad(async () => {
    agents.value = await listAgents()
    agentId.value = agents.value.find((a) => isSource(a) && !restoresOff(a))?.id ?? null
  })
}

watch(
  () => props.open,
  (open) => {
    if (!open) return
    locationKind.value = 'original'
    folder.value = ''
    error.value = null
    void loadAgents()
  },
  { immediate: true },
)

async function submit(): Promise<void> {
  const target = agent.value
  if (target === null || !canSubmit.value) return
  await runSubmit(async () => {
    const run = await restoreArchiveFiles(props.repoId, props.archive.name, {
      paths: [...props.paths],
      target_path: targetPath(location.value),
      hostname: target.hostname,
      domain: target.domain,
    })
    emit('restored', run)
    emit('close')
  })
}
</script>

<template>
  <BaseModal
    :open="open"
    title="Where to restore"
    docs="restoreTarget"
    size="lg"
    form
    @close="emit('close')"
    @submit="submit"
  >
    <div class="restore-dialog">
      <p class="muted restore-dialog-what">
        {{ what }} from <span class="mono">{{ archive.name }}</span> ({{
          formatDate(archive.start)
        }}), backed up from <strong>{{ sourceHost }}</strong>.
      </p>

      <div class="restore-dialog-columns">
        <fieldset class="restore-dialog-group">
          <legend class="group-label">Agent</legend>
          <div
            v-if="agentsLoading"
            class="loading-row"
          >
            <BaseSpinner size="sm" />
          </div>
          <div
            v-else-if="agentsError"
            class="error-banner"
          >
            {{ agentsError }}
          </div>
          <template v-else>
            <label
              v-for="choice in agentChoices"
              :key="choice.id"
              class="restore-choice"
              :class="{
                'restore-choice--picked': choice.id === agentId,
                'restore-choice--disabled': restoresOff(choice),
              }"
            >
              <input
                v-model="agentId"
                type="radio"
                name="restore-agent"
                :value="choice.id"
                :disabled="restoresOff(choice)"
              />
              <span class="restore-choice-text">
                <span class="restore-choice-name">{{ agentLabel(choice) }}</span>
                <span
                  v-if="restoresOff(choice)"
                  class="field-hint"
                  >File restores are turned off in this host's policy</span
                >
                <span
                  v-else-if="isSource(choice)"
                  class="field-hint"
                  >the backup came from here</span
                >
                <span
                  v-else-if="!choice.is_connected"
                  class="field-hint"
                  >starts when it next connects</span
                >
              </span>
              <span
                class="badge"
                :class="choice.is_connected ? 'badge--success' : 'badge--neutral'"
                ><span class="badge-dot" />{{ choice.is_connected ? 'Online' : 'Offline' }}</span
              >
            </label>
            <p
              v-if="agentChoices.length === 0"
              class="muted"
            >
              No agents are registered yet.
            </p>
          </template>
        </fieldset>

        <fieldset class="restore-dialog-group">
          <legend class="group-label">
            Location on {{ agent ? agentLabel(agent) : 'the agent' }}
          </legend>
          <label
            class="restore-choice"
            :class="{ 'restore-choice--disabled': restorePolicy === 'staging' }"
          >
            <input
              v-model="locationKind"
              type="radio"
              name="restore-location"
              value="original"
              :disabled="restorePolicy === 'staging'"
            />
            <span class="restore-choice-text">
              <span class="restore-choice-name">Original paths</span>
              <span
                v-if="restorePolicy === 'staging' && agent"
                class="field-hint"
                >Refused by {{ agentLabel(agent) }}'s policy</span
              >
              <span
                v-else
                class="field-hint"
                >Files already there are replaced.</span
              >
            </span>
          </label>
          <p
            v-if="driveProblem"
            class="form-error"
          >
            {{ driveProblem }}
          </p>
          <label class="restore-choice">
            <input
              v-model="locationKind"
              type="radio"
              name="restore-location"
              value="folder"
            />
            <span class="restore-choice-text">
              <span class="restore-choice-name">Into a folder</span>
              <span class="field-hint">Each path keeps its full path inside it.</span>
            </span>
          </label>
          <div
            v-if="locationKind === 'folder'"
            class="field restore-dialog-folder"
          >
            <label
              class="field-label"
              for="restore-folder"
              >Folder</label
            >
            <input
              id="restore-folder"
              v-model="folder"
              class="input mono"
              type="text"
              :placeholder="windows ? 'C:\\restore' : '/srv/restore'"
              spellcheck="false"
              autocomplete="off"
              :aria-invalid="folderProblem !== null && folder !== ''"
            />
            <p
              v-if="folderProblem && folder !== ''"
              class="form-error"
            >
              {{ folderProblem }}
            </p>
            <p
              v-else-if="stagingWarning"
              class="field-hint state-warning"
              data-testid="restore-staging-warning"
            >
              {{ stagingWarning }}
            </p>
          </div>
        </fieldset>
      </div>

      <div
        v-if="agent && !driveProblem"
        class="restore-dialog-preview"
        data-testid="restore-preview"
      >
        <span class="group-label">Written on {{ agentLabel(agent) }} as</span>
        <p
          v-if="paths.length === 0"
          class="mono restore-dialog-path"
        >
          {{
            location.kind === 'original'
              ? 'every path back where it was backed up from'
              : `everything under ${location.path}${windows ? '\\' : '/'}`
          }}
        </p>
        <ul
          v-else
          class="restore-dialog-paths"
        >
          <li
            v-for="item in preview"
            :key="item.from"
            class="mono restore-dialog-path"
          >
            {{ item.to }}
          </li>
          <li
            v-if="hiddenCount > 0"
            class="muted"
          >
            and {{ hiddenCount }} more
          </li>
        </ul>
      </div>

      <p
        v-if="error"
        class="form-error"
      >
        {{ error }}
      </p>
    </div>

    <template #footer>
      <button
        class="btn btn-ghost"
        type="button"
        :disabled="submitting"
        @click="emit('close')"
      >
        Cancel
      </button>
      <button
        class="btn btn-primary"
        type="submit"
        :disabled="!canSubmit"
        data-testid="restore-submit"
      >
        {{
          submitting ? 'Starting...' : agent ? `Restore onto ${agentLabel(agent)}` : 'Pick an agent'
        }}
      </button>
    </template>
  </BaseModal>
</template>

<style scoped>
.restore-dialog {
  display: flex;
  flex-direction: column;
  gap: var(--space-6);
}

.restore-dialog-what {
  margin: 0;
  overflow-wrap: anywhere;
}

.restore-dialog-columns {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(16rem, 1fr));
  gap: var(--space-6);
}

.restore-dialog-group {
  display: flex;
  flex-direction: column;
  gap: var(--space-3);
  min-width: 0;
  margin: 0;
  padding: 0;
  border: 0;
}

.restore-choice {
  display: flex;
  align-items: center;
  gap: var(--space-4);
  min-height: 2.75rem;
  padding: var(--space-3) var(--space-5);
  border: 1px solid var(--border);
  border-radius: var(--radius-sm);
  cursor: pointer;
}

.restore-choice--disabled {
  cursor: not-allowed;
  opacity: 0.6;
}

.restore-choice--picked {
  border-color: var(--accent);
  background: var(--accent-subtle);
}

.restore-choice-text {
  display: flex;
  flex: 1;
  flex-direction: column;
  min-width: 0;
}

.restore-choice-name {
  overflow-wrap: anywhere;
}

.restore-dialog-folder {
  margin: 0;
}

.restore-dialog-preview {
  display: flex;
  flex-direction: column;
  gap: var(--space-3);
  padding: var(--space-5);
  border: 1px solid var(--border);
  border-radius: var(--radius-sm);
  background: var(--bg-card);
}

.restore-dialog-paths {
  display: flex;
  flex-direction: column;
  gap: var(--space-2);
  margin: 0;
  padding: 0;
  list-style: none;
}

.restore-dialog-path {
  margin: 0;
  font-size: var(--fs-xs);
  overflow-wrap: anywhere;
}
</style>
