<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { computed, onMounted, ref, watch } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { Check, TriangleAlert } from '@lucide/vue'
import { createSchedule, listScheduleTemplates, type ScheduleRepoTarget } from '../api/schedules'
import { listAgents } from '../api/agents'
import { listRepos } from '../api/repos'
import { cronToHuman } from '../utils/cron'
import { lvmSnapshotPercentProblem } from '../utils/fsSnapshot'
import { MAX_KEEP_COUNT, retentionProblem } from '../utils/retention'
import { extractError } from '../utils/error'
import { editedGroups, fillGroups, otherGroups } from '../utils/scheduleTemplate'
import {
  agentOverridePayload,
  ownPathsPayload,
  primaryRepoId,
  repoTargetsProblem,
  scheduleFormPayload,
  sourcesProblem,
  type OwnPaths,
} from '../utils/schedulePayload'
import { parseLines } from '../utils/validation'
import { useAsyncAction } from '../composables/useAsyncAction'
import { storeToRefs } from 'pinia'
import { useAuthStore } from '../stores/auth'
import DocsLink from '../components/DocsLink.vue'
import AgentMultiSelect from '../components/AgentMultiSelect.vue'
import BaseSpinner from '../components/BaseSpinner.vue'
import BaseWizard, { type WizardStep } from '../components/BaseWizard.vue'
import CronBuilder from '../components/CronBuilder.vue'
import EmptyState from '../components/EmptyState.vue'
import ScheduleAdvancedTab from '../components/ScheduleAdvancedTab.vue'
import ScheduleSourcesPane from '../components/ScheduleSourcesPane.vue'
import SchedulePowerTab from '../components/SchedulePowerTab.vue'
import ScheduleRepoTargets from '../components/ScheduleRepoTargets.vue'
import ScheduleTemplateNotes from '../components/ScheduleTemplateNotes.vue'
import ScheduleTemplatePicker from '../components/ScheduleTemplatePicker.vue'
import ToggleSwitch from '../components/ToggleSwitch.vue'
import PaneRow from '../components/PaneRow.vue'
import { DEFAULT_SCHEDULE_FORM_STATE } from '../types/scheduleForm'
import type { ScheduleAgentOverrides, ScheduleFormState } from '../types/scheduleForm'
import type { AgentRow } from '../types/agent'
import type { Repo } from '../types/repo'
import type { ScheduleTemplate } from '../types/generated'
import type { ScheduleType } from '../types/schedule'
import { scheduleTypeLabel } from '../utils/scheduleType'
import { Database } from '@lucide/vue'

/**
 * Creating a schedule, as a wizard.
 *
 * The create form used to be the detail page's Settings tab with the fields
 * that only apply to a new schedule switched on: every section was reachable
 * at once and "Create schedule" was always clickable, so the usual way to
 * learn a repository was mandatory was to press it and read the error. Here
 * each step states what it still needs, the next step unlocks only once that
 * is answered, and the create action exists on the last step alone.
 */
type StepId =
  'basics' | 'sources' | 'targets' | 'power' | 'timing' | 'retention' | 'advanced' | 'review'

const router = useRouter()
const route = useRoute()
// Gates the wake read-out the same way the Settings tab does: without it the
// panel reports "cannot wake" for every host merely because the viewer is not
// allowed to see MAC addresses.
const { canViewWakeSecrets } = storeToRefs(useAuthStore())

const agents = ref<AgentRow[]>([])
const repos = ref<Repo[]>([])
const { loading, error, run } = useAsyncAction('Failed to load agents and repositories.')
const templates = ref<ScheduleTemplate[]>([])
const { error: templatesError, run: runTemplates } = useAsyncAction('Failed to load templates.')
const template = ref<ScheduleTemplate | null>(null)

const form = ref<ScheduleFormState>({ ...DEFAULT_SCHEDULE_FORM_STATE })
const selectedAgentIds = ref<number[]>([])
const usePerHostPaths = ref(false)
const perHostSources = ref<Record<number, string>>({})
const repoTargets = ref<ScheduleRepoTarget[]>([])
const selectedType = ref<ScheduleType>('backup')
const onFailure = ref<'stop' | 'continue'>('stop')
const agentOverrides = ref<ScheduleAgentOverrides>({
  usePerHostExcludes: false,
  perHostExcludes: {},
  usePerHostIncludes: false,
  perHostIncludes: {},
  usePerHostFileChangePatterns: false,
  perHostFileChangePatterns: {},
  usePerAgentCmds: false,
  perAgentPreCmds: {},
  perAgentPostCmds: {},
})

const submitting = ref(false)
const submitError = ref<string | null>(null)

const isBackup = computed(() => selectedType.value === 'backup')

/** Retention and the borg options only mean anything for a backup schedule. */
const steps = computed<WizardStep<StepId>[]>(() => [
  { id: 'basics', label: 'Basics', sub: 'Name and type' },
  { id: 'sources', label: 'Sources', sub: 'Hosts and what they back up' },
  { id: 'targets', label: 'Targets', sub: 'Where it is written' },
  // Power applies to every schedule type, not just backups: a check or verify
  // run needs its hosts reachable the same way.
  { id: 'power', label: 'Power', sub: 'Waking its hosts' },
  { id: 'timing', label: 'Timing', sub: 'When it runs' },
  ...(isBackup.value
    ? ([
        { id: 'retention', label: 'Retention', sub: 'What is kept' },
        { id: 'advanced', label: 'Advanced', sub: 'Options and timeouts' },
      ] as const)
    : []),
  { id: 'review', label: 'Review', sub: 'Create schedule' },
])

const agentMap = computed(() => new Map(agents.value.map((a) => [a.id, a])))

function agentLabel(id: number): string {
  const agent = agentMap.value.get(id)
  return agent ? (agent.display_name ?? agent.hostname) : `#${id}`
}

const cronFieldCount = computed(() => form.value.cron_expression.trim().split(/\s+/).length)

function ownPaths(): OwnPaths {
  return { usePerHostPaths: usePerHostPaths.value, perHostSources: perHostSources.value }
}

/** What a step still needs before it counts as answered. */
function blockers(step: StepId): string[] {
  const missing: string[] = []
  if (step === 'basics' && form.value.name.trim().length === 0) {
    missing.push('a name')
  }
  if (step === 'sources' && selectedAgentIds.value.length === 0) {
    missing.push('at least one host')
  }
  if (step === 'sources' && isBackup.value) {
    const problem = sourcesProblem(
      form.value,
      ownPaths(),
      selectedAgentIds.value,
      (id) => agentMap.value.get(id)?.default_backup_paths,
    )
    if (problem) missing.push(problem)
  }
  if (step === 'targets') {
    const problem = repoTargetsProblem(repoTargets.value)
    if (problem) missing.push(problem)
  }
  if (step === 'timing' && cronFieldCount.value !== 5) {
    missing.push('a five-field cron expression')
  }
  if (step === 'retention') {
    const problem = retentionProblem(form.value)
    if (problem) missing.push(problem)
  }
  if (step === 'advanced') {
    const problem = lvmSnapshotPercentProblem(form.value)
    if (problem) missing.push(problem)
    if (Number.isNaN(form.value.hook_timeout_seconds)) missing.push('a valid hook command timeout')
    if (Number.isNaN(form.value.restore_test_interval_days)) {
      missing.push('a valid restore test interval')
    }
  }
  return missing
}

const cronSummary = computed(
  () => cronToHuman(form.value.cron_expression) || form.value.cron_expression,
)

const requiredTargetCount = computed(() => repoTargets.value.filter((t) => t.required).length)

/**
 * `on_failure` governs a failing *host* on a multi-host schedule and a failing
 * *required target* on a multi-target one, so a single host writing to two
 * repositories - the case this feature exists for - needs it just as much.
 * It lives on the Targets step because that is the first point where both
 * counts are known; on Sources the second target has not been added yet.
 */
const showOnFailure = computed(
  () => selectedAgentIds.value.length > 1 || repoTargets.value.length > 1,
)

const selectedTypeLabel = computed<string>(() => scheduleTypeLabel(selectedType.value))

function repoName(repoId: number): string {
  return repos.value.find((r) => r.id === repoId)?.name ?? `repo #${repoId}`
}

async function load(): Promise<void> {
  await run(async () => {
    const [agentRows, repoRows] = await Promise.all([listAgents(), listRepos()])
    agents.value = agentRows
    repos.value = repoRows
    const queryAgentId = Number(route.query.agent_id)
    if (queryAgentId && agentRows.some((a) => a.id === queryAgentId)) {
      selectedAgentIds.value = [queryAgentId]
    }
    if (repoRows.length > 0) {
      repoTargets.value = [{ repo_id: repoRows[0].id, required: true }]
    }
  })
}

// On its own: a schedule can be created without a template, so a list that
// does not load only takes the choice away.
async function loadTemplates(): Promise<void> {
  templates.value = (await runTemplates(listScheduleTemplates)) ?? []
}

onMounted(() => Promise.all([load(), loadTemplates()]))

// Templates are for backups. A check or verify schedule must not carry one's
// timing along unseen, so what the user did not change goes back to normal.
watch(isBackup, (backup) => {
  if (backup || template.value === null) return
  const edited = editedGroups(form.value, template.value, usePerHostPaths.value)
  form.value = fillGroups(form.value, null, otherGroups(edited))
  template.value = null
})

/** The review step's line for where the files come from. */
const filesSummary = computed<{ text: string; mono: boolean }>(() => {
  if (form.value.files_mode === 'off') return { text: 'Off', mono: false }
  if (form.value.files_mode === 'host') return { text: "Each host's files", mono: false }
  if (usePerHostPaths.value) return { text: 'Own files, paths per host', mono: false }
  const paths = parseLines(form.value.backup_sources).join(', ')
  return paths ? { text: paths, mono: true } : { text: 'Own files, no paths yet', mono: false }
})

const vmsDbsSummary = computed(() => {
  const parts = [
    form.value.vm_snapshot_enabled ? 'VMs' : null,
    form.value.database_backup_enabled ? 'databases' : null,
  ].filter((p): p is string => p !== null)
  return parts.length > 0 ? parts.join(' and ') : 'Neither'
})

// BaseWizard emits submit only once no step is blocked.
async function submit(): Promise<void> {
  submitting.value = true
  submitError.value = null
  try {
    const created = await createSchedule({
      ...scheduleFormPayload(form.value),
      ...agentOverridePayload(agentOverrides.value, selectedAgentIds.value),
      // A schedule taking each host's files, or none, sends no paths of its own.
      ...(form.value.files_mode === 'own'
        ? ownPathsPayload(form.value, ownPaths(), selectedAgentIds.value)
        : { backup_sources: [] }),
      agent_ids: selectedAgentIds.value,
      repo_id: primaryRepoId(repoTargets.value),
      repo_targets: repoTargets.value,
      schedule_type: selectedType.value,
      on_failure: onFailure.value,
    })
    await router.push(`/schedules/${created.id}`)
  } catch (e: unknown) {
    submitError.value = extractError(e, 'Failed to create schedule')
  } finally {
    submitting.value = false
  }
}
</script>

<template>
  <div class="schedule-create-view">
    <div class="detail-breadcrumb">
      <RouterLink
        to="/schedules"
        class="crumb-link"
        >Schedules</RouterLink
      >
      <span class="crumb-sep">/</span>
      <span class="crumb-current">New</span>
    </div>

    <div class="page-header">
      <h1 class="page-title">New Schedule</h1>
      <DocsLink topic="scheduleCreate" />
    </div>
    <p class="page-description">
      Each step says what it still needs, and the schedule is only created once every one of them is
      answered.
    </p>

    <div
      v-if="error"
      class="error-banner"
    >
      {{ error }}
    </div>

    <BaseSpinner
      v-if="loading"
      size="lg"
    />

    <EmptyState
      v-else-if="repos.length === 0"
      :icon="Database"
      title="No repositories yet"
      description="A schedule needs somewhere to write. Create a repository first."
      action="New repository"
      @action="router.push('/repos')"
    />

    <BaseWizard
      v-else
      v-slot="{ step, goTo, blocked }"
      :steps="steps"
      :blockers="blockers"
      label="Schedule steps"
      submit-label="Create schedule"
      :submitting="submitting"
      @cancel="router.push('/schedules')"
      @submit="submit"
    >
      <template v-if="step === 'basics'">
        <p class="pane-lede">
          What this schedule is called and what it does. The type decides which steps follow.
        </p>
        <div class="field">
          <label
            class="field-label"
            for="schedule-name"
          >
            Name
            <span class="required">*</span>
          </label>
          <input
            id="schedule-name"
            v-model="form.name"
            class="input"
            placeholder="e.g. Nightly production backup"
          />
          <span class="field-hint">Shown on the schedules list and in every run report.</span>
        </div>
        <div class="field">
          <label
            class="field-label"
            for="schedule-type"
            >Type</label
          >
          <select
            id="schedule-type"
            v-model="selectedType"
            class="input"
          >
            <option value="backup">Backup</option>
            <option value="check">Integrity check</option>
            <option value="verify">Verify (extract dry-run)</option>
          </select>
          <span class="field-hint">
            Backup creates archives; Check validates repo integrity; Verify tests extractability.
          </span>
        </div>
        <ScheduleTemplatePicker
          v-if="isBackup && templates.length > 0"
          v-model:template="template"
          v-model:form="form"
          v-model:use-per-host-paths="usePerHostPaths"
          :templates="templates"
        />
        <p
          v-if="isBackup && templatesError"
          class="field-hint state-warning"
          data-testid="templates-error"
        >
          {{ templatesError }}
        </p>
        <div class="pane-rows">
          <PaneRow
            title="Enabled"
            hint="Leave this off to create the schedule paused and run it by hand first."
          >
            <ToggleSwitch
              v-model="form.enabled"
              label="Enabled"
            />
          </PaneRow>
        </div>
      </template>

      <template v-else-if="step === 'sources'">
        <p class="pane-lede">The machines this schedule runs on and what it reads from them.</p>
        <div class="field">
          <label class="field-label">
            Hosts
            <span class="required">*</span>
          </label>
          <AgentMultiSelect
            v-model="selectedAgentIds"
            :agents="agents"
          />
          <span class="field-hint">
            {{
              selectedAgentIds.length === 0
                ? 'The agents that will execute this schedule.'
                : selectedAgentIds.map(agentLabel).join(', ')
            }}
          </span>
        </div>
        <ScheduleTemplateNotes
          v-if="isBackup && template"
          :template="template"
          :form="form"
          :use-per-host-paths="usePerHostPaths"
        />
        <ScheduleSourcesPane
          v-if="isBackup"
          v-model:form="form"
          v-model:overrides="agentOverrides"
          v-model:use-per-host-paths="usePerHostPaths"
          v-model:per-host-sources="perHostSources"
          :agent-ids="selectedAgentIds"
          :agent-label="agentLabel"
          :agents="agents"
        />
      </template>

      <template v-else-if="step === 'targets'">
        <p class="pane-lede">
          The repositories this schedule writes into. Add more than one to keep independent copies
          on one schedule, written one after another.
        </p>
        <ScheduleRepoTargets
          v-model="repoTargets"
          :repos="repos"
          :disabled="submitting"
        />
        <div
          v-if="showOnFailure"
          class="field"
        >
          <label
            class="field-label"
            for="on-failure"
            >On failure</label
          >
          <select
            id="on-failure"
            v-model="onFailure"
            class="input"
          >
            <option value="stop">Stop the run</option>
            <option value="continue">Carry on</option>
          </select>
          <span class="field-hint">
            What a failing host, or a failing required target, does to the rest of the run.
          </span>
        </div>

        <p
          v-if="repoTargets.length > 1"
          class="wizard-note"
        >
          <TriangleAlert :size="14" />
          <span>
            {{ requiredTargetCount }} of {{ repoTargets.length }} targets
            {{ requiredTargetCount === 1 ? 'is' : 'are' }} required. A failing required target
            {{
              onFailure === 'stop'
                ? 'ends the run, skipping the targets and hosts after it'
                : 'is recorded and the run carries on'
            }}; a best-effort one is reported as a warning either way.
          </span>
        </p>
      </template>

      <SchedulePowerTab
        v-else-if="step === 'power'"
        v-model:wake-override="form.wake_override"
        :agents="agents"
        :repos="repos"
        :selected-agent-ids="selectedAgentIds"
        :selected-repo-ids="repoTargets.map((t) => t.repo_id)"
        :can-see-wake-details="canViewWakeSecrets"
      />

      <template v-else-if="step === 'timing'">
        <p class="pane-lede">
          When the schedule fires, and how many misses are tolerated before it is called failed.
        </p>
        <div class="field">
          <label class="field-label">
            Schedule
            <span class="required">*</span>
          </label>
          <CronBuilder v-model="form.cron_expression" />
        </div>
        <div class="field">
          <label
            class="field-label"
            for="missed-threshold"
            >Mark as failed after</label
          >
          <input
            id="missed-threshold"
            v-model.number="form.missed_backup_threshold"
            type="number"
            min="1"
            class="input"
          />
          <span class="field-hint">
            Consecutive missed backups tolerated before this schedule is marked failed and disabled.
          </span>
        </div>
      </template>

      <template v-else-if="step === 'retention'">
        <p class="pane-lede">
          How many archives borg keeps when this schedule prunes. Zero keeps none of that interval,
          and every target keeps the same history.
        </p>
        <div class="retention-grid">
          <div class="field">
            <label
              class="field-label"
              for="keep-hourly"
              >Hourly</label
            >
            <input
              id="keep-hourly"
              v-model.number="form.keep_hourly"
              type="number"
              min="0"
              :max="MAX_KEEP_COUNT"
              class="input"
            />
          </div>
          <div class="field">
            <label
              class="field-label"
              for="keep-daily"
              >Daily</label
            >
            <input
              id="keep-daily"
              v-model.number="form.keep_daily"
              type="number"
              min="0"
              :max="MAX_KEEP_COUNT"
              class="input"
            />
          </div>
          <div class="field">
            <label
              class="field-label"
              for="keep-weekly"
              >Weekly</label
            >
            <input
              id="keep-weekly"
              v-model.number="form.keep_weekly"
              type="number"
              min="0"
              :max="MAX_KEEP_COUNT"
              class="input"
            />
          </div>
          <div class="field">
            <label
              class="field-label"
              for="keep-monthly"
              >Monthly</label
            >
            <input
              id="keep-monthly"
              v-model.number="form.keep_monthly"
              type="number"
              min="0"
              :max="MAX_KEEP_COUNT"
              class="input"
            />
          </div>
          <div class="field">
            <label
              class="field-label"
              for="keep-yearly"
              >Yearly</label
            >
            <input
              id="keep-yearly"
              v-model.number="form.keep_yearly"
              type="number"
              min="0"
              :max="MAX_KEEP_COUNT"
              class="input"
            />
          </div>
        </div>
      </template>

      <template v-else-if="step === 'advanced'">
        <ScheduleAdvancedTab
          v-model:form="form"
          :agent-ids="selectedAgentIds"
          :agent-label="agentLabel"
          :agents="agents"
        />
      </template>

      <template v-else>
        <p class="pane-lede">
          What will be created. Every block links back to the step that owns it.
        </p>

        <!-- What is still missing is named once, in the wizard's foot. -->
        <div
          v-if="!blocked"
          class="wizard-note wizard-note--success"
        >
          <Check :size="14" />
          <span>
            Each of {{ selectedAgentIds.length }}
            {{ selectedAgentIds.length === 1 ? 'host' : 'hosts' }} writes
            {{ repoTargets.length }}
            {{ repoTargets.length === 1 ? 'copy' : 'copies' }}, {{ cronSummary.toLowerCase() }}.
          </span>
        </div>

        <div class="review-grid">
          <div class="review-block">
            <div class="review-head">
              <span class="group-label">Schedule</span>
              <button
                type="button"
                class="btn btn-xs btn-ghost"
                @click="goTo('basics')"
              >
                Edit
              </button>
            </div>
            <dl class="info-grid">
              <dt>Name</dt>
              <dd>{{ form.name || '-' }}</dd>
              <dt>Type</dt>
              <dd>{{ selectedTypeLabel }}</dd>
              <dt>State</dt>
              <dd>{{ form.enabled ? 'Enabled' : 'Created paused' }}</dd>
            </dl>
          </div>

          <div class="review-block">
            <div class="review-head">
              <span class="group-label">Timing</span>
              <button
                type="button"
                class="btn btn-xs btn-ghost"
                @click="goTo('timing')"
              >
                Edit
              </button>
            </div>
            <dl class="info-grid">
              <dt>Runs</dt>
              <dd>{{ cronSummary }}</dd>
              <dt>Cron</dt>
              <dd class="mono">{{ form.cron_expression }}</dd>
              <dt>Missed limit</dt>
              <dd>{{ form.missed_backup_threshold }}</dd>
            </dl>
          </div>

          <div class="review-block">
            <div class="review-head">
              <span class="group-label">Sources</span>
              <button
                type="button"
                class="btn btn-xs btn-ghost"
                @click="goTo('sources')"
              >
                Edit
              </button>
            </div>
            <dl class="info-grid">
              <dt>Hosts</dt>
              <dd>{{ selectedAgentIds.map(agentLabel).join(', ') || '-' }}</dd>
              <dt v-if="isBackup">Files</dt>
              <dd
                v-if="isBackup"
                :class="{ mono: filesSummary.mono }"
              >
                {{ filesSummary.text }}
              </dd>
              <dt v-if="isBackup">VMs and databases</dt>
              <dd v-if="isBackup">{{ vmsDbsSummary }}</dd>
            </dl>
          </div>

          <div class="review-block">
            <div class="review-head">
              <span class="group-label">Targets</span>
              <button
                type="button"
                class="btn btn-xs btn-ghost"
                @click="goTo('targets')"
              >
                Edit
              </button>
            </div>
            <dl class="info-grid">
              <dt>Repositories</dt>
              <dd>{{ repoTargets.map((t) => repoName(t.repo_id)).join(' then ') || '-' }}</dd>
              <dt>Required</dt>
              <dd>{{ requiredTargetCount }} of {{ repoTargets.length }}</dd>
              <dt v-if="showOnFailure">On failure</dt>
              <dd v-if="showOnFailure">
                {{ onFailure === 'stop' ? 'Stop the run' : 'Carry on' }}
              </dd>
            </dl>
          </div>

          <div
            v-if="isBackup"
            class="review-block"
          >
            <div class="review-head">
              <span class="group-label">Retention</span>
              <button
                type="button"
                class="btn btn-xs btn-ghost"
                @click="goTo('retention')"
              >
                Edit
              </button>
            </div>
            <dl class="info-grid">
              <dt>Every target</dt>
              <dd class="mono">
                {{ form.keep_hourly }}H {{ form.keep_daily }}d {{ form.keep_weekly }}w
                {{ form.keep_monthly }}m {{ form.keep_yearly }}y
              </dd>
            </dl>
          </div>
        </div>

        <div
          v-if="submitError"
          class="form-error"
        >
          {{ submitError }}
        </div>
      </template>
    </BaseWizard>
  </div>
</template>

<style scoped>
.schedule-create-view {
  max-width: 1000px;
  min-width: 0;
}
</style>
