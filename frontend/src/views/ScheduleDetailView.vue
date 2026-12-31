<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { runLogLink } from '../utils/activityLink'
import { legacyDetailLink } from '../utils/legacyDetailLink'
import { hostsWithoutPaths, useHostSources } from '../composables/useHostSources'
import DocsLink from '../components/DocsLink.vue'
import SourceNotSetUp from '../components/SourceNotSetUp.vue'
import { ref, computed, onMounted, watch } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { storeToRefs } from 'pinia'
import { useAuthStore } from '../stores/auth'
import {
  getSchedule,
  updateSchedule,
  deleteSchedule,
  runSchedule,
  cancelSchedule,
  listScheduleRepos,
  getScheduleCatchUpSources,
  listScheduleTargets,
  getScheduleBackupSources,
  listScheduleReports,
  deleteFailedScheduleReports,
  countFailedScheduleReports,
  getScheduleHealth,
  type ScheduleRepoTarget,
} from '../api/schedules'
import { listAgents } from '../api/agents'
import { getDependencyHost, getScheduleDependencies } from '../api/dependencyHosts'
import { checkMachine } from '../api/machines'
import { listRepos } from '../api/repos'
import { cronToHuman } from '../utils/cron'
import { lvmSnapshotPercentProblem } from '../utils/fsSnapshot'
import { retentionProblem } from '../utils/retention'
import { extractBlobError, extractError } from '../utils/error'
import { logger } from '../utils/logger'
import { useToast } from '../composables/useToast'
import { useWebSocket } from '../composables/useWebSocket'
import { useElapsedClock } from '../composables/useElapsedTimer'
import { useTimeout } from '../composables/useTimeout'
import {
  agentOverridePayload,
  ownPathsPayload,
  primaryRepoId as primaryTargetRepoId,
  repoTargetsProblem,
  scheduleFormPayload,
  sourcesProblem,
  type ScheduleFormPayload,
} from '../utils/schedulePayload'
import { normalizeBackupStatus } from '../utils/backupStatus'
import { isAgentOffline, lastSeenText } from '../utils/agent'
import {
  dependencyCheckOutcomeText,
  dependencyWaitBadge,
  normalizeScheduleDependencies,
} from '../utils/scheduleDependencies'
import { parseArchiveProgress } from '../utils/archiveProgress'
import { cachedHookOutput } from '../composables/useHookOutputCache'
import { describeDump, runningDump, type RunningDump } from '../utils/databaseDump'
import { appendHookOutput, parseHookOutput, type HookOutputEntry } from '../utils/hookOutput'
import MountsPanel from '../components/MountsPanel.vue'
import ScheduleHeader from '../components/ScheduleHeader.vue'
import ScheduleOverviewTab from '../components/ScheduleOverviewTab.vue'
import ScheduleSettingsTab from '../components/ScheduleSettingsTab.vue'
import ScheduleSourcesTab from '../components/ScheduleSourcesTab.vue'
import ScheduleBackupsTab from '../components/ScheduleBackupsTab.vue'
import { useArchiveDeletionEvents } from '../composables/useArchiveDeletionEvents'
import { useReportsPager } from '../composables/useReportsPager'
import { DEFAULT_SCHEDULE_FORM_STATE } from '../types/scheduleForm'
import type { ScheduleAgentOverrides, ScheduleFormState } from '../types/scheduleForm'
import BaseSpinner from '../components/BaseSpinner.vue'
import SchedulePauseBanner from '../components/SchedulePauseBanner.vue'
import type { AgentRow } from '../types/agent'
import type { ReportRow } from '../types/report'
import type { ScheduleRepoOption, ScheduleRow, ScheduleType, ScheduleView } from '../types/schedule'
import { scheduleTypeLabel } from '../utils/scheduleType'
import type { HealthSummaryResponse } from '../types/generated/HealthSummaryResponse'
import type {
  HookCommand,
  ScheduleCatchUpSourcesResponse,
  ScheduleDependenciesResponse,
  ScheduleTargetResponse,
} from '../types/generated'
import type { Repo } from '../types/repo'
import BaseModal from '../components/BaseModal.vue'
import BaseTabs, { type TabOption } from '../components/BaseTabs.vue'
import { isScheduleSourcesSection, type ScheduleSourcesSection } from '../utils/scheduleSources'
import { isScheduleSettingsSection, type ScheduleSettingsSection } from '../utils/scheduleSettings'

/**
 * A schedule's detail page: a persistent header, then up to four tabs -
 * Overview, Backups (the archive browser) and Sources (what it backs up),
 * both for the backup type only, and Settings - following the same shape as
 * the agent detail page. Create mode has no status to show yet, so it skips
 * straight to Settings.
 */
const props = defineProps<{ id: string }>()
const route = useRoute()
const router = useRouter()

// An old link (a Logs tab, a moved settings section) lands where that place lives now.
watch(
  () => route.query,
  (query) => {
    const to = legacyDetailLink(query, { scheduleId: Number(props.id) })
    if (to) router.replace(to)
  },
  { immediate: true },
)

const { isAdmin, canViewWakeSecrets } = storeToRefs(useAuthStore())

const schedule = ref<ScheduleView | null>(null)
const agents = ref<AgentRow[]>([])
const repos = ref<Repo[]>([])
const repo = computed(() => repos.value.find((r) => r.id === primaryRepoId.value) ?? null)
const scheduleTargets = ref<ScheduleTargetResponse[]>([])
const health = ref<HealthSummaryResponse[]>([])
const loading = ref(false)
const error = ref<string | null>(null)
const saving = ref(false)
const saveError = ref<string | null>(null)
const saveSuccess = ref(false)
// Cancelled on unmount, so leaving the page right after a save cannot write
// to a ref nothing renders any more.
const saveSuccessTimeout = useTimeout()
const showDeleteDialog = ref(false)
const deleteLoading = ref(false)
const runNowLoading = ref(false)
const retryingAgentId = ref<number | null>(null)
const cancelLoading = ref(false)
const backupRunning = ref(false)
const reportsPager = useReportsPager((limit, offset) =>
  listScheduleReports(props.id, limit, offset),
)
const reports = reportsPager.reports
const reportsLoading = reportsPager.loading
const reportsError = reportsPager.error
const { success: toastSuccess, error: toastError } = useToast()
const { onMessage } = useWebSocket()
const selectedAgentIds = ref<number[]>([])
const repoTargets = ref<ScheduleRepoTarget[]>([])
/**
 * The targets as loaded or last saved. They leave out a repository the caller
 * may not read, so a save sends the list only when it was changed: sending it
 * back would ask to drop the ones left out.
 */
const storedRepoTargets = ref<ScheduleRepoTarget[]>([])

function sameTargets(a: ScheduleRepoTarget[], b: ScheduleRepoTarget[]): boolean {
  return (
    a.length === b.length &&
    a.every((t, i) => t.repo_id === b[i].repo_id && t.required === b[i].required)
  )
}
/**
 * The schedule's repositories whose host did not answer for an occurrence and
 * are waiting to be caught up. Kept apart from `repoTargets`, which is the
 * Settings form's own state and is sent back on save.
 */
const pendingRepoCatchUps = ref<number[]>([])
/**
 * The dependencies this schedule's agents need, and the runs skipped while one
 * of them did not answer - see `loadDependencies`.
 */
const scheduleDependencies = ref<ScheduleDependenciesResponse>(normalizeScheduleDependencies(null))
const checkingDependencyId = ref<number | null>(null)
/**
 * The schedule's primary target, as the server decides it: the first
 * *required* target, not the first one written. Taking `repoTargets[0]` here
 * would disagree with `schedules.repo_id` for a list that writes a best-effort
 * copy first - a shape the API accepts on purpose - and this drives the
 * repository name the page shows.
 */
const primaryRepoId = computed(() => schedule.value?.repo_id ?? null)
const onFailure = ref<'stop' | 'continue'>('stop')
const usePerHostPaths = ref(false)
const perHostSources = ref<Record<number, string>>({})
/** Whether the schedule on screen has per-host paths saved on the server. */
const savedPerHostPaths = ref(false)

// The Advanced section's per-agent overrides, grouped so the tab component
// takes one v-model instead of seven.
function emptyAgentOverrides(): ScheduleAgentOverrides {
  return {
    usePerHostExcludes: false,
    perHostExcludes: {},
    usePerHostIncludes: false,
    perHostIncludes: {},
    usePerHostFileChangePatterns: false,
    perHostFileChangePatterns: {},
    usePerAgentCmds: false,
    perAgentPreCmds: {},
    perAgentPostCmds: {},
  }
}

const agentOverrides = ref<ScheduleAgentOverrides>(emptyAgentOverrides())

interface ArchiveProgressData {
  hostname: string
  nfiles: number
  originalSize: number
  currentPath: string
}
const archiveProgress = ref<ArchiveProgressData | null>(null)
const hookOutput = ref<HookOutputEntry[]>([])
const backupDump = ref<RunningDump | null>(null)
const backupHostname = ref<string | null>(null)
const backupArchiveName = ref<string | null>(null)
const backupStartedAt = ref<number | null>(null)
/**
 * The host the in-flight run belongs to. A Run now or Retry for a host that is
 * offline is held until it reconnects, and the page should say that rather
 * than show a backup in progress that never moves.
 */
const backupAgentId = ref<number | null>(null)
const backupQueued = computed(() => {
  if (!backupRunning.value || backupAgentId.value === null) return false
  // A run that has reported progress or a dump got going; losing its connection after
  // that does not make it queued (BackupProgressCard applies the same rule).
  if (archiveProgress.value !== null || backupDump.value !== null) return false
  return agentMap.value.get(backupAgentId.value)?.is_connected === false
})
const { now } = useElapsedClock(backupRunning)
const backupDumpText = computed(() => backupDump.value && describeDump(backupDump.value, now.value))
const backupElapsedSecs = computed(() =>
  backupStartedAt.value === null
    ? 0
    : Math.max(0, Math.floor((now.value - backupStartedAt.value) / 1000)),
)

const lastSuccessfulReport = computed<ReportRow | null>(
  () =>
    reports.value.find((r) => {
      const status = normalizeBackupStatus(r.status)
      return status === 'success' || status === 'warning'
    }) ?? null,
)

const selectedBackupReport = ref<ReportRow | null>(null)

const backupsTab = ref<InstanceType<typeof ScheduleBackupsTab> | null>(null)

const estimatedRemainingSecs = computed<number | null>(() => {
  const ref = lastSuccessfulReport.value
  if (!ref || !archiveProgress.value || ref.original_size === 0) return null
  const fraction = archiveProgress.value.originalSize / ref.original_size
  if (fraction <= 0) return null
  const estimatedTotal = backupElapsedSecs.value / fraction
  return Math.max(0, Math.round(estimatedTotal - backupElapsedSecs.value))
})

type TabId = 'overview' | 'backups' | 'sources' | 'settings'

function isTabId(value: unknown): value is TabId {
  return value === 'overview' || value === 'backups' || value === 'sources' || value === 'settings'
}

const activeTab = computed<TabId>({
  get() {
    const t = route.query.tab
    if (!isTabId(t)) return 'overview'
    // Backups and Sources only exist for backup-type schedules - a bookmarked
    // or shared link to one for a non-backup schedule falls back rather than
    // rendering a tab `visibleTabs` doesn't even list.
    if ((t === 'backups' || t === 'sources') && !isBackup.value) return 'overview'
    return t
  },
  set(val: TabId) {
    router.replace({ query: { ...route.query, tab: val } })
  },
})

const settingsSection = computed<ScheduleSettingsSection>({
  get() {
    return isScheduleSettingsSection(route.query.section) ? route.query.section : 'general'
  },
  set(val: ScheduleSettingsSection) {
    router.replace({ query: { ...route.query, section: val } })
  },
})

const sourcesSection = computed<ScheduleSourcesSection>({
  get() {
    return isScheduleSourcesSection(route.query.section) ? route.query.section : 'files'
  },
  set(val: ScheduleSourcesSection) {
    router.replace({ query: { ...route.query, section: val } })
  },
})

/**
 * A run's output, from the Overview's run detail. This schedule's Backups tab
 * is an archive browser and a failed run wrote no archive, so the error opens
 * on the run's own row in the Activity log, expanded.
 */
/** The schedule's whole run history lives in the Activity log, filtered to it. */
function openActivityLog(): void {
  router.push({ path: '/activity', query: { category: 'backup', schedule_id: String(props.id) } })
}

function openReportDetail(r: ReportRow): void {
  const agent = agentMap.value.get(r.agent_id ?? 0)
  const hostname = agent?.hostname ?? r.hostname
  if (!hostname) {
    logger.error('cannot open a run whose host is unknown', r.id)
    return
  }
  router.push(runLogLink({ hostname, scheduleId: Number(props.id), reportId: r.id }))
}

const scheduleType = computed<ScheduleType>(() => schedule.value?.schedule_type ?? 'backup')
const isBackup = computed(() => scheduleType.value === 'backup')

/**
 * Backups carries no count: it is the archive browser, and the true archive
 * count isn't known until it loads.
 */
const visibleTabs = computed<TabOption<TabId>[]>(() => {
  const tabs: TabOption<TabId>[] = [{ id: 'overview', label: 'Overview' }]
  if (isBackup.value) {
    tabs.push({ id: 'backups', label: 'Backups' }, { id: 'sources', label: 'Sources' })
  }
  tabs.push({ id: 'settings', label: 'Settings' })
  return tabs
})

const agentMap = computed(() => {
  const m = new Map<number, AgentRow>()
  agents.value.forEach((c) => m.set(c.id, c))
  return m
})

/** The saved schedule's known targets, in order. */
const targetHosts = computed(() =>
  selectedAgentIds.value.flatMap((id) => {
    const agent = agentMap.value.get(id)
    return agent ? [agent] : []
  }),
)

/**
 * The saved schedule's hosts with no backup paths while it takes each host's
 * files: it backs up no files on them. Kept in view since a schedule can be
 * moved to such a host and its paths set up afterwards.
 */
const fileHostsMissing = computed(() =>
  schedule.value?.files_mode === 'host' ? hostsWithoutPaths(targetHosts.value) : [],
)

/**
 * The saved schedule's hosts with no VMs or no database sources set up, read
 * only while the schedule takes them: on those hosts its archives hold none,
 * which the agent only says in its own log.
 */
const { hostsWithout: hostsWithoutSource } = useHostSources(
  () =>
    schedule.value?.vm_snapshot_enabled || schedule.value?.database_backup_enabled
      ? targetHosts.value
      : [],
  { canReadDatabases: () => isAdmin.value },
)
const vmHostsMissing = computed(() =>
  schedule.value?.vm_snapshot_enabled ? hostsWithoutSource('vms') : [],
)
const dumpHostsMissing = computed(() =>
  schedule.value?.database_backup_enabled ? hostsWithoutSource('databases') : [],
)

const headerTypeLabel = computed(() => scheduleTypeLabel(scheduleType.value))
const headerCronSummary = computed(
  () => cronToHuman(form.value.cron_expression) || form.value.cron_expression,
)
const repoName = computed(() => repo.value?.name ?? null)
/** The repositories the saved schedule writes into: a mount of any of them holds up its runs. */
const mountRepoIds = computed(() => storedRepoTargets.value.map((t) => t.repo_id))
/**
 * The schedule's targets resolved to names, in write order. `repos` is the
 * viewer's permission-filtered list, so a target they cannot see falls back to
 * its id rather than rendering blank - the same treatment the settings editor
 * gives a hidden target.
 */
const repoOptions = computed<ScheduleRepoOption[]>(() =>
  repoTargets.value.map((t) => ({
    id: t.repo_id,
    name: repos.value.find((r) => r.id === t.repo_id)?.name ?? `#${t.repo_id}`,
    required: t.required,
  })),
)

// Spread rather than shared by reference: this ref is mutated in place
// elsewhere (e.g. populateForm(), the backup_sources assignment below), and
// DEFAULT_SCHEDULE_FORM_STATE is a module-level singleton every schedule page
// instance imports.
const form = ref<ScheduleFormState>({ ...DEFAULT_SCHEDULE_FORM_STATE })

function agentLabel(id: number): string {
  const c = agents.value.find((x) => x.id === id)
  return c ? (c.display_name ?? c.hostname) : `#${id}`
}

/**
 * `loadData` asks for this schedule's health alone, so the rows already belong
 * to it and only the target host is left to match on. `health` has no other
 * writer - no WebSocket handler touches it - so a second filter by
 * `schedule_id` here would never remove anything.
 */
function healthForAgent(agentId: number): HealthSummaryResponse | null {
  const hostname = agentMap.value.get(agentId)?.hostname
  if (!hostname) return null
  return health.value.find((h) => h.hostname === hostname) ?? null
}

const overdueTargetCount = computed(
  () => selectedAgentIds.value.filter((id) => healthForAgent(id)?.is_overdue).length,
)

function connectivityNote(agentId: number): string {
  const agent = agentMap.value.get(agentId)
  if (!agent || !isAgentOffline(agent)) return ''
  return `Agent offline (${lastSeenText(agent)})`
}

onMounted(() => {
  loadData()
})

function populateForm(s: ScheduleRow): void {
  form.value = {
    name: s.name,
    cron_expression: s.cron_expression,
    enabled: s.enabled,
    canary_enabled: s.canary_enabled,
    vm_snapshot_enabled: s.vm_snapshot_enabled ?? false,
    database_backup_enabled: s.database_backup_enabled ?? false,
    fs_snapshot: s.fs_snapshot ?? DEFAULT_SCHEDULE_FORM_STATE.fs_snapshot,
    lvm_snapshot_percent:
      s.lvm_snapshot_percent ?? DEFAULT_SCHEDULE_FORM_STATE.lvm_snapshot_percent,
    exclude_patterns: s.exclude_patterns_raw ?? '',
    include_patterns: s.include_patterns_raw ?? '',
    file_change_patterns: s.file_change_patterns_raw ?? '',
    ignore_global_excludes: s.ignore_global_excludes,
    keep_hourly: s.keep_hourly ?? 0,
    keep_daily: s.keep_daily,
    keep_weekly: s.keep_weekly,
    keep_monthly: s.keep_monthly,
    keep_yearly: s.keep_yearly,
    compact_enabled: s.compact_enabled,
    rate_limit_kbps: s.rate_limit_kbps ?? 0,
    pre_backup_commands: s.pre_backup_commands,
    post_backup_commands: s.post_backup_commands,
    hook_timeout_seconds: s.hook_timeout_seconds,
    missed_backup_threshold: s.missed_backup_threshold,
    wake_override: s.wake_override,
    catch_up_min_lead_minutes: s.catch_up_min_lead_minutes,
    restore_test_interval_days: s.restore_test_interval_days,
    backup_sources: '',
    files_mode: s.files_mode,
    run_host_commands: s.run_host_commands,
    run_host_commands_with_own_files: s.run_host_commands_with_own_files,
  }
  onFailure.value = s.on_failure
}

/**
 * Incremented per load so a response that outlives the schedule it was asked
 * for cannot overwrite the current one. The secondary fetches below settle
 * after `loadData` has already returned, so switching schedules mid-flight
 * would otherwise let the old page's health or reports land on the new one.
 */
let loadGeneration = 0

/**
 * Everything below describes one schedule, and since the load was split none of
 * it is written in the same tick as the rest any more.
 * Clearing it up front keeps the page self-consistent while the new schedule's
 * health, reports and counts are still in flight: two schedules that share a
 * target host would otherwise show the old one's health row - `healthForAgent`
 * matches on hostname alone - and its running-backup banner, under the new
 * one's name. The load generation counter cannot cover this; it only stops a
 * late response overwriting a newer one, never the value already on screen.
 *
 * `schedule` goes too, so the page renders nothing rather than the previous
 * schedule's name over the incoming one's badges - which is what a core load
 * that fails, or simply has not landed yet, would otherwise leave on screen.
 */
function clearScheduleState(): void {
  schedule.value = null
  // Each of these is only ever switched *on* by a load - a schedule with no
  // per-host data leaves them untouched - so without a reset here the previous
  // schedule's per-host paths and override toggles survive the switch and a
  // save would write them onto the schedule now on screen.
  usePerHostPaths.value = false
  perHostSources.value = {}
  savedPerHostPaths.value = false
  agentOverrides.value = emptyAgentOverrides()
  health.value = []
  reports.value = []
  // reportsPager's own `total` isn't touched by resetting `reports` above (it
  // is a separate ref, not derived) - without clearing it too, the Backups
  // tab's "Load more" note would show the previous schedule's count until
  // its own reportsPager.load() call below resolves.
  reportsPager.total.value = 0
  failedReportCount.value = 0
  backupRunning.value = false
  backupHostname.value = null
  backupArchiveName.value = null
  backupStartedAt.value = null
  backupAgentId.value = null
  archiveProgress.value = null
  hookOutput.value = []
  backupDump.value = null
  scheduleDependencies.value = normalizeScheduleDependencies(null)
}

/**
 * Only the schedule itself, its hosts, its repositories and its sources decide
 * what the page renders; health, the recent-report list and the failed-report
 * count fill in badges and the "backup running" banner afterwards. They all
 * start together, but the loading spinner waits on the first group alone -
 * awaiting the whole set held the Settings tab behind data it never reads.
 */
async function loadData(): Promise<void> {
  const generation = ++loadGeneration
  const scheduleId = props.id
  const isCurrent = (): boolean => generation === loadGeneration
  clearScheduleState()

  countFailedScheduleReports(scheduleId)
    .then((count) => {
      if (isCurrent()) failedReportCount.value = count
    })
    .catch((e: unknown) => logger.error('countFailedScheduleReports failed', e))

  // Scoped to this schedule: the unfiltered summary covers every schedule
  // target in the installation, and this page shows one schedule's.
  getScheduleHealth({ scheduleId })
    .then((healthRows) => {
      if (isCurrent()) health.value = healthRows
    })
    .catch((e: unknown) => logger.error('getScheduleHealth failed', e))

  // Started here but applied after the await below, so `agentMap` is populated
  // by the time the running-backup banner looks a hostname up. Unlike the
  // other deferred fetches above, this doesn't need its own isCurrent() guard
  // when it lands - reportsPager.load() already discards a stale response via
  // its own loadToken (see useReportsPager.ts), so reports.value/total.value
  // are always left holding whichever call was issued most recently.
  const reportsPromise = reportsPager.load()

  loading.value = true
  error.value = null

  // The writes, the spinner and the error banner are all gated on the same
  // generation check. `useAsyncAction` could not do that: it clears its
  // loading flag in a `finally` that knows nothing about which load it
  // belongs to, so the abandoned load settling first would drop the spinner
  // while the current schedule was still on its way - leaving neither
  // spinner nor page - and a late failure of its own would raise an error
  // banner for the schedule the user has already left.
  const applyCoreLoad = async (): Promise<void> => {
    const [scheduleRow, agentRows, repoRows, targetRows, repoTargetRows, sourcesResponse] =
      await Promise.all([
        getSchedule(scheduleId),
        listAgents(),
        listRepos(),
        listScheduleTargets(scheduleId),
        listScheduleRepos(scheduleId),
        getScheduleBackupSources(scheduleId),
      ])
    // The deferred fetches below are guarded one by one; this group needs the
    // same check. Without it a slow load for the schedule the user has left
    // still lands, putting its name and targets back on screen beside the
    // schedule they actually navigated to - whose health and reports are
    // guarded, so they stay.
    if (!isCurrent()) return
    schedule.value = scheduleRow
    agents.value = agentRows
    repos.value = repoRows
    scheduleTargets.value = targetRows
    repoTargets.value = repoTargetRows.map((t) => ({
      repo_id: t.repo_id,
      required: t.required,
    }))
    storedRepoTargets.value = repoTargets.value.map((t) => ({ ...t }))
    pendingRepoCatchUps.value = repoTargetRows
      .filter((t) => t.catch_up_pending_for != null)
      .map((t) => t.repo_id)
    const sorted = [...targetRows].sort((a, b) => a.execution_order - b.execution_order)
    selectedAgentIds.value = sorted.map((t) => t.agent_id)
    populateForm(scheduleRow)

    const sources = sourcesResponse
    form.value.backup_sources = (sources.backup_sources ?? []).join('\n')
    const perHost = sources.backup_sources_per_agent ?? []
    if (perHost.length > 0) {
      usePerHostPaths.value = true
      savedPerHostPaths.value = true
      const map: Record<number, string> = {}
      for (const entry of perHost) {
        map[Number(entry.agent_id)] = entry.paths.join('\n')
      }
      perHostSources.value = map
    }
    const perHostExcludeEntries = sources.exclude_patterns_per_agent ?? []
    if (perHostExcludeEntries.length > 0) {
      agentOverrides.value.usePerHostExcludes = true
      const map: Record<number, string> = {}
      for (const entry of perHostExcludeEntries) {
        map[Number(entry.agent_id)] = entry.raw_text
      }
      agentOverrides.value.perHostExcludes = map
    }
    const perHostIncludeEntries = sources.include_patterns_per_agent ?? []
    if (perHostIncludeEntries.length > 0) {
      agentOverrides.value.usePerHostIncludes = true
      const map: Record<number, string> = {}
      for (const entry of perHostIncludeEntries) {
        map[Number(entry.agent_id)] = entry.raw_text
      }
      agentOverrides.value.perHostIncludes = map
    }
    const perHostFileChangePatternsEntries = sources.file_change_patterns_per_agent ?? []
    if (perHostFileChangePatternsEntries.length > 0) {
      agentOverrides.value.usePerHostFileChangePatterns = true
      const map: Record<number, string> = {}
      for (const entry of perHostFileChangePatternsEntries) {
        map[Number(entry.agent_id)] = entry.raw_text
      }
      agentOverrides.value.perHostFileChangePatterns = map
    }
    const perAgentCmdEntries = sources.commands_per_agent ?? []
    if (perAgentCmdEntries.length > 0) {
      agentOverrides.value.usePerAgentCmds = true
      const preMap: Record<number, HookCommand[]> = {}
      const postMap: Record<number, HookCommand[]> = {}
      for (const entry of perAgentCmdEntries) {
        preMap[Number(entry.agent_id)] = entry.pre_backup_commands
        postMap[Number(entry.agent_id)] = entry.post_backup_commands
      }
      agentOverrides.value.perAgentPreCmds = preMap
      agentOverrides.value.perAgentPostCmds = postMap
    }
  }

  const catchUpPromise = loadCatchUpSources(isCurrent)
  void loadDependencies(isCurrent)

  try {
    await applyCoreLoad()
  } catch (e) {
    if (isCurrent()) error.value = await extractBlobError(e, 'Failed to load schedule')
  } finally {
    if (isCurrent()) loading.value = false
  }

  await catchUpPromise
  await reportsPromise
  if (!isCurrent() || schedule.value == null) return
  const runningReport = findRunningReport()
  backupRunning.value = runningReport !== undefined
  backupAgentId.value = runningReport?.agent_id ?? null
  if (runningReport) {
    const agent = agentMap.value.get(runningReport.agent_id ?? 0)
    backupHostname.value = agent?.display_name ?? agent?.hostname ?? null
    backupStartedAt.value = new Date(runningReport.started_at).getTime()
    hookOutput.value = cachedHookOutput((o) => o.scheduleId === Number(scheduleId))
  }
}

const catchUpSources = ref<ScheduleCatchUpSourcesResponse | null>(null)

const dependencyWaits = computed(() =>
  scheduleDependencies.value.waiting.filter((w) => w.schedule_id === schedule.value?.id),
)
const headerDependencyWait = computed(() => dependencyWaitBadge(dependencyWaits.value))

/**
 * They fill in the Overview's attention box, its Schedule info and the header
 * badge, so a failure is logged rather than raised over a page whose every
 * other part loaded.
 */
async function loadDependencies(isCurrent: () => boolean = () => true): Promise<void> {
  try {
    const response = await getScheduleDependencies(Number(props.id))
    if (!isCurrent()) return
    scheduleDependencies.value = normalizeScheduleDependencies(response)
  } catch (e: unknown) {
    logger.error('failed to load schedule dependencies', e)
  }
}

/** Asks a dependency whether it is back, and catches up whatever waits on it if so. */
async function checkDependency(dependencyHostId: number): Promise<void> {
  const name =
    scheduleDependencies.value.waiting.find((w) => w.dependency_host_id === dependencyHostId)
      ?.dependency_name ?? `#${dependencyHostId}`
  checkingDependencyId.value = dependencyHostId
  try {
    // Asked through its machine, which also catches up whatever else waits on it.
    const { machine_id: machineId } = await getDependencyHost(dependencyHostId)
    toastSuccess(dependencyCheckOutcomeText(name, await checkMachine(machineId)))
  } catch (e: unknown) {
    toastError(extractError(e))
  } finally {
    checkingDependencyId.value = null
    await loadDependencies()
  }
}

/**
 * Which of this schedule's hosts and repositories are marked as not always
 * online, for the note beside its catch-up floor. Fetched on its own rather
 * than folded into the schedule row, since only the Settings tab shows it.
 *
 * Failure is silent by design: a missing note is worth less than an error
 * banner over a page whose every other part loaded, and the field stays
 * enabled rather than being disabled on a guess.
 *
 * `isCurrent` is `loadData`'s generation guard, for the same reason the other
 * deferred fetches take it: a slow answer for a schedule the user has already
 * left would otherwise name another schedule's hosts.
 */
async function loadCatchUpSources(isCurrent: () => boolean): Promise<void> {
  try {
    const sources = await getScheduleCatchUpSources(props.id)
    if (!isCurrent()) return
    catchUpSources.value = sources
  } catch (e: unknown) {
    logger.error('failed to load catch-up sources', e)
  }
}

/**
 * Re-fetches just the schedule row in the background (DataChanged), without
 * touching `form` or anything else `loadData()` populates - see `refreshAgent`
 * in AgentDetailView.vue and `refreshRepo` in RepoDetailView.vue for the same
 * pattern, and why: overwriting `form` here would discard an in-progress,
 * unsaved edit on the Sources or Settings tab every time an unrelated DataChanged fires
 * elsewhere in the app.
 */
async function refreshSchedule(): Promise<void> {
  try {
    schedule.value = await getSchedule(props.id)
  } catch (e: unknown) {
    logger.error('background schedule refresh failed', e)
  }
}

/** A section's own Save: the page's save, with its error handed back. */
async function commitFromSection(): Promise<string | null> {
  await save()
  return saveError.value
}

async function save(): Promise<void> {
  saving.value = true
  saveError.value = null
  saveSuccess.value = false
  try {
    const ownPaths = {
      usePerHostPaths: usePerHostPaths.value,
      perHostSources: perHostSources.value,
      clearSavedPerHost: savedPerHostPaths.value && !usePerHostPaths.value,
    }
    const payload: ScheduleFormPayload = {
      ...scheduleFormPayload(form.value),
      // Kept whatever the mode, so switching back to its own files finds them.
      ...ownPathsPayload(form.value, ownPaths, selectedAgentIds.value),
    }

    Object.assign(payload, agentOverridePayload(agentOverrides.value, selectedAgentIds.value))

    {
      const scheduleId = schedule.value?.id
      if (scheduleId == null) {
        saveError.value = 'Schedule not found'
        return
      }
      const savedTargets = repoTargets.value.map((t) => ({ ...t }))
      const targetsChanged = !sameTargets(savedTargets, storedRepoTargets.value)
      if (targetsChanged && repoTargetsProblem(savedTargets)) {
        saveError.value = 'Select at least one repository, and mark at least one of them required.'
        return
      }
      const sources = isBackup.value
        ? sourcesProblem(form.value, ownPaths, selectedAgentIds.value)
        : null
      if (sources) {
        saveError.value = `Under Sources, give this schedule ${sources}.`
        return
      }
      const retention = retentionProblem(form.value)
      if (retention) {
        saveError.value = `Enter ${retention} under Retention.`
        return
      }
      const percentProblem = lvmSnapshotPercentProblem(form.value)
      if (percentProblem) {
        saveError.value = `Enter ${percentProblem} under Advanced.`
        return
      }
      if (Number.isNaN(form.value.hook_timeout_seconds)) {
        saveError.value = 'Enter a valid hook command timeout under Advanced.'
        return
      }
      if (Number.isNaN(form.value.restore_test_interval_days)) {
        saveError.value = 'Enter a valid restore test interval under Advanced.'
        return
      }
      if (Number.isNaN(form.value.catch_up_min_lead_minutes)) {
        saveError.value = 'Enter a valid catch-up cutoff under General.'
        return
      }
      const updated = await updateSchedule(scheduleId, {
        ...payload,
        agent_ids: selectedAgentIds.value,
        ...(targetsChanged && {
          repo_id: primaryTargetRepoId(savedTargets),
          repo_targets: savedTargets,
        }),
        on_failure: onFailure.value,
      })
      schedule.value = updated
      storedRepoTargets.value = savedTargets
      // The schedule row carries no paths (they are their own endpoint, read
      // on load), so the ones just saved are kept rather than blanked.
      const savedPaths = form.value.backup_sources
      populateForm(updated)
      form.value.backup_sources = savedPaths
      agentOverrides.value = { ...agentOverrides.value, clearPerHost: false }
      savedPerHostPaths.value = usePerHostPaths.value
      saveSuccess.value = true
      saveSuccessTimeout.start(() => {
        saveSuccess.value = false
      }, 3000)
    }
  } catch (e: unknown) {
    saveError.value = extractError(e, 'Failed to save schedule')
  } finally {
    saving.value = false
  }
}

async function confirmDeleteSchedule(): Promise<void> {
  deleteLoading.value = true
  try {
    await deleteSchedule(props.id)
    router.push('/schedules')
  } catch (e: unknown) {
    error.value = extractError(e, 'Failed to delete schedule')
  } finally {
    deleteLoading.value = false
    showDeleteDialog.value = false
  }
}

// Counted separately from `reports.value` (which the report list's own
// `limit` bounds) so the menu label and confirmation dialog never
// understate how many records the unbounded delete is actually about to
// remove.
const failedReportCount = ref(0)
const showCleanFailedDialog = ref(false)
const cleaningFailedReports = ref(false)

async function confirmCleanFailedReports(): Promise<void> {
  cleaningFailedReports.value = true
  try {
    const result = await deleteFailedScheduleReports(props.id)
    showCleanFailedDialog.value = false
    toastSuccess(
      result.deleted === 1
        ? 'Deleted 1 failed backup report.'
        : `Deleted ${result.deleted} failed backup reports.`,
    )
    await loadReports()
  } catch (e: unknown) {
    toastError(extractError(e))
  } finally {
    cleaningFailedReports.value = false
  }
}

async function runNow(agentId?: number): Promise<void> {
  if (agentId != null) {
    retryingAgentId.value = agentId
  } else {
    runNowLoading.value = true
  }
  try {
    await runSchedule(props.id, agentId != null ? { agent_ids: [agentId] } : {})
    toastSuccess(runStartedText(agentId))
    // The pending report row is inserted before the run-now request even
    // returns, so this is a reliable way to pick up the running state right
    // away rather than depending solely on the BackupStarted WS broadcast -
    // which a burst of BackupLog lines from the run it announces can itself
    // delay past the point the run has already finished.
    await loadReports()
  } catch (e: unknown) {
    toastError(extractError(e))
  } finally {
    if (agentId != null) {
      retryingAgentId.value = null
    } else {
      runNowLoading.value = false
    }
  }
}

/**
 * What pressing Run now or Retry did. A host that is offline gets its run
 * queued until it reconnects, and "started" would promise more than that.
 */
function runStartedText(agentId: number | null | undefined): string {
  if (agentId == null) {
    return `${scheduleTypeLabel(schedule.value?.schedule_type ?? 'backup')} started.`
  }
  if (agentMap.value.get(agentId)?.is_connected === false) {
    return `Retry queued for ${agentLabel(agentId)} - it runs when the host reconnects.`
  }
  return `Retry started for ${agentLabel(agentId)}.`
}

async function loadReports(): Promise<void> {
  // Independent of the report list below: it backs a menu badge, not the
  // page itself, so a failure here must not mark the whole refresh failed.
  countFailedScheduleReports(props.id)
    .then((count) => {
      failedReportCount.value = count
    })
    .catch((e: unknown) => logger.error('countFailedScheduleReports failed', e))
  await reportsPager.load()
  const runningReport = findRunningReport()
  backupRunning.value = runningReport !== undefined
  backupAgentId.value = runningReport?.agent_id ?? null
}

function findRunningReport(): ReportRow | undefined {
  return reports.value.find((r) => {
    const status = normalizeBackupStatus(r.status)
    return status === 'pending' || status === 'started'
  })
}

function loadMoreReports(): void {
  void reportsPager.loadMore()
}

async function cancelBackup(): Promise<void> {
  cancelLoading.value = true
  try {
    await cancelSchedule(props.id)
    toastSuccess('Cancel request sent.')
  } catch (e: unknown) {
    toastError(extractError(e))
  } finally {
    cancelLoading.value = false
  }
}

onMessage('BackupStarted', (payload) => {
  if (payload.schedule_id != null && payload.schedule_id !== Number(props.id)) return
  if (
    payload.schedule_id == null &&
    !(repo.value != null && payload.target_name === repo.value.name)
  )
    return
  const agent = agents.value.find((a) => a.id === payload.agent_id)
  backupRunning.value = true
  backupAgentId.value = payload.agent_id
  backupHostname.value = agent?.display_name ?? payload.hostname
  backupArchiveName.value = payload.archive_name ?? null
  archiveProgress.value = null
  hookOutput.value = []
  backupDump.value = null
  backupStartedAt.value = Date.parse(payload.started_at)
})

onMessage('BackupCompleted', (payload) => {
  // Matched the same way as BackupStarted above: by schedule_id when the
  // report has one, since a repo can be shared by more than one schedule
  // (e.g. two daily jobs against the same target) - a schedule_id-only match
  // means a sibling schedule's completion on a shared repo can't clear this
  // page's running state while this schedule's own run is still in flight.
  // Falls back to checking every one of this schedule's own repo targets
  // (not just a single "primary" one) when schedule_id is absent, since a
  // multi-target schedule's completion on a secondary repo would otherwise
  // never clear this state either. Optional-chained rather than destructured:
  // this is websocket input, and a message without a report should be
  // ignored, not throw out of the handler.
  endBackup(payload.agent_id, payload.report?.schedule_id, payload.report?.repo_id)
})

// A backup that was cancelled, or lost with an agent that restarted, never
// completes - this is the only event that ends its progress card.
onMessage('BackupStopped', (payload) => {
  endBackup(payload.agent_id, payload.schedule_id, payload.repo_id)
})

function endBackup(
  agentId: number,
  scheduleId: number | null | undefined,
  repoId: number | null | undefined,
): void {
  if (repoId == null) return
  // Another host's backup ending says nothing about the one shown here.
  if (backupAgentId.value !== null && backupAgentId.value !== agentId) return
  if (scheduleId != null) {
    if (scheduleId !== Number(props.id)) return
  } else if (!repoTargets.value.some((t) => t.repo_id === repoId)) {
    return
  }
  backupRunning.value = false
  backupHostname.value = null
  backupArchiveName.value = null
  backupAgentId.value = null
  backupDump.value = null
}

// A queued run's host coming back (or a running one's dropping away) changes
// what the progress card says, so the connection state has to stay current.
async function refreshAgents(): Promise<void> {
  try {
    agents.value = await listAgents()
  } catch (e: unknown) {
    logger.error('background agent refresh failed', e)
  }
}
onMessage('AgentConnected', () => void refreshAgents())
onMessage('AgentDisconnected', () => void refreshAgents())

// Every other page with its own detail view (Repos, Hosts, ...) refreshes on
// DataChanged; this one didn't, so a manual or catch-up run's last_run_at/
// next_run_at bump - sent as its own DataChanged right after BackupCompleted,
// see ws/handler.rs's finalize_backup_completion - never showed up here
// without a manual page reload.
//
// Only `schedule` is re-fetched, not the full loadData() - that also calls
// populateForm(), which overwrites the Settings tab's form ref outright.
// DataChanged fires from 30+ unrelated call sites across the app, so doing
// that here would silently discard an in-progress, unsaved edit whenever any
// of them fired while this page happened to be open on the Settings tab -
// the same failure mode AgentDetailView's refreshAgent() and
// RepoDetailView's refreshRepo() already guard against for the same reason.
onMessage('DataChanged', () => {
  refreshSchedule().catch(logger.error)
  // A skip, a catch-up or a dependency coming back all change what the
  // Overview's waiting rows say.
  void loadDependencies()
})

/**
 * Whether a report on a running backup is about this schedule. Prefers
 * schedule_id, so progress arrives even before loadData() resolves the target
 * list; falls back to repo_id when schedule_id is absent.
 */
function isThisSchedule(scheduleId: number | null | undefined, repoId: number): boolean {
  if (scheduleId != null) return scheduleId === Number(props.id)
  return repoTargets.value.some((t) => t.repo_id === repoId)
}

onMessage('DatabaseDump', (payload) => {
  if (!isThisSchedule(payload.schedule_id, payload.repo_id)) return
  // Another host's dump is not part of the backup shown here.
  if (payload.agent_id !== backupAgentId.value) return
  backupDump.value = runningDump(payload.dump, backupDump.value)
})

onMessage('BackupLog', (payload) => {
  if (!isThisSchedule(payload.schedule_id, payload.repo_id)) return
  const progress = parseArchiveProgress(payload.line)
  if (progress !== null) {
    archiveProgress.value = {
      hostname: payload.hostname,
      nfiles: progress.nfiles,
      originalSize: progress.original_size,
      currentPath: progress.path ?? '',
    }
  }
  const hook = parseHookOutput(payload.line)
  if (hook !== null) hookOutput.value = appendHookOutput(hookOutput.value, hook)
})

// The Backups tab browses this schedule's archives and, for an admin, deletes
// them, so it needs the same three events the repository's Archives tab does -
// the repo-idle one above all, since it is what releases a row whose borg
// delete failed and left the archive in place. The reload here doubles as the
// tab's own DataChanged refresh, which is why there is no separate one.
// Every repository the schedule writes into, not just the ones the Backups tab
// is showing. The tab's one list holds all of its targets' archives, and its
// repository filter can narrow it while a delete is still running; the marker
// for a filtered-out repository survives that - so an event filtered out for
// naming a repository that is no longer on screen is an event nothing sends
// again. `RepoOpChanged` going idle
// is the only one that releases a delete that was accepted and then failed, so
// dropping it strands that row on "Deleting..." until a reload. The targets
// fall back to the schedule's own repository while they are still loading.
useArchiveDeletionEvents({
  target: () => backupsTab.value,
  repoIds: () => {
    const targets = repoOptions.value.map((o) => o.id)
    if (targets.length > 0) return targets
    return schedule.value?.repo_id != null ? [schedule.value.repo_id] : []
  },
  reload: () => loadReports(),
})

watch(
  () => props.id,
  () => {
    selectedBackupReport.value = null
    loadData()
  },
)
// Only a first visit with nothing loaded yet triggers a fetch here - reports
// are already kept fresh regardless of which tab is active (loadData() on
// mount, then every WebSocket DataChanged via useArchiveDeletionEvents's
// reload below). Refetching on every switch to this tab would discard the
// "Load more" progress the reports pager has made.
watch(activeTab, (tab) => {
  if (tab === 'backups' && reports.value.length === 0) {
    loadReports().catch(() => undefined)
  }
})
</script>

<template>
  <div class="schedule-detail">
    <nav class="detail-breadcrumb">
      <RouterLink
        to="/schedules"
        class="crumb-link"
      >
        Schedules
      </RouterLink>
      <span class="crumb-sep">/</span>
      <span class="crumb-current">
        <template v-if="schedule">{{
          schedule.name || scheduleTypeLabel(schedule.schedule_type)
        }}</template>
        <template v-else>#{{ props.id }}</template>
      </span>
    </nav>

    <div
      v-if="error"
      class="error-banner"
    >
      {{ error }}
    </div>

    <SchedulePauseBanner class="page-notice" />

    <BaseSpinner
      v-if="loading && !schedule"
      size="lg"
    />

    <template v-if="schedule">
      <ScheduleHeader
        v-if="schedule"
        :schedule="schedule"
        :type-label="headerTypeLabel"
        :cron-summary="headerCronSummary"
        :backup-running="backupRunning"
        :backup-queued="backupQueued"
        :run-now-loading="runNowLoading"
        :cancel-loading="cancelLoading"
        :overdue-count="overdueTargetCount"
        :failed-report-count="failedReportCount"
        :dependency-wait="headerDependencyWait"
        @run-now="runNow()"
        @cancel-backup="cancelBackup"
        @delete="showDeleteDialog = true"
        @clean-failed-reports="showCleanFailedDialog = true"
      />
      <div
        v-else
        class="page-header"
      >
        <h1 class="page-title">New Schedule</h1>
        <DocsLink topic="scheduleCreate" />
      </div>

      <SourceNotSetUp
        v-if="fileHostsMissing.length > 0"
        class="schedule-dump-mismatch"
        kind="files"
        :hosts="fileHostsMissing"
      />
      <SourceNotSetUp
        v-if="vmHostsMissing.length > 0"
        class="schedule-dump-mismatch"
        kind="vms"
        :hosts="vmHostsMissing"
      />
      <SourceNotSetUp
        v-if="dumpHostsMissing.length > 0"
        class="schedule-dump-mismatch"
        kind="databases"
        :hosts="dumpHostsMissing"
      />

      <BaseTabs
        v-model="activeTab"
        :tabs="visibleTabs"
        label="Schedule sections"
      />

      <MountsPanel
        :repo-ids="mountRepoIds"
        :is-admin="isAdmin"
      />

      <div class="tab-content fade-in">
        <ScheduleOverviewTab
          v-if="activeTab === 'overview' && schedule"
          :schedule="schedule"
          :targets="scheduleTargets"
          :repo-name="repoName"
          :repo-options="repoOptions"
          :pending-repo-catch-ups="pendingRepoCatchUps"
          :cron-summary="headerCronSummary"
          :agent-ids="selectedAgentIds"
          :agent-label="agentLabel"
          :health-for-agent="healthForAgent"
          :connectivity-note="connectivityNote"
          :retrying-agent-id="retryingAgentId"
          :reports="reports"
          :agents="agentMap"
          :backup-running="backupRunning"
          :backup-queued="backupQueued"
          :backup-hostname="backupHostname"
          :backup-archive-name="backupArchiveName"
          :backup-elapsed-secs="backupElapsedSecs"
          :estimated-remaining-secs="estimatedRemainingSecs"
          :archive-progress="archiveProgress"
          :hook-output="hookOutput"
          :dump="backupDumpText"
          :dependencies="scheduleDependencies.dependencies"
          :dependency-waits="dependencyWaits"
          :can-check-dependencies="isAdmin"
          :checking-dependency-id="checkingDependencyId"
          @retry="runNow($event)"
          @open-logs="openActivityLog"
          @open-report-detail="openReportDetail"
          @check-dependency="checkDependency"
        />

        <ScheduleBackupsTab
          v-else-if="activeTab === 'backups'"
          ref="backupsTab"
          v-model:selected="selectedBackupReport"
          :schedule-id="props.id"
          :reports="reports"
          :total="reportsPager.total.value"
          :loading="reportsLoading"
          :loading-more="reportsPager.loadingMore.value"
          :error="reportsError"
          :agents="agentMap"
          :repo-id="primaryRepoId"
          :repo-name="repoName ?? ''"
          :repo-options="repoOptions"
          :is-admin="isAdmin"
          :reload="loadReports"
          @load-more="loadMoreReports"
        />

        <ScheduleSourcesTab
          v-else-if="activeTab === 'sources'"
          v-model:section="sourcesSection"
          v-model:form="form"
          v-model:overrides="agentOverrides"
          v-model:use-per-host-paths="usePerHostPaths"
          v-model:per-host-sources="perHostSources"
          :agent-ids="selectedAgentIds"
          :agent-label="agentLabel"
          :agents="agents"
          :commit="commitFromSection"
        />

        <ScheduleSettingsTab
          v-else-if="activeTab === 'settings'"
          v-model:section="settingsSection"
          v-model:form="form"
          v-model:selected-agent-ids="selectedAgentIds"
          v-model:repo-targets="repoTargets"
          v-model:on-failure="onFailure"
          :is-backup="isBackup"
          :agents="agents"
          :repos="repos"
          :agent-label="agentLabel"
          :can-see-wake-details="canViewWakeSecrets"
          :saving="saving"
          :catch-up-sources="catchUpSources"
          :schedule-id="schedule.id"
          @dependencies-saved="loadDependencies()"
        />
      </div>

      <!--
        Save bar, for the one form Sources and Settings both edit. Power &
        dependencies keeps it for its schedule-wide wake setting; the
        per-machine choices and the dependencies below it save on their own
        Edit.
      -->
      <div
        v-if="activeTab === 'sources' || activeTab === 'settings'"
        class="save-bar"
      >
        <div
          v-if="saveError"
          class="error-inline"
        >
          {{ saveError }}
        </div>
        <span
          v-if="saveSuccess"
          class="save-success"
          >Saved</span
        >
        <button
          class="btn btn-primary"
          :disabled="saving"
          @click="save"
        >
          {{ saving ? 'Saving...' : 'Save changes' }}
        </button>
      </div>
    </template>

    <!-- Delete Confirmation Dialog -->
    <BaseModal
      :open="showDeleteDialog"
      title="Delete schedule"
      @close="showDeleteDialog = false"
    >
      <p>
        Are you sure you want to delete this
        <strong>{{ schedule ? scheduleTypeLabel(schedule.schedule_type) : '' }}</strong>
        schedule? All associated backup reports will also be removed.
      </p>
      <p>This action cannot be undone.</p>

      <template #footer>
        <button
          class="btn btn-ghost"
          @click="showDeleteDialog = false"
        >
          Cancel
        </button>
        <button
          class="btn btn-danger"
          :disabled="deleteLoading"
          @click="confirmDeleteSchedule"
        >
          {{ deleteLoading ? 'Deleting...' : 'Delete schedule' }}
        </button>
      </template>
    </BaseModal>

    <!-- Clean up failed backups -->
    <BaseModal
      :open="showCleanFailedDialog"
      title="Clean up failed backups"
      @close="showCleanFailedDialog = false"
    >
      <p>
        Permanently delete <strong>{{ failedReportCount }}</strong>
        {{ failedReportCount === 1 ? 'failed backup report' : 'failed backup reports' }} for this
        schedule? Only failed runs that produced no archive are removed — nothing on disk is
        touched. This action cannot be undone.
      </p>

      <template #footer>
        <button
          class="btn btn-ghost"
          @click="showCleanFailedDialog = false"
        >
          Cancel
        </button>
        <button
          class="btn btn-danger"
          :disabled="cleaningFailedReports"
          @click="confirmCleanFailedReports"
        >
          {{ cleaningFailedReports ? 'Deleting...' : 'Delete failed reports' }}
        </button>
      </template>
    </BaseModal>
  </div>
</template>

<style scoped>
.schedule-detail {
  color: var(--text-primary);
  max-width: 1100px;
}

.save-bar {
  display: flex;
  align-items: center;
  justify-content: flex-end;
  gap: var(--space-5);
  margin-top: var(--space-8);
  padding-top: var(--space-6);
  border-top: 1px solid var(--border);
}

.error-inline {
  font-size: var(--fs-sm);
  color: var(--danger);
}
.schedule-dump-mismatch {
  margin-bottom: var(--space-6);
}
</style>
