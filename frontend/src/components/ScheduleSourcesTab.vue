<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import ScheduleSourcesPane from './ScheduleSourcesPane.vue'
import SettingsRail, { type SettingsSections } from './SettingsRail.vue'
import { useHostSources } from '../composables/useHostSources'
import { useAuthStore } from '../stores/auth'
import type { AgentRow } from '../types/agent'
import type { ScheduleAgentOverrides, ScheduleFormState } from '../types/scheduleForm'
import type { ScheduleSourcesSection } from '../utils/scheduleSources'

/**
 * What a backup schedule takes from its hosts, laid out like an agent's
 * Sources tab: files, virtual machines and databases, each a section of its
 * own, then what that comes to on every host. The wizard shows the same
 * `ScheduleSourcesPane` in one piece.
 */
const props = defineProps<{
  section: ScheduleSourcesSection
  agentIds: number[]
  agentLabel: (id: number) => string
  agents: readonly AgentRow[]
  /** Saves the schedule from inside a section, for the own-files Save. */
  commit: () => Promise<string | null>
}>()

const emit = defineEmits<{ 'update:section': [value: ScheduleSourcesSection] }>()

const form = defineModel<ScheduleFormState>('form', { required: true })
const overrides = defineModel<ScheduleAgentOverrides>('overrides', { required: true })
const usePerHostPaths = defineModel<boolean>('usePerHostPaths', { required: true })
const perHostSources = defineModel<Record<number, string>>('perHostSources', { required: true })

// Every open section is a pane of its own, so the hosts are read once here
// rather than again by each of them.
const auth = useAuthStore()
const hostSources = useHostSources(
  () => props.agents.filter((agent) => props.agentIds.includes(agent.id)),
  { canReadDatabases: () => auth.isAdmin },
)

const SECTIONS: SettingsSections<ScheduleSourcesSection> = [
  { id: 'files', label: 'Files', docs: 'filesystemSources' },
  { id: 'vms', label: 'Virtual machines', docs: 'scheduleVmsAndDatabases' },
  { id: 'databases', label: 'Databases', docs: 'scheduleVmsAndDatabases' },
  { id: 'preview', label: 'What each host will back up', docs: 'schedulePreview' },
]
</script>

<template>
  <SettingsRail
    v-slot="{ section: currentSection }"
    :sections="SECTIONS"
    :section="section"
    label="Schedule backup sources"
    @update:section="emit('update:section', $event)"
  >
    <ScheduleSourcesPane
      v-model:form="form"
      v-model:overrides="overrides"
      v-model:use-per-host-paths="usePerHostPaths"
      v-model:per-host-sources="perHostSources"
      :section="currentSection"
      :host-sources="hostSources"
      :commit="commit"
      :agent-ids="agentIds"
      :agent-label="agentLabel"
      :agents="agents"
    />
  </SettingsRail>
</template>
