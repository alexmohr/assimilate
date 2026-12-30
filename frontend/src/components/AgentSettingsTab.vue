<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { computed, ref } from 'vue'
import { formatDate } from '../utils/format'
import HelpHint from './HelpHint.vue'
import SettingsRail, { type SettingsSections } from './SettingsRail.vue'
import AgentDependenciesCard from './AgentDependenciesCard.vue'
import AgentHostnameAliases from './AgentHostnameAliases.vue'
import AgentProcessCard from './AgentProcessCard.vue'
import MachinePane from './MachinePane.vue'
import HostPolicyPane from './HostPolicyPane.vue'
import type { AgentRow } from '../types/agent'
import type { SettingsSection } from '../utils/agentSettings'
import { useSystemModeStore } from '../stores/systemMode'
import { borg2Label } from '../utils/borgStatus'

/**
 * Everything that configures an agent, behind one tab with a sub-nav.
 *
 * These were nine cards stacked below the agent's status on the Overview tab,
 * each with the same border and the same bottom-right Edit button, so nothing
 * on the landing tab was more prominent than the build timestamp. Grouping
 * them here empties Overview for the operational answer.
 */
const props = defineProps<{
  agent: AgentRow
  section: SettingsSection
  isAdmin: boolean
  regenLoading: boolean
}>()

const emit = defineEmits<{
  'update:section': [value: SettingsSection]
  editIdentity: []
  regenerateToken: []
  saved: [agent: AgentRow]
  /** The machine's settings changed, so the agent's copy of them is stale. */
  machineChanged: []
}>()

const aliases = ref<InstanceType<typeof AgentHostnameAliases> | null>(null)

/**
 * The view renames the agent, then offers to keep the old hostname as a
 * matching pattern; accepting that has to refresh the list in here.
 */
async function reloadAliases(hostname: string): Promise<void> {
  await aliases.value?.reload(hostname)
}

defineExpose({ reloadAliases })

const isImported = computed(() => props.agent.is_imported)

// The desktop app issues its own agent a fresh token at every launch, so a
// token regenerated here would only disconnect it until the app restarts.
const systemMode = useSystemModeStore()
const offersTokenRegeneration = computed(() => !isImported.value && !systemMode.isDesktop)

/**
 * The admin-only sections are absent rather than disabled. The host policy
 * is for everyone, since what a host refuses explains failures anyone can
 * see; an imported agent has no host to report one.
 */
const sections = computed<SettingsSections<SettingsSection>>(() => [
  { id: 'identity', label: 'Identity', docs: 'agentSettings' },
  ...(isImported.value
    ? []
    : [{ id: 'policy', label: 'Host policy', docs: 'hostPolicy' } as const]),
  ...(props.isAdmin
    ? [{ id: 'power', label: 'Power & dependencies', docs: 'agentPower' } as const]
    : []),
])
</script>

<template>
  <SettingsRail
    v-slot="{ section: currentSection }"
    :sections="sections"
    :section="section"
    label="Agent settings sections"
    @update:section="emit('update:section', $event)"
  >
    <template v-if="currentSection === 'identity'">
      <section class="pane-section">
        <div class="pane-head">
          <p class="pane-lede">How this host names itself, and what the server knows about it.</p>
          <button
            v-if="!isImported"
            class="btn btn-sm"
            type="button"
            @click="emit('editIdentity')"
          >
            Edit
          </button>
        </div>
        <dl class="info-grid">
          <dt>Hostname</dt>
          <dd class="mono">{{ agent.hostname }}</dd>
          <dt>Domain</dt>
          <dd class="mono">{{ agent.domain ?? 'Not set' }}</dd>
          <dt>Display name</dt>
          <dd>{{ agent.display_name ?? 'Not set' }}</dd>
          <template v-if="!isImported">
            <dt>Agent version</dt>
            <dd class="mono">{{ agent.agent_version ?? 'Unknown' }}</dd>
            <dt>Revision</dt>
            <dd class="mono">{{ agent.agent_git_sha ?? 'Unknown' }}</dd>
            <dt>Built</dt>
            <dd class="mono">{{ agent.agent_build_time ?? 'Unknown' }}</dd>
            <dt>Borg 2</dt>
            <dd>{{ borg2Label(agent.borg_2) }}</dd>
          </template>
          <dt>Registered</dt>
          <dd>{{ formatDate(agent.created_at ?? null, 'Never') }}</dd>
          <dt>Last seen</dt>
          <dd>{{ formatDate(agent.last_seen_at ?? null, 'Never') }}</dd>
        </dl>
      </section>

      <section
        v-if="offersTokenRegeneration"
        class="pane-section"
      >
        <div class="pane-section-head">
          <div class="field-label-row field-label-row--tight">
            <span class="group-label">Connection</span>
            <HelpHint label="what a new token means for the agent">
              Regenerating invalidates the current token immediately. The agent stays disconnected
              until it is restarted with the new one.
            </HelpHint>
          </div>
          <button
            class="btn btn-sm"
            type="button"
            :disabled="regenLoading"
            @click="emit('regenerateToken')"
          >
            {{ regenLoading ? 'Regenerating...' : 'Regenerate token' }}
          </button>
        </div>
      </section>

      <AgentHostnameAliases
        ref="aliases"
        :hostname="agent.hostname"
        :domain="agent.domain"
        :can-edit="!isImported"
      />
    </template>

    <!-- What the host lets the server do: read-only. -->
    <HostPolicyPane
      v-else-if="currentSection === 'policy'"
      :report="agent.host_policy"
    />

    <MachinePane
      v-else-if="currentSection === 'power'"
      :machine-id="agent.machine_id"
      :can-edit="!isImported"
      @changed="emit('machineChanged')"
    >
      <AgentProcessCard
        :agent="agent"
        :can-edit="!isImported"
        @saved="emit('saved', $event)"
      />
      <AgentDependenciesCard
        :agent="agent"
        :can-edit="!isImported && isAdmin"
      />
    </MachinePane>
  </SettingsRail>
</template>
