<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { computed, onMounted, ref } from 'vue'
import { ChevronRight, MonitorCog, RefreshCw } from '@lucide/vue'
import {
  getAgentVms,
  scanAgentVms,
  snapshotAgentVm,
  updateAgentVm,
  updateAgentVmSnapshot,
} from '../api/vms'
import { badgeClass, type BadgeTone } from '../utils/badge'
import { TIMEOUT_UNITS, humanizeTimeout } from '../utils/duration'
import { extractError } from '../utils/error'
import { formatBytes, listSeparator } from '../utils/format'
import { useSchedulesAsking } from '../composables/useHostSources'
import BaseDisclosure from './BaseDisclosure.vue'
import BaseSegmented, { type SegmentedOption } from './BaseSegmented.vue'
import BaseSpinner from './BaseSpinner.vue'
import DurationInput from './DurationInput.vue'
import EditableSection from './EditableSection.vue'
import EmptyState from './EmptyState.vue'
import PaneRow from './PaneRow.vue'
import ToggleSwitch from './ToggleSwitch.vue'
import VmRestoreWizard from './VmRestoreWizard.vue'
import type { AgentRow } from '../types/agent'
import type { ScheduleRow } from '../types/schedule'
import type {
  AgentVmResponse,
  AgentVmSnapshotResponse,
  VmSelectionMode,
  VmSnapshotMode,
  VmState,
} from '../types/generated'

/**
 * Staging this host's libvirt domains before a backup: where they are staged,
 * how long a chain of increments may grow, and what each domain may occupy.
 *
 * The settings sit on the host rather than on a schedule because the staging
 * directory is shared by every schedule that targets it; a schedule takes
 * what is included here or opts out. The domain table is what the agent last reported, so it is empty until
 * the host has been scanned once.
 */
const props = withDefaults(
  defineProps<{
    agent: AgentRow
    /** False for imported hosts, which have no agent to scan or push to. */
    canEdit: boolean
    /** The schedules that target this host. */
    schedules?: readonly ScheduleRow[]
  }>(),
  { schedules: () => [] },
)

/** This host's schedules that take VMs, which get none while no domain is included. */
const schedulesAskingForVms = useSchedulesAsking(() => props.schedules, 'vms')

const GIB = 1024 * 1024 * 1024

const loading = ref(true)
const loadError = ref<string | null>(null)
const data = ref<AgentVmSnapshotResponse | null>(null)

const editing = ref(false)
const saving = ref(false)
const saveError = ref<string | null>(null)

const scanning = ref(false)
const scanError = ref<string | null>(null)

const rowSaving = ref<string | null>(null)
const rowError = ref<string | null>(null)

/** The domain a manual snapshot is currently running for, if any. */
const snapshotting = ref<string | null>(null)

/** The domain whose restore wizard is open, if any. */
const restoring = ref<string | null>(null)

const selection = ref<VmSelectionMode>('all')
const stagingDir = ref('')

const SELECTION_OPTIONS: readonly SegmentedOption<VmSelectionMode>[] = [
  { value: 'all', label: 'All except excluded' },
  { value: 'selected', label: 'Only selected' },
]

const SELECTION_LABELS: Record<VmSelectionMode, string> = {
  all: 'Every domain except the ones excluded below',
  selected: 'Only the domains selected below',
}

/**
 * What the Backed up column decides, which is the opposite thing in each mode.
 * Under `all` turning a domain off is what takes it out of the backup; under
 * `selected` turning one on is what puts it in, and a domain nobody has
 * touched stays out. It sits above the domain table rather than beside the
 * mode control, so it is there whether or not the settings are being edited.
 */
const backedUpHint = computed<string>(() =>
  selection.value === 'all'
    ? 'Turn a domain off to leave it out of the backup. A machine created after the last scan is included automatically.'
    : 'Turn a domain on to back it up. A machine created after the last scan is left alone until you select it.',
)
const fullInterval = ref(7)
const timeoutSeconds = ref(1800)
const defaultLimitGib = ref(0)

const vms = computed<AgentVmResponse[]>(() => data.value?.vms ?? [])

/** The domains a backup stages; none means every schedule asking gets none. */
const includedCount = computed(() => vms.value.filter((vm) => vm.included).length)

/** Names the list and says how much of it is backed up. */
const domainsLabel = computed<string>(() =>
  vms.value.length === 0
    ? 'Domains'
    : `Domains, ${includedCount.value} of ${vms.value.length} backed up`,
)

/** Bytes to whole GiB for the form, which is the unit operators think in. */
function toGib(bytes: number): number {
  return Math.round(bytes / GIB)
}

/**
 * Bytes for a GiB figure an operator typed, or null when that figure is not a
 * usable size. `min="0"` on a number input is a validity hint, not a barrier -
 * a negative value still reaches the change handler - and clamping one to 0
 * would be read downstream as "no limit", quietly removing a domain's cap on
 * what is most likely a typo. Refusing it is the safe reading.
 */
function fromGib(gib: number): number | null {
  if (!Number.isFinite(gib) || gib < 0) return null
  return Math.round(gib) * GIB
}

const LIMIT_REJECTED = 'A limit must be zero or more GiB. Leave it empty to inherit the default.'

function limitLabel(vm: AgentVmResponse): string {
  if (vm.effective_limit_bytes === 0) return 'No limit'
  return formatBytes(vm.effective_limit_bytes)
}

/** What a domain occupies, against its limit if it has one. */
function stagedLabel(vm: AgentVmResponse): string {
  const staged = formatBytes(vm.staged_bytes)
  return vm.effective_limit_bytes === 0 ? staged : `${staged} of ${limitLabel(vm)}`
}

/** The staging settings in one line, for while they are folded. */
const stagingPreview = computed<string>(() =>
  defaultLimitGib.value === 0
    ? `${stagingDir.value}, no limit per domain`
    : `${stagingDir.value}, ${defaultLimitGib.value} GiB per domain`,
)

/** The domains opened on a phone, where each is folded to its name, state and size. */
const openDomains = ref<ReadonlySet<string>>(new Set())

function toggleDomain(name: string): void {
  const next = new Set(openDomains.value)
  if (!next.delete(name)) next.add(name)
  openDomains.value = next
}

/**
 * Share of its limit a domain uses, as a percentage capped at 100. Only called
 * for a domain that has a limit: the bar it fills is not rendered at all for an
 * unlimited one, which is what keeps the divisor here above zero.
 */
function usedPercent(vm: AgentVmResponse): number {
  return Math.min(100, Math.round((vm.staged_bytes / vm.effective_limit_bytes) * 100))
}

function usageTone(vm: AgentVmResponse): string {
  const percent = usedPercent(vm)
  if (percent >= 95) return 'progress-bar--danger'
  if (percent >= 80) return 'progress-bar--warning'
  return ''
}

const MODE_LABELS: Record<VmSnapshotMode, string> = {
  incremental: 'Incremental',
  full_copy: 'Full copy',
  offline_copy: 'Offline copy',
  excluded: 'Excluded',
  unknown: 'Not scanned',
}

function modeLabel(mode: VmSnapshotMode): string {
  return MODE_LABELS[mode]
}

const MODE_TONES: Record<VmSnapshotMode, BadgeTone> = {
  incremental: 'info',
  full_copy: 'neutral',
  offline_copy: 'neutral',
  excluded: 'neutral',
  unknown: 'neutral',
}

function modeBadge(mode: VmSnapshotMode): string {
  return badgeClass(MODE_TONES[mode])
}

const STATE_LABELS: Record<VmState, string> = {
  running: 'Running',
  paused: 'Paused',
  shut_off: 'Shut off',
  suspended: 'Suspended',
  crashed: 'Crashed',
  unknown: 'Unknown',
}

function stateLabel(state: VmState): string {
  return STATE_LABELS[state]
}

const STATE_TONES: Record<VmState, BadgeTone> = {
  running: 'success',
  paused: 'warning',
  suspended: 'warning',
  shut_off: 'neutral',
  // A crashed domain is still staged - its disks are static - but it is not
  // a neutral fact about the host the way a shut off one is.
  crashed: 'danger',
  unknown: 'neutral',
}

/** The dot beside a folded domain's state; a neutral one is the plain dot. */
function stateDot(state: VmState): string {
  return `status-dot--${STATE_TONES[state]}`
}

function stateBadge(state: VmState): string {
  return badgeClass(STATE_TONES[state])
}

function applyResponse(response: AgentVmSnapshotResponse): void {
  data.value = response
  selection.value = response.settings.selection
  stagingDir.value = response.settings.staging_dir
  fullInterval.value = response.settings.full_interval
  timeoutSeconds.value = response.settings.timeout_seconds
  defaultLimitGib.value = toGib(response.settings.default_limit_bytes)
}

async function load(): Promise<void> {
  loading.value = true
  loadError.value = null
  try {
    applyResponse(await getAgentVms(props.agent.hostname, props.agent.domain))
  } catch (e: unknown) {
    loadError.value = extractError(e)
  } finally {
    loading.value = false
  }
}

function startEdit(): void {
  if (data.value) applyResponse(data.value)
  saveError.value = null
  editing.value = true
}

/**
 * Puts the loaded settings back before leaving the form. The summary renders
 * the same refs the form binds to, so without this an abandoned edit stays on
 * screen as though it had been saved.
 */
function cancelEdit(): void {
  if (data.value) applyResponse(data.value)
  saveError.value = null
  editing.value = false
}

async function save(): Promise<void> {
  const defaultLimit = fromGib(defaultLimitGib.value)
  if (defaultLimit === null) {
    saveError.value = LIMIT_REJECTED
    return
  }
  saving.value = true
  saveError.value = null
  try {
    applyResponse(
      await updateAgentVmSnapshot(
        props.agent.hostname,
        {
          selection: selection.value,
          staging_dir: stagingDir.value.trim(),
          full_interval: fullInterval.value,
          timeout_seconds: timeoutSeconds.value,
          default_limit_bytes: defaultLimit,
        },
        props.agent.domain,
      ),
    )
    editing.value = false
  } catch (e: unknown) {
    saveError.value = extractError(e)
  } finally {
    saving.value = false
  }
}

async function scan(): Promise<void> {
  scanning.value = true
  scanError.value = null
  try {
    applyResponse(await scanAgentVms(props.agent.hostname, props.agent.domain))
  } catch (e: unknown) {
    scanError.value = extractError(e)
  } finally {
    scanning.value = false
  }
}

/**
 * Saves one domain's row. `included` is sent only when the operator actually
 * decided it, because `vm.included` is the host's mode already resolved for
 * an undecided domain - echoing it back on a limit edit would silently
 * promote "nobody has decided" into "explicitly included".
 */
async function saveVm(
  vm: AgentVmResponse,
  included: boolean | undefined,
  limitGib: string,
): Promise<void> {
  const trimmed = limitGib.trim()
  const limitBytes = trimmed === '' ? null : fromGib(Number(trimmed))
  if (trimmed !== '' && limitBytes === null) {
    rowError.value = LIMIT_REJECTED
    return
  }
  rowSaving.value = vm.name
  rowError.value = null
  try {
    applyResponse(
      await updateAgentVm(
        props.agent.hostname,
        vm.name,
        {
          ...(included === undefined ? {} : { included }),
          limit_bytes: limitBytes,
        },
        props.agent.domain,
      ),
    )
  } catch (e: unknown) {
    rowError.value = extractError(e)
  } finally {
    rowSaving.value = null
  }
}

/**
 * Stages one domain right now, outside its schedule. Reuses `rowError`
 * rather than a snapshot-specific ref: a domain-limit edit and a snapshot
 * request failing are both "something about this row went wrong", and the
 * limit input, the Backed-up switch and the Snapshot button all disable each
 * other for the same row, so only one of these can actually be in flight at
 * once.
 */
async function snapshotVm(vm: AgentVmResponse): Promise<void> {
  snapshotting.value = vm.name
  rowError.value = null
  try {
    applyResponse(await snapshotAgentVm(props.agent.hostname, vm.name, props.agent.domain))
  } catch (e: unknown) {
    rowError.value = extractError(e)
  } finally {
    snapshotting.value = null
  }
}

function limitInput(vm: AgentVmResponse): string {
  return vm.limit_bytes === null ? '' : String(toGib(vm.limit_bytes))
}

function onLimitChange(vm: AgentVmResponse, event: Event): void {
  const value = (event.target as HTMLInputElement).value
  void saveVm(vm, undefined, value)
}

function onIncludedChange(vm: AgentVmResponse, included: boolean): void {
  void saveVm(vm, included, limitInput(vm))
}

/**
 * A finished restore refreshes the table but leaves the wizard open. The
 * wizard emits this the moment stage two succeeds, not when the operator
 * dismisses it, so closing here would tear the dialog down before its
 * outcome summary and Done button ever render. Closing is the `close`
 * event's job.
 */
function restored(): void {
  void load()
}

onMounted(load)
</script>

<template>
  <!-- No wrapper element: SettingsRail already puts this card's content inside
       the `.settings-pane` column, and nesting a second one both duplicates the
       class on the page and re-applies the column gap a level too deep. -->
  <!-- Only the very first read replaces the pane. A later reload - the one a
       finished restore triggers - keeps whatever is on screen, because this
       `v-if` owns the subtree the restore wizard lives in: swapping to the
       spinner would unmount the open dialog and mount a fresh one, whose
       `open` watcher resets it to step 1 and throws away the outcome the
       operator is meant to read. -->
  <BaseSpinner
    v-if="loading && !data"
    label="Loading virtual machines"
  />
  <p
    v-else-if="loadError && !data"
    class="form-error"
  >
    {{ loadError }}
  </p>

  <template v-else>
    <!-- A reload that failed while the table was already up. The stale rows
         stay, so the failure has to say so itself rather than being implied by
         a pane that never changed. -->
    <p
      v-if="loadError"
      class="form-error"
    >
      {{ loadError }}
    </p>
    <div
      class="vm-sections"
      :class="{ 'vm-sections--editing': editing }"
    >
      <EditableSection
        lede="Stage this host's virtual machines into a directory before a backup runs, so borg
          picks them up as ordinary files. Every schedule takes them unless it opts out."
        :editing="editing"
        :can-edit="canEdit"
        :saving="saving"
        :invalid="Number.isNaN(timeoutSeconds)"
        :error="saveError"
        @edit="startEdit"
        @cancel="cancelEdit"
        @save="save"
      >
        <template #view>
          <!-- The other half of the schedule's warning: they ask, this host has nothing included. -->
          <div
            v-if="!loading && includedCount === 0 && schedulesAskingForVms.length > 0"
            class="notice-bar"
            role="status"
            data-testid="vm-backup-asked"
          >
            <div class="notice-bar-text">
              <span class="notice-bar-title">
                {{
                  schedulesAskingForVms.length === 1
                    ? '1 schedule takes virtual machines here'
                    : `${schedulesAskingForVms.length} schedules take virtual machines here`
                }}
              </span>
              <span>
                <template
                  v-for="(schedule, i) in schedulesAskingForVms"
                  :key="schedule.id"
                >
                  <RouterLink
                    :to="`/schedules/${schedule.id}`"
                    class="vm-asked-link"
                    >{{ schedule.name || `Schedule #${schedule.id}` }}</RouterLink>{{
                    listSeparator(i, schedulesAskingForVms.length)
                  }}
                </template>
                {{ schedulesAskingForVms.length === 1 ? 'takes' : 'take' }} virtual machines, but
                this host has no domain included, so their archives hold none. Scan for domains
                below and include at least one.
              </span>
            </div>
          </div>
          <div class="flush-rows">
            <BaseDisclosure
              class="flush-row"
              title="Staging"
              :preview="stagingPreview"
              flush
            >
              <dl class="info-grid">
                <dt>Which domains</dt>
                <dd>{{ SELECTION_LABELS[selection] }}</dd>
                <dt>Staging directory</dt>
                <dd class="mono">{{ stagingDir }}</dd>
                <dt>New full image after</dt>
                <dd>{{ fullInterval }} increments</dd>
                <dt>Snapshot timeout</dt>
                <dd>{{ humanizeTimeout(timeoutSeconds) }} per domain</dd>
                <dt>Default limit per domain</dt>
                <dd>{{ defaultLimitGib === 0 ? 'No limit' : `${defaultLimitGib} GiB` }}</dd>
              </dl>
            </BaseDisclosure>
          </div>
        </template>

        <template #edit>
          <section
            class="pane-section"
            style="border-top: none; padding-top: 0"
          >
            <div class="pane-section-head">
              <span class="group-label group-label--lg">Staging</span>
            </div>

            <div class="pane-rows">
              <PaneRow
                title="Which domains"
                stack
              >
                <BaseSegmented
                  v-model="selection"
                  :options="SELECTION_OPTIONS"
                  label="Which domains to stage"
                />
              </PaneRow>

              <PaneRow
                title="Staging directory"
                label-for="vm-staging-dir"
                help="where domains are staged"
                stack
              >
                <template #help>
                  An absolute path with one subdirectory per domain. It must be writable by the user
                  QEMU runs as, and it joins the sources of every schedule that opts in.
                </template>
                <input
                  id="vm-staging-dir"
                  v-model="stagingDir"
                  class="input"
                  type="text"
                  placeholder="/home/virt/backups"
                />
              </PaneRow>

              <PaneRow
                title="New full image after"
                label-for="vm-full-interval"
                hint="Increments per chain."
              >
                <input
                  id="vm-full-interval"
                  v-model.number="fullInterval"
                  class="input field-narrow"
                  type="number"
                  min="1"
                />
              </PaneRow>

              <PaneRow
                title="Snapshot timeout"
                label-for="vm-timeout"
                hint="Per domain."
              >
                <DurationInput
                  id="vm-timeout"
                  v-model="timeoutSeconds"
                  label="Snapshot timeout"
                  base-unit="seconds"
                  :units="TIMEOUT_UNITS"
                  :min="1"
                />
              </PaneRow>

              <PaneRow
                title="Default limit per domain"
                label-for="vm-default-limit"
                hint="GiB. 0 means no limit."
              >
                <input
                  id="vm-default-limit"
                  v-model.number="defaultLimitGib"
                  class="input field-narrow"
                  type="number"
                  min="0"
                />
              </PaneRow>
            </div>
          </section>
        </template>
      </EditableSection>

      <section class="flush-rows">
        <div class="flush-caption vm-caption">
          <span>{{ domainsLabel }}</span>
          <button
            v-if="canEdit"
            type="button"
            class="btn btn-sm"
            :disabled="scanning"
            @click="scan"
          >
            <RefreshCw
              :size="14"
              :class="{ spinning: scanning }"
            />
            {{ scanning ? 'Scanning...' : 'Rescan host' }}
          </button>
        </div>

        <div
          v-if="scanError || rowError"
          class="flush-row vm-note"
        >
          <p
            v-if="scanError"
            class="form-error"
          >
            {{ scanError }}
          </p>
          <p
            v-if="rowError"
            class="form-error"
          >
            {{ rowError }}
          </p>
        </div>

        <div
          v-if="vms.length === 0"
          class="flush-row"
        >
          <EmptyState
            :icon="MonitorCog"
            title="No domains reported"
            description="Rescan the host to list the libvirt domains it has."
          />
        </div>

        <div
          v-else
          class="table-wrap"
        >
          <table class="data-table data-table--stack data-table--fold">
            <thead>
              <tr>
                <th>Domain</th>
                <th>State</th>
                <th>Mode</th>
                <th>Staged size</th>
                <th>Limit (GiB)</th>
                <th>Backed up</th>
                <th></th>
              </tr>
            </thead>
            <tbody>
              <tr
                v-for="vm in vms"
                :key="vm.name"
                :class="{ 'fold-open': openDomains.has(vm.name) }"
              >
                <td class="fold-title">
                  <button
                    type="button"
                    class="fold-toggle"
                    :aria-expanded="openDomains.has(vm.name)"
                    :aria-label="`Details of ${vm.name}`"
                    @click="toggleDomain(vm.name)"
                  >
                    <ChevronRight :size="14" />
                  </button>
                  <div class="cell-mono">{{ vm.name }}</div>
                  <div class="fold-preview">
                    <span
                      class="status-dot"
                      :class="stateDot(vm.state)"
                    />
                    {{ stateLabel(vm.state) }}, {{ stagedLabel(vm) }}
                  </div>
                  <div class="cell-muted fold-detail">
                    {{ vm.disk_count }} disk<span v-if="vm.disk_count !== 1">s</span>
                    <span v-if="vm.chain_length > 0">
                      &middot; full + {{ vm.chain_length }} increments
                    </span>
                  </div>
                  <div
                    v-if="vm.last_error"
                    class="cell-muted vm-error"
                  >
                    {{ vm.last_error }}
                  </div>
                </td>
                <td data-label="State">
                  <span
                    class="badge"
                    :class="stateBadge(vm.state)"
                  >
                    {{ stateLabel(vm.state) }}
                  </span>
                </td>
                <td data-label="Mode">
                  <span
                    class="badge"
                    :class="modeBadge(vm.mode)"
                  >
                    {{ modeLabel(vm.mode) }}
                  </span>
                </td>
                <td data-label="Staged size">
                  <div class="cell-size">
                    {{ stagedLabel(vm) }}
                  </div>
                  <div
                    v-if="vm.effective_limit_bytes > 0"
                    class="progress-track vm-usage"
                  >
                    <div
                      class="progress-bar"
                      :class="usageTone(vm)"
                      :style="{ width: `${usedPercent(vm)}%` }"
                    />
                  </div>
                </td>
                <td data-label="Limit (GiB)">
                  <input
                    class="input input-sm vm-limit"
                    type="number"
                    min="0"
                    :value="limitInput(vm)"
                    :disabled="!canEdit || rowSaving === vm.name || snapshotting === vm.name"
                    :aria-label="`Limit for ${vm.name} in GiB`"
                    placeholder="Host default"
                    @change="onLimitChange(vm, $event)"
                  />
                </td>
                <td
                  data-label="Backed up"
                  class="fold-switch"
                >
                  <ToggleSwitch
                    :model-value="vm.included"
                    :disabled="!canEdit || rowSaving === vm.name || snapshotting === vm.name"
                    :label="`Back up ${vm.name}`"
                    @update:model-value="onIncludedChange(vm, $event)"
                  />
                </td>
                <td class="td-action">
                  <button
                    v-if="canEdit"
                    type="button"
                    class="btn btn-sm"
                    :disabled="!vm.included || snapshotting === vm.name || rowSaving === vm.name"
                    @click="snapshotVm(vm)"
                  >
                    {{ snapshotting === vm.name ? 'Snapshotting...' : 'Snapshot' }}
                  </button>
                  <button
                    v-if="canEdit"
                    type="button"
                    class="btn btn-sm"
                    @click="restoring = vm.name"
                  >
                    Restore
                  </button>
                </td>
              </tr>
            </tbody>
          </table>
        </div>
        <p class="field-hint flush-row vm-note">{{ backedUpHint }}</p>
      </section>
    </div>

    <VmRestoreWizard
      v-if="restoring"
      :open="restoring !== null"
      :agent="agent"
      :domain-name="restoring"
      :staging-dir="stagingDir"
      @close="restoring = null"
      @restored="restored"
    />
  </template>
</template>

<style scoped>
/* The settings and the domains are one ruled card, so no gap parts them;
   an open form keeps one under its buttons. */
.vm-sections {
  display: flex;
  flex-direction: column;
}

.vm-sections--editing {
  gap: var(--space-6);
}

.vm-caption {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--space-5);
}

.vm-note {
  margin: 0;
  padding-block: var(--space-5);
}

.vm-asked-link {
  font-weight: 600;
  color: var(--accent);
}

.vm-usage {
  margin-top: var(--space-2);
}

.vm-limit {
  /* Wide enough for the "Host default" placeholder. */
  width: 8.5rem;
  text-align: right;
}

.vm-error {
  color: var(--danger);
}
</style>
