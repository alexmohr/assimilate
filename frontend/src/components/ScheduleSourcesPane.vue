<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { TriangleAlert } from '@lucide/vue'
import BaseSegmented, { type SegmentedOption } from './BaseSegmented.vue'
import FileSourcesSection from './FileSourcesSection.vue'
import SourceNotSetUp from './SourceNotSetUp.vue'
import PaneRow from './PaneRow.vue'
import PerAgentFields from './PerAgentFields.vue'
import ToggleSwitch from './ToggleSwitch.vue'
import {
  hostsWithoutPaths,
  useHostSources,
  type HostSourceCounts,
  type HostSourceKind,
  type HostSources,
} from '../composables/useHostSources'
import { useAuthStore } from '../stores/auth'
import { listSeparator } from '../utils/format'
import { commandsMissingFrom } from '../utils/hookCommands'
import { parseLines } from '../utils/validation'
import type { ScheduleSourcesSection } from '../utils/scheduleSources'
import type { AgentRow } from '../types/agent'
import type { FileSet } from '../types/fileSet'
import type { HookCommand } from '../types/generated'
import type { HostHookTarget } from '../utils/hostPolicy'
import type {
  ScheduleAgentOverrides,
  ScheduleFilesMode,
  ScheduleFormState,
} from '../types/scheduleForm'

/**
 * What a backup schedule takes from each of its hosts.
 *
 * Every host lists what it has under its own Sources tab: files, virtual
 * machines and databases. A schedule usually takes them as they are; this
 * pane is where one sets its own paths instead (fewer, like only /home, or
 * more), or leaves files out to back up only the databases. The wizard shows
 * it whole; the schedule's Sources tab shows one `section` per collapsible
 * card, whose head already names it.
 */
const props = defineProps<{
  agentIds: number[]
  agentLabel: (id: number) => string
  agents: readonly AgentRow[]
  /** The one section to show; all of them when absent. */
  section?: ScheduleSourcesSection
  /**
   * What the hosts have set up, when the caller shows several sections and
   * read it once for all of them. Read here when absent.
   */
  hostSources?: HostSources
  /**
   * Saves the schedule once the own-files section's Save has put its values
   * into the form, and says whether that worked. Absent in the new-schedule
   * wizard, where Save only keeps them until the schedule is created.
   */
  commit?: () => Promise<string | null>
}>()

function shows(section: ScheduleSourcesSection): boolean {
  return props.section === undefined || props.section === section
}

const form = defineModel<ScheduleFormState>('form', { required: true })
const usePerHostPaths = defineModel<boolean>('usePerHostPaths', { required: true })
const perHostSources = defineModel<Record<number, string>>('perHostSources', { required: true })
const overrides = defineModel<ScheduleAgentOverrides>('overrides', { required: true })

/**
 * Hosts that keep their own excludes, include patterns, file change patterns
 * or commands for this schedule. Only the paths can be split per host here;
 * the rest come from schedules whose hosts had different files before
 * schedules could set their own, and are listed so they never act unseen.
 */
const hostsWithOwnValues = computed<{ id: number; label: string; fields: string }[]>(() =>
  props.agentIds
    .map((id) => {
      const fields = [
        overrides.value.usePerHostExcludes ? 'excludes' : null,
        overrides.value.usePerHostIncludes ? 'include patterns' : null,
        overrides.value.usePerHostFileChangePatterns ? 'file change patterns' : null,
        overrides.value.usePerAgentCmds ? 'commands' : null,
      ].filter((field): field is string => field !== null)
      return { id, label: props.agentLabel(id), fields: fields.join(', ') }
    })
    .filter((host) => host.fields.length > 0),
)

/** Every host takes the shared values shown above from the next save on. */
function useSharedValues(): void {
  overrides.value = {
    ...overrides.value,
    usePerHostExcludes: false,
    perHostExcludes: {},
    usePerHostIncludes: false,
    perHostIncludes: {},
    usePerHostFileChangePatterns: false,
    perHostFileChangePatterns: {},
    usePerAgentCmds: false,
    perAgentPreCmds: {},
    perAgentPostCmds: {},
    clearPerHost: true,
  }
}

/** Each host the schedule's commands run on, with the policy it reported. */
const hookTargets = computed<HostHookTarget[]>(() =>
  props.agentIds.map((id) => ({
    host: props.agentLabel(id),
    report: props.agents.find((agent) => agent.id === id)?.host_policy ?? null,
  })),
)

/** The same section a host's Sources › Files shows, over this schedule's own values. */
const ownFiles = ref<InstanceType<typeof FileSourcesSection> | null>(null)
const committing = ref(false)
const commitError = ref<string | null>(null)

const ownFileSet = computed<FileSet>(() => ({
  paths: form.value.backup_sources,
  excludes: form.value.exclude_patterns,
  includes: form.value.include_patterns,
  fileChangePatterns: form.value.file_change_patterns,
  preCommands: form.value.pre_backup_commands,
  postCommands: form.value.post_backup_commands,
}))

/**
 * The per-host paths being edited. Like the rest of the form it is a copy
 * taken when Edit opens and written back only on Save, so Cancel leaves the
 * saved paths alone and a later save never picks up a cancelled edit.
 */
const perHostDraft = ref<Record<number, string>>({})
watch(
  () => ownFiles.value?.editing,
  (editing) => {
    if (editing) perHostDraft.value = { ...perHostSources.value }
  },
)

async function saveOwnFiles(next: FileSet): Promise<void> {
  if (usePerHostPaths.value) perHostSources.value = { ...perHostDraft.value }
  form.value.backup_sources = next.paths
  form.value.exclude_patterns = next.excludes
  form.value.include_patterns = next.includes
  form.value.file_change_patterns = next.fileChangePatterns
  form.value.pre_backup_commands = next.preCommands
  form.value.post_backup_commands = next.postCommands
  if (props.commit) {
    committing.value = true
    commitError.value = await props.commit()
    committing.value = false
    if (commitError.value) return
  }
  ownFiles.value?.close()
}

const FILES_OPTIONS: readonly SegmentedOption<ScheduleFilesMode>[] = [
  { value: 'host', label: "Each host's files" },
  { value: 'own', label: 'Own files' },
  { value: 'off', label: 'Off' },
]

const targetAgents = computed(() =>
  props.agentIds
    .map((id) => props.agents.find((agent) => agent.id === id))
    .filter((agent): agent is AgentRow => agent !== undefined),
)

const auth = useAuthStore()
const { counts, unreadable, hostsWithout } =
  props.hostSources ??
  useHostSources(() => targetAgents.value, { canReadDatabases: () => auth.isAdmin })
const hostsWithoutFiles = computed(() =>
  form.value.files_mode === 'host' ? hostsWithoutPaths(targetAgents.value) : [],
)
const hostsWithoutVms = computed(() => (form.value.vm_snapshot_enabled ? hostsWithout('vms') : []))
const hostsWithoutDatabases = computed(() =>
  form.value.database_backup_enabled ? hostsWithout('databases') : [],
)

/** "2 VMs", "None set up", "No databases (all runtimes off)", or "Off" when this schedule leaves them out. */
interface SourceCell {
  text: string
  muted: boolean
  /** The schedule takes them, but the host has none set up. */
  missing: boolean
}

/** One kind's count for a host, or that neither of its lists could be read. */
function countOf(
  hostCounts: HostSourceCounts | 'failed' | undefined,
  kind: HostSourceKind,
): HostSourceCounts[HostSourceKind] | undefined | 'failed' {
  return hostCounts === 'failed' ? 'failed' : hostCounts?.[kind]
}

function sourceCell(
  on: boolean,
  count: ReturnType<typeof countOf>,
  units: { one: string; many: string },
): SourceCell {
  if (!on) return { text: 'Off', muted: true, missing: false }
  if (count === 'failed') return { text: 'Could not read', muted: true, missing: false }
  if (count === 'runtimes_off')
    return { text: 'No databases (all runtimes off)', muted: true, missing: false }
  if (count === undefined) return { text: '...', muted: true, missing: false }
  // Taken, but the list is not one this viewer can read (or it alone failed to load).
  if (count === null) return { text: 'Yes', muted: false, missing: false }
  if (count === 0) return { text: 'None set up', muted: false, missing: true }
  return { text: `${count} ${count === 1 ? units.one : units.many}`, muted: false, missing: false }
}

interface HostPreview {
  id: number
  label: string
  link: string
  files: string[]
  filesNote: string | null
  commands: string
  commandsMuted: boolean
  vms: SourceCell
  databases: SourceCell
}

function filesFor(agent: AgentRow): string[] {
  switch (form.value.files_mode) {
    case 'off':
      return []
    case 'own':
      return usePerHostPaths.value
        ? parseLines(perHostSources.value[agent.id] ?? '')
        : parseLines(form.value.backup_sources)
    case 'host':
      return agent.default_backup_paths
  }
}

/** The commands of the schedule's own files on one host. */
function ownCommands(agent: AgentRow): { pre: HookCommand[]; post: HookCommand[] } {
  const { usePerAgentCmds, perAgentPreCmds, perAgentPostCmds } = overrides.value
  return usePerAgentCmds
    ? { pre: perAgentPreCmds[agent.id] ?? [], post: perAgentPostCmds[agent.id] ?? [] }
    : { pre: form.value.pre_backup_commands, post: form.value.post_backup_commands }
}

/**
 * Hosts with commands that do not run because this schedule has its own files.
 * A command does run as often as the schedule has a copy of it.
 */
const hostsWithUnusedCommands = computed<AgentRow[]>(() =>
  form.value.files_mode === 'own' && !form.value.run_host_commands_with_own_files
    ? targetAgents.value.filter((agent) => {
        const own = ownCommands(agent)
        return (
          commandsMissingFrom(own.pre, agent.default_pre_backup_commands).length > 0 ||
          commandsMissingFrom(own.post, agent.default_post_backup_commands).length > 0
        )
      })
    : [],
)

function sourcesLink(agent: AgentRow): string {
  return `/agents/${encodeURIComponent(agent.hostname)}?tab=sources`
}

function commandCounts(agent: AgentRow): { pre: number; post: number } {
  const hostPre = agent.default_pre_backup_commands
  const hostPost = agent.default_post_backup_commands
  if (form.value.files_mode === 'host') return { pre: hostPre.length, post: hostPost.length }
  const own = ownCommands(agent)
  if (!form.value.run_host_commands_with_own_files) {
    return { pre: own.pre.length, post: own.post.length }
  }
  return {
    pre: hostPre.length + commandsMissingFrom(hostPre, own.pre).length,
    post: hostPost.length + commandsMissingFrom(hostPost, own.post).length,
  }
}

function commandsFor(agent: AgentRow): { text: string; muted: boolean } {
  if (form.value.files_mode === 'off') return { text: 'None', muted: true }
  if (form.value.files_mode === 'host' && !form.value.run_host_commands) {
    return { text: 'Skipped', muted: true }
  }
  const { pre, post } = commandCounts(agent)
  return pre + post === 0
    ? { text: 'None', muted: true }
    : { text: `${pre} pre, ${post} post`, muted: false }
}

/** Whose excludes, patterns and commands apply, below the table. */
const rulesHint = computed(() => {
  if (form.value.files_mode === 'host') {
    return "Each host's own excludes, patterns and commands apply, as set on its Sources tab."
  }
  return form.value.run_host_commands_with_own_files
    ? "This schedule's own excludes and patterns replace each host's. The commands of both run."
    : "This schedule's own excludes, patterns and commands replace each host's."
})

/** Mirrors what the server assembles for each host, so nobody has to guess. */
const preview = computed<HostPreview[]>(() =>
  targetAgents.value.map((agent) => {
    const files = filesFor(agent)
    const commands = commandsFor(agent)
    // A host neither list could be read for is not still loading: it failed.
    const hostCounts = unreadable.value.has(agent.id) ? 'failed' : counts.value.get(agent.id)
    let filesNote: string | null = null
    if (form.value.files_mode === 'off') filesNote = 'Off'
    else if (files.length === 0)
      filesNote =
        form.value.files_mode === 'host' ? 'No paths set on this host' : 'No paths given for it'
    else if (form.value.files_mode === 'own')
      filesNote = `replaces the host's ${agent.default_backup_paths.length}`
    return {
      id: agent.id,
      label: props.agentLabel(agent.id),
      link: sourcesLink(agent),
      files,
      filesNote,
      commands: commands.text,
      commandsMuted: commands.muted,
      vms: sourceCell(form.value.vm_snapshot_enabled, countOf(hostCounts, 'vms'), {
        one: 'VM',
        many: 'VMs',
      }),
      databases: sourceCell(form.value.database_backup_enabled, countOf(hostCounts, 'databases'), {
        one: 'database source',
        many: 'database sources',
      }),
    }
  }),
)
</script>

<template>
  <div class="form-stack">
    <div
      v-if="shows('files')"
      class="pane-head"
    >
      <p class="pane-lede">
        Each host lists its own files, virtual machines and databases under its Sources tab. This
        schedule takes them as they are, or sets its own files.
      </p>
    </div>

    <section
      v-if="shows('files')"
      class="pane-section"
    >
      <div class="pane-rows">
        <PaneRow
          title="Files"
          help="where the files come from"
        >
          <template #help>
            <strong>Each host's files</strong> backs up what every host sets under Sources › Files:
            its paths, excludes, file change patterns and commands. <strong>Own files</strong> sets
            all of those for this schedule instead, with the same fields. The paths can be narrower,
            such as only <code>/home</code>, or wider. <strong>Off</strong> reads no files, for a
            schedule that only dumps databases or snapshots VMs.
          </template>
          <BaseSegmented
            v-model="form.files_mode"
            :options="FILES_OPTIONS"
            label="Files"
          />
        </PaneRow>

        <PaneRow
          v-if="form.files_mode === 'host'"
          title="Run each host's backup commands"
          help="the hosts' pre- and post-backup commands"
        >
          <template #help>
            The pre- and post-backup commands each host lists under Sources › Files, such as
            stopping a service so its files are consistent. Turn them off for a backup that does not
            need them.
          </template>
          <ToggleSwitch
            v-model="form.run_host_commands"
            label="Run each host's backup commands"
          />
        </PaneRow>

        <PaneRow
          v-if="form.files_mode === 'own'"
          title="Also run each host's backup commands"
          help="running the hosts' commands with own files"
        >
          <template #help>
            Runs the pre- and post-backup commands each host lists in its Sources tab around this
            schedule's own: the host's pre-backup commands first, its post-backup commands last. A
            command that both have runs once.
          </template>
          <ToggleSwitch
            v-model="form.run_host_commands_with_own_files"
            label="Also run each host's backup commands"
          />
        </PaneRow>

        <PaneRow
          v-if="form.files_mode === 'own' && agentIds.length > 1"
          title="Different paths per host"
          help="splitting the paths by host"
        >
          <template #help>
            Give each host its own paths. Excludes, patterns and commands stay shared.
          </template>
          <ToggleSwitch
            v-model="usePerHostPaths"
            label="Different paths per host"
          />
        </PaneRow>
      </div>

      <SourceNotSetUp
        v-if="hostsWithoutFiles.length > 0"
        kind="files"
        :hosts="hostsWithoutFiles"
      />

      <div
        v-if="hostsWithUnusedCommands.length > 0"
        class="notice-bar unused-commands"
        role="status"
        data-testid="unused-host-commands"
      >
        <TriangleAlert :size="16" />
        <div class="notice-bar-text">
          <span class="notice-bar-title">Backup commands of the host will not run</span>
          <span>
            With its own files, this schedule leaves out the pre- and post-backup commands set on
            <template
              v-for="(host, i) in hostsWithUnusedCommands"
              :key="host.id"
            >
              <RouterLink :to="sourcesLink(host)">{{ agentLabel(host.id) }}</RouterLink>{{
                listSeparator(i, hostsWithUnusedCommands.length, '.')
              }}
            </template>
            Turn on "Also run each host's backup commands" if the backup needs them.
          </span>
        </div>
      </div>

      <div
        v-if="form.files_mode === 'own'"
        class="pane-nest own-files"
      >
        <FileSourcesSection
          ref="ownFiles"
          :value="ownFileSet"
          :saving="committing"
          :error="commitError"
          :default-timeout-seconds="form.hook_timeout_seconds"
          :hook-targets="hookTargets"
          lede="This schedule's own files, used instead of each host's."
          @save="saveOwnFiles"
        >
          <template
            v-if="usePerHostPaths"
            #viewPaths
          >
            <dl class="info-grid">
              <template
                v-for="id in agentIds"
                :key="id"
              >
                <dt>{{ agentLabel(id) }}</dt>
                <dd class="mono">{{ parseLines(perHostSources[id] ?? '').join(' ') || '-' }}</dd>
              </template>
            </dl>
          </template>
          <template
            v-if="usePerHostPaths"
            #editPaths
          >
            <PerAgentFields
              :agent-ids="agentIds"
              :agent-label="agentLabel"
            >
              <template #default="{ agentId }">
                <textarea
                  :value="perHostDraft[agentId] ?? ''"
                  class="input area-input area-input-sm"
                  placeholder="Directories to back up, one per line"
                  spellcheck="false"
                  @input="
                    ($event) =>
                      (perHostDraft[agentId] = ($event.target as HTMLTextAreaElement).value)
                  "
                />
              </template>
            </PerAgentFields>
          </template>
        </FileSourcesSection>
        <div
          v-if="hostsWithOwnValues.length > 0"
          class="notice-bar"
          role="status"
          data-testid="per-host-file-values"
        >
          <div class="notice-bar-text">
            <span class="notice-bar-title">Some hosts use their own values</span>
            <span>
              These were kept per host because the hosts had different files before this schedule
              set its own. They are used instead of the shared values above:
              <template
                v-for="(host, i) in hostsWithOwnValues"
                :key="host.id"
              >
                {{ host.label }} ({{ host.fields }}){{
                  i < hostsWithOwnValues.length - 1 ? '; ' : '.'
                }}
              </template>
            </span>
          </div>
          <button
            type="button"
            class="btn btn-sm btn-ghost"
            @click="useSharedValues"
          >
            Use the shared values
          </button>
        </div>
      </div>
    </section>

    <section
      v-if="shows('vms') || shows('databases')"
      class="pane-section"
    >
      <span
        v-if="section === undefined"
        class="group-label group-label--lg"
        >Virtual machines and databases</span
      >
      <div class="pane-rows">
        <PaneRow
          v-if="shows('vms')"
          title="Virtual machines"
          help="VM snapshots"
        >
          <template #help>
            Snapshots the libvirt domains each host includes under Sources › Virtual machines,
            before the backup starts. Turn it off to leave them out of this schedule.
          </template>
          <ToggleSwitch
            v-model="form.vm_snapshot_enabled"
            label="Virtual machines"
          />
        </PaneRow>
        <PaneRow
          v-if="shows('databases')"
          title="Databases"
          help="database dumps"
        >
          <template #help>
            Streams a dump of the database sources each host includes under Sources › Databases into
            the same archive. Turn it off to leave them out of this schedule.
          </template>
          <ToggleSwitch
            v-model="form.database_backup_enabled"
            label="Databases"
          />
        </PaneRow>
        <SourceNotSetUp
          v-if="shows('vms') && hostsWithoutVms.length > 0"
          kind="vms"
          :hosts="hostsWithoutVms"
        />
        <SourceNotSetUp
          v-if="shows('databases') && hostsWithoutDatabases.length > 0"
          kind="databases"
          :hosts="hostsWithoutDatabases"
        />
      </div>
    </section>

    <section
      v-if="shows('preview') && preview.length > 0"
      class="pane-section"
    >
      <span
        v-if="section === undefined"
        class="group-label group-label--lg"
        >What each host will back up</span
      >
      <div class="table-wrap">
        <table class="data-table data-table--compact">
          <thead>
            <tr>
              <th scope="col">Host</th>
              <th scope="col">Files</th>
              <th scope="col">Commands</th>
              <th scope="col">VMs</th>
              <th scope="col">Databases</th>
            </tr>
          </thead>
          <tbody>
            <tr
              v-for="row in preview"
              :key="row.id"
            >
              <td>
                <RouterLink :to="row.link">{{ row.label }}</RouterLink>
              </td>
              <td>
                <code
                  v-if="row.files.length > 0"
                  class="mono"
                  >{{ row.files.join(' ') }}</code
                >
                <span
                  v-if="row.filesNote"
                  class="muted"
                  >{{ row.files.length > 0 ? ` (${row.filesNote})` : row.filesNote }}</span
                >
              </td>
              <td :class="{ muted: row.commandsMuted }">
                {{ row.commands }}
              </td>
              <td :class="{ muted: row.vms.muted, 'source-missing': row.vms.missing }">
                {{ row.vms.text }}
              </td>
              <td
                :class="{
                  muted: row.databases.muted,
                  'source-missing': row.databases.missing,
                }"
              >
                {{ row.databases.text }}
              </td>
            </tr>
          </tbody>
        </table>
      </div>
      <span
        v-if="form.files_mode !== 'off'"
        class="field-hint"
      >
        {{ rulesHint }}
        Global excludes apply unless Advanced turns them off.
      </span>
    </section>
    <p
      v-else-if="section === 'preview'"
      class="field-hint"
    >
      This schedule has no hosts yet. Choose them under Settings › Targets.
    </p>
  </div>
</template>

<style scoped>
.unused-commands {
  margin-top: var(--space-5);
}

.own-files {
  margin-top: var(--space-5);
}

.source-missing {
  color: var(--warning);
  font-weight: 600;
}
</style>
