<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { runLogLink } from '../utils/activityLink'
import { ref, computed, onMounted, watch } from 'vue'
import { useRouter, RouterLink } from 'vue-router'
import {
  getActivityByRange,
  getActivityDurationSamples,
  getDashboardOverview,
  getDashboardSummary,
  type ActivityEntry,
  type DashboardSummary,
} from '../api/stats'
import { listRepos } from '../api/repos'
import { getScheduleHealth } from '../api/schedules'
import { useWebSocket } from '../composables/useWebSocket'
import { cachedHookOutput } from '../composables/useHookOutputCache'
import { useElapsedClock } from '../composables/useElapsedTimer'
import { formatBytes, formatDuration, relativeTime } from '../utils/format'
import { logger } from '../utils/logger'
import { normalizeBackupStatus } from '../utils/backupStatus'
import { parseArchiveProgress } from '../utils/archiveProgress'
import { describeDump, runningDump, type RunningDump } from '../utils/databaseDump'
import { newestHookLine, parseHookOutput } from '../utils/hookOutput'
import BaseSkeleton from '../components/BaseSkeleton.vue'
import TrendsChart from '../components/TrendsChart.vue'
import BackupCalendar from '../components/BackupCalendar.vue'
import RecentActivityWidget from '../components/RecentActivityWidget.vue'
import BackupStatsWidget from '../components/BackupStatsWidget.vue'
import StorageTrendWidget from '../components/StorageTrendWidget.vue'
import NeedsAttention from '../components/NeedsAttention.vue'
import ProtectionScores from '../components/ProtectionScores.vue'
import ProtectionCoverage from '../components/ProtectionCoverage.vue'
import UpcomingWork from '../components/UpcomingWork.vue'
import SchedulePauseBanner from '../components/SchedulePauseBanner.vue'
import RepositoryCapacity from '../components/RepositoryCapacity.vue'
import type { DashboardOperation, DashboardOverview } from '../types/dashboard'
import type { Repo } from '../types/repo'
import { type SegmentedOption } from '../components/BaseSegmented.vue'
import ChartRangeControls from '../components/ChartRangeControls.vue'
import { ChevronRight } from '@lucide/vue'

const rangeOptions: SegmentedOption<number>[] = [
  { value: 7, label: '7d' },
  { value: 14, label: '14d' },
  { value: 30, label: '30d' },
  { value: 90, label: '90d' },
]

interface StorageRepoEntry {
  name: string
  compressed_size: number
  deduplicated_size: number
  percentage: number
}

interface HealthEntry {
  repo_id: number
  hostname: string
  target_name: string
  last_status: string | null
  last_backup_at: string | null
  is_overdue: boolean
  cron_expression: string | null
  schedule_enabled: boolean | null
}

const summary = ref<DashboardSummary | null>(null)
const overview = ref<DashboardOverview | null>(null)
const health = ref<HealthEntry[]>([])
const repoOptions = ref<Repo[]>([])
const loading = ref(true)

const router = useRouter()

interface ArchiveProgressData {
  nfiles: number
  originalSize: number
  currentPath: string
}

interface ActiveBackup {
  /** Identifies the agent: its hostname is unique only per domain. */
  agent_id: number
  hostname: string
  target_name: string
  started_at: number
  repo_id: number | null
  schedule_id: number | null
  schedule_name: string | null
  progress: ArchiveProgressData | null
  /**
   * The newest line a pre- or post-backup script printed, while that is the
   * latest news from this run: borg's next progress report replaces it.
   */
  script_line: string | null
  /** The database dump that runs right now; borg reports nothing meanwhile. */
  dump: RunningDump | null
}

const activeBackups = ref<ActiveBackup[]>([])
const hasActiveBackups = computed(() => activeBackups.value.length > 0)
const { now } = useElapsedClock(hasActiveBackups)

function elapsedSecsFor(backup: ActiveBackup): number {
  return Math.max(0, Math.floor((now.value - backup.started_at) / 1000))
}

// Fetched in one batch of the most recent runs of any status (not just
// success/warning) so an interleaved failure can't starve the average of
// data points: the last 5 *matching* runs are taken from this wider window,
// per docs/dashboard.md's "last five successful or warned runs".
const AVG_DURATION_SAMPLE_WINDOW = 20
const AVG_DURATION_SAMPLE_COUNT = 5

const avgDurationSecs = ref<Map<string, number>>(new Map())
// Tracks in-flight requests only, so a page reload or reconnect can retry a
// pair whose fetch previously failed or came back with too little history -
// entries are removed as soon as the request settles, successful or not.
const avgDurationInFlight = new Set<string>()

function avgDurationKey(scheduleId: number, repoId: number): string {
  return `${scheduleId}:${repoId}`
}

async function fetchAvgDuration(scheduleId: number, repoId: number): Promise<void> {
  const key = avgDurationKey(scheduleId, repoId)
  if (avgDurationSecs.value.has(key) || avgDurationInFlight.has(key)) return
  avgDurationInFlight.add(key)
  try {
    const data = await getActivityDurationSamples({
      schedule_id: scheduleId,
      repo_id: repoId,
      limit: AVG_DURATION_SAMPLE_WINDOW,
    })
    const completed = data
      .filter((entry) => {
        const status = normalizeBackupStatus(entry.status)
        return status === 'success' || status === 'warning'
      })
      .slice(0, AVG_DURATION_SAMPLE_COUNT)
    if (completed.length === 0) return
    const avg = completed.reduce((sum, entry) => sum + entry.duration_secs, 0) / completed.length
    avgDurationSecs.value = new Map(avgDurationSecs.value).set(key, avg)
  } catch (e: unknown) {
    logger.error('fetchAvgDuration failed', e)
  } finally {
    avgDurationInFlight.delete(key)
  }
}

// The average duration of this backup's schedule and repository, or null until
// one is known - a backup from a live event carries neither id until the next
// refetch fills them in. An average of zero says nothing about how long this
// run will take, so it counts as no estimate for the bar and the ETA alike.
function avgDurationFor(backup: ActiveBackup): number | null {
  if (backup.schedule_id === null || backup.repo_id === null) return null
  const avg = avgDurationSecs.value.get(avgDurationKey(backup.schedule_id, backup.repo_id))
  return avg !== undefined && avg > 0 ? avg : null
}

// Share of the average run already elapsed, for the bar. Capped below 100 so a
// run that overshoots its average still reads as in flight rather than done.
const MAX_ESTIMATED_PERCENT = 99

function estimatedFractionFor(backup: ActiveBackup): number | null {
  const avg = avgDurationFor(backup)
  if (avg === null) return null
  const percent = Math.round((elapsedSecsFor(backup) / avg) * 100)
  return Math.min(MAX_ESTIMATED_PERCENT, Math.max(0, percent))
}

// Rows keep the order they started in, so a refetch that returns the running
// operations in a different order cannot shuffle the panel under the reader.
const sortedActiveBackups = computed(() =>
  [...activeBackups.value].sort(
    (a, b) =>
      a.started_at - b.started_at ||
      a.hostname.localeCompare(b.hostname) ||
      a.target_name.localeCompare(b.target_name),
  ),
)

// What a row is called: its schedule, or the repository for a run that has none.
function displayNameFor(backup: ActiveBackup): string {
  return backup.schedule_name ?? backup.target_name
}

// What the row says instead of borg's progress, if anything. A running dump goes
// first: the script line may be left from a pre-backup command that is done.
function activityFor(backup: ActiveBackup): { label: string; text: string } | null {
  if (backup.dump !== null) {
    return { label: 'Dumping', text: describeDump(backup.dump, now.value) }
  }
  if (backup.script_line !== null) return { label: 'Script output', text: backup.script_line }
  return null
}

// The file name is the part worth keeping when a path does not fit, so the
// directory ellipsizes and the file name stays whole.
function splitPath(path: string): { dir: string; file: string } {
  const cut = path.lastIndexOf('/') + 1
  return { dir: path.slice(0, cut), file: path.slice(cut) }
}

function estimatedRemainingFor(backup: ActiveBackup): number | null {
  const avg = avgDurationFor(backup)
  if (avg === null) return null
  const remaining = Math.round(avg - elapsedSecsFor(backup))
  return Math.max(0, remaining)
}

const successDaysFilter = ref<number>(30)
const successRepoFilter = ref<number | undefined>(undefined)

const storageBreakdown = ref<StorageRepoEntry[]>([])
const hiddenSegments = ref<Set<string>>(new Set())
const DONUT_COLORS = [
  'oklch(0.62 0.19 255)',
  'oklch(0.72 0.17 162)',
  'oklch(0.75 0.16 75)',
  'oklch(0.63 0.22 25)',
  'oklch(0.59 0.19 293)',
  'oklch(0.72 0.13 200)',
]

const successActivity = ref<ActivityEntry[]>([])

// What the running scripts printed before this page or row was there to hear it.
function cachedScriptLine(operation: DashboardOperation): string | null {
  return newestHookLine(
    cachedHookOutput((o) => o.agentId === operation.agent_id && o.repoId === operation.repo_id),
  )
}

// A row added by a live event has no repository id yet, so it misses the lines
// printed until the refetch. Once borg reported progress, those lines are old.
function knownScriptLine(backup: ActiveBackup, operation: DashboardOperation): string | null {
  if (backup.script_line !== null || backup.progress !== null) return backup.script_line
  return cachedScriptLine(operation)
}

function mergeActiveBackups(operations: DashboardOperation[]): void {
  const existingByKey = new Map(
    activeBackups.value.map((backup) => [`${backup.agent_id}::${backup.target_name}`, backup]),
  )
  activeBackups.value = operations.map((operation) => {
    const key = `${operation.agent_id}::${operation.repo_name}`
    const existing = existingByKey.get(key)
    void fetchAvgDuration(operation.schedule_id, operation.repo_id)
    return {
      agent_id: operation.agent_id,
      hostname: operation.hostname,
      target_name: operation.repo_name,
      started_at: existing?.started_at ?? Date.parse(operation.started_at),
      repo_id: operation.repo_id,
      schedule_id: operation.schedule_id,
      schedule_name: operation.schedule_name,
      progress: existing?.progress ?? null,
      script_line: existing ? knownScriptLine(existing, operation) : cachedScriptLine(operation),
      dump: existing?.dump ?? null,
    }
  })
}

async function fetchSuccessActivity(): Promise<void> {
  successActivity.value = await getActivityByRange({
    days: successDaysFilter.value,
    repo_id: successRepoFilter.value,
  })
}

async function fetchAll(): Promise<void> {
  try {
    const [s, h, o, r] = await Promise.all([
      getDashboardSummary(),
      getScheduleHealth(),
      getDashboardOverview(),
      listRepos(),
    ])
    summary.value = s
    health.value = h
    overview.value = o
    mergeActiveBackups(o.running_operations)
    repoOptions.value = r
    storageBreakdown.value = s.storage_by_repo
    await fetchSuccessActivity()
  } finally {
    loading.value = false
  }
}

function toggleSegment(name: string): void {
  const next = new Set(hiddenSegments.value)
  if (next.has(name)) {
    next.delete(name)
  } else {
    next.add(name)
  }
  hiddenSegments.value = next
}

const { onMessage, status: wsStatus } = useWebSocket()

onMessage('BackupCompleted', (payload) => {
  dropActiveBackup(payload.agent_id, payload.target_name)
  fetchAll().catch(logger.error)
})
// A backup that was cancelled, or lost with an agent that restarted, never
// completes; the DataChanged that follows refreshes the rest.
onMessage('BackupStopped', (payload) => {
  dropActiveBackup(payload.agent_id, payload.target_name)
})
function dropActiveBackup(agentId: number, targetName: string): void {
  activeBackups.value = activeBackups.value.filter(
    (b) => !(b.agent_id === agentId && b.target_name === targetName),
  )
}
onMessage('BackupStarted', (payload) => {
  const running = activeBackups.value.find(
    (b) => b.agent_id === payload.agent_id && b.target_name === payload.target_name,
  )
  if (running) {
    // A new run, or a reconnect, which replays a dump that is still running.
    running.dump = null
  } else {
    activeBackups.value.push({
      agent_id: payload.agent_id,
      hostname: payload.hostname,
      target_name: payload.target_name,
      started_at: Date.parse(payload.started_at),
      repo_id: null,
      schedule_id: null,
      schedule_name: null,
      progress: null,
      script_line: null,
      dump: null,
    })
  }
  fetchAll().catch(logger.error)
})
function activeBackupInto(agentId: number, repoId: number): ActiveBackup | undefined {
  return activeBackups.value.find((b) => b.agent_id === agentId && b.repo_id === repoId)
}
// Repeated every few seconds while a dump runs, so a row that was not there yet
// for one report gets the next.
onMessage('DatabaseDump', (payload) => {
  const backup = activeBackupInto(payload.agent_id, payload.repo_id)
  if (backup) backup.dump = runningDump(payload.dump, backup.dump)
})
onMessage('BackupLog', (payload) => {
  const backup = activeBackupInto(payload.agent_id, payload.repo_id)
  if (!backup) return
  const progress = parseArchiveProgress(payload.line)
  if (progress !== null) {
    backup.progress = {
      nfiles: progress.nfiles,
      originalSize: progress.original_size,
      currentPath: progress.path ?? '',
    }
    backup.script_line = null
    return
  }
  const hook = parseHookOutput(payload.line)
  if (hook !== null) backup.script_line = newestHookLine([hook]) ?? backup.script_line
})
onMessage('AgentConnected', () => {
  fetchAll().catch(logger.error)
})
onMessage('AgentDisconnected', () => {
  fetchAll().catch(logger.error)
})

watch(wsStatus, (newStatus, oldStatus) => {
  if (newStatus === 'connected' && oldStatus !== 'connected') {
    fetchAll().catch(logger.error)
  }
})

onMounted(() => {
  fetchAll().catch(logger.error)
})

watch([successDaysFilter, successRepoFilter], () => {
  fetchSuccessActivity().catch(logger.error)
})

const hasFindings = computed((): boolean => (overview.value?.findings?.length ?? 0) > 0)

const overdueCount = computed((): number => health.value.filter((h) => h.is_overdue).length)

const successTotal = computed((): number => successActivity.value.length)
const successCount = computed(
  (): number =>
    successActivity.value.filter((a) => normalizeBackupStatus(a.status) === 'success').length,
)
const warnedCount = computed(
  (): number =>
    successActivity.value.filter((a) => normalizeBackupStatus(a.status) === 'warning').length,
)
const failedCount = computed(
  (): number =>
    successActivity.value.filter((a) => normalizeBackupStatus(a.status) === 'failed').length,
)

const successRate = computed((): number => {
  if (successTotal.value === 0) return 0
  return Math.round((successCount.value / successTotal.value) * 100)
})

const successRingColor = computed((): string => {
  const rate = successRate.value
  if (rate >= 90) return 'var(--success)'
  if (rate >= 70) return 'var(--warning)'
  return 'var(--danger)'
})

const successRingDasharray = computed((): string => {
  const circumference = 2 * Math.PI * 54
  const filled = (successRate.value / 100) * circumference
  return `${filled} ${circumference - filled}`
})

const agentIndicatorColor = computed((): string => {
  if (!summary.value) return 'var(--text-muted)'
  return summary.value.online_agents === summary.value.total_agents
    ? 'var(--success)'
    : 'var(--warning)'
})

const storageDonuts = computed(
  (): Array<{
    name: string
    percentage: number
    size: number
    compressedSize: number
    color: string
    offset: number
  }> => {
    if (storageBreakdown.value.length === 0) return []
    const visible = storageBreakdown.value.filter((entry) => !hiddenSegments.value.has(entry.name))
    if (visible.length === 0) return []
    const totalPct = visible.reduce((sum, e) => sum + e.percentage, 0)
    const circumference = 2 * Math.PI * 54
    let cumulative = 0
    return visible.map((entry) => {
      const normalizedPct = totalPct > 0 ? (entry.percentage / totalPct) * 100 : 0
      const offset = cumulative
      cumulative += (normalizedPct / 100) * circumference
      const originalIndex = storageBreakdown.value.indexOf(entry)
      return {
        name: entry.name,
        percentage: normalizedPct,
        size: entry.deduplicated_size,
        compressedSize: entry.compressed_size,
        color: DONUT_COLORS[originalIndex % DONUT_COLORS.length],
        offset,
      }
    })
  },
)

const storageLegendItems = computed(
  (): Array<{
    name: string
    size: number
    compressedSize: number
    color: string
    hidden: boolean
  }> => {
    return storageBreakdown.value.map((entry, i) => ({
      name: entry.name,
      size: entry.deduplicated_size,
      compressedSize: entry.compressed_size,
      color: DONUT_COLORS[i % DONUT_COLORS.length],
      hidden: hiddenSegments.value.has(entry.name),
    }))
  },
)

function navigateToLastBackup(): void {
  if (!summary.value?.last_backup_repo_id) return
  const query: Record<string, string> = { tab: 'archives' }
  if (summary.value.last_backup_archive_name) {
    query.archive = summary.value.last_backup_archive_name
  }
  router.push({ path: `/repos/${summary.value.last_backup_repo_id}`, query })
}

function navigateToLastFailure(): void {
  if (!summary.value?.last_failure_at) return
  const query: Record<string, string> = { status: 'failed', category: 'backup' }
  if (summary.value.last_failure_schedule_id) {
    query.schedule_id = String(summary.value.last_failure_schedule_id)
  }
  router.push({ path: '/activity', query })
}

function navigateToLastWarning(): void {
  if (!summary.value?.last_warning_at) return
  const query: Record<string, string> = { status: 'warning', category: 'backup' }
  if (summary.value.last_warning_schedule_id) {
    query.schedule_id = String(summary.value.last_warning_schedule_id)
  }
  router.push({ path: '/activity', query })
}

function navigateToSchedule(scheduleId: number | null): void {
  if (scheduleId) {
    router.push(`/schedules/${scheduleId}`)
  }
}

async function fetchOverview(): Promise<void> {
  overview.value = await getDashboardOverview()
}
</script>

<template>
  <div class="dashboard">
    <SchedulePauseBanner />

    <template v-if="loading">
      <div class="dashboard-skeleton">
        <div class="dashboard-skeleton-tiles">
          <BaseSkeleton
            v-for="i in 6"
            :key="i"
            variant="card"
            height="5rem"
          />
        </div>
        <BaseSkeleton
          variant="card"
          height="16rem"
        />
        <BaseSkeleton
          variant="card"
          height="12rem"
        />
      </div>
    </template>

    <template v-else>
      <section class="tiles status-banner">
        <div
          class="tile tile--lg tile--link"
          @click="router.push({ name: 'agents', query: { status: 'offline' } })"
        >
          <span class="stat-label">Online agents</span>
          <span class="stat-value stat-value--xl">
            <span
              class="stat-dot"
              :style="{ background: agentIndicatorColor }"
            />
            {{ summary?.online_agents ?? 0 }}/{{ summary?.total_agents ?? 0 }}
          </span>
        </div>
        <div
          class="tile tile--lg tile--link"
          @click="router.push({ name: 'repos' })"
        >
          <span class="stat-label">Repositories</span>
          <span class="stat-value stat-value--xl">{{ summary?.total_repos ?? 0 }}</span>
        </div>
        <div
          class="tile tile--lg tile--link"
          @click="router.push({ name: 'schedules', query: { filter: 'overdue' } })"
        >
          <span class="stat-label">Overdue</span>
          <span
            class="stat-value stat-value--xl"
            :class="{ 'stat-danger': overdueCount > 0 }"
          >
            {{ overdueCount }}
          </span>
        </div>
        <div
          class="tile tile--lg"
          :class="{ 'tile--link': summary?.last_backup_repo_id }"
          @click="navigateToLastBackup"
        >
          <span class="stat-label">Last backup</span>
          <span class="stat-value stat-value--lg">
            {{ summary?.last_backup_at ? relativeTime(summary.last_backup_at) : '\u2014' }}
          </span>
        </div>
        <div
          class="tile tile--lg"
          :class="{ 'tile--link': summary?.next_backup_schedule_id }"
          @click="
            summary?.next_backup_schedule_id && navigateToSchedule(summary.next_backup_schedule_id)
          "
        >
          <span class="stat-label">Next backup</span>
          <span class="stat-value stat-value--lg">
            {{ summary?.next_backup_at ? relativeTime(summary.next_backup_at) : '\u2014' }}
          </span>
          <!-- A running backup used to replace the time with "Active", which
               answered a different question; it is a line of its own now. -->
          <span
            v-if="activeBackups.length > 0"
            class="stat-sub"
            >{{ activeBackups.length }} running now</span
          >
        </div>
        <div class="tile tile--lg">
          <span class="stat-label">Total storage</span>
          <span class="stat-value stat-value--lg">
            {{ formatBytes(summary?.total_storage_bytes ?? 0) }}
          </span>
        </div>
        <div
          class="tile tile--lg"
          :class="{ 'tile--link': summary?.last_failure_at }"
          @click="navigateToLastFailure"
        >
          <span class="stat-label">Last failure</span>
          <span
            class="stat-value stat-value--lg"
            :class="{ 'stat-danger': summary?.last_failure_at }"
          >
            {{ summary?.last_failure_at ? relativeTime(summary.last_failure_at) : '\u2014' }}
          </span>
        </div>
        <div
          class="tile tile--lg"
          :class="{ 'tile--link': summary?.last_warning_at }"
          @click="navigateToLastWarning"
        >
          <span class="stat-label">Last warning</span>
          <span
            class="stat-value stat-value--lg"
            :class="{ 'stat-warning': summary?.last_warning_at }"
          >
            {{ summary?.last_warning_at ? relativeTime(summary.last_warning_at) : '\u2014' }}
          </span>
        </div>
      </section>

      <!-- In-Progress Backups -->
      <section
        v-if="activeBackups.length > 0"
        class="panel active-backups-panel"
      >
        <h2 class="panel-title">Backups in progress</h2>
        <ul class="active-backups-list">
          <li
            v-for="backup in sortedActiveBackups"
            :key="`${backup.agent_id}-${backup.target_name}`"
            class="active-backup-item"
          >
            <span class="pulse-dot pulse-dot--accent active-backup-dot" />
            <div class="active-backup-identity">
              <!-- Only a schedule name heads the row: a run not yet matched to
                   its schedule would otherwise repeat the repository name the
                   route beside it already shows. -->
              <span
                v-if="backup.schedule_name"
                class="active-backup-schedule"
                :title="backup.schedule_name"
                >{{ backup.schedule_name }}</span
              >
              <span class="active-backup-route">
                <RouterLink
                  :to="{ name: 'agent-detail', params: { hostname: backup.hostname } }"
                  class="active-backup-link"
                >
                  {{ backup.hostname }}
                </RouterLink>
                <ChevronRight
                  class="active-backup-sep"
                  :size="14"
                />
                <RouterLink
                  v-if="backup.repo_id !== null"
                  :to="{ name: 'repo-detail', params: { id: String(backup.repo_id) } }"
                  class="active-backup-link"
                >
                  {{ backup.target_name }}
                </RouterLink>
                <span
                  v-else
                  class="active-backup-target"
                  >{{ backup.target_name }}</span
                >
              </span>
            </div>
            <div class="active-backup-times">
              <span class="active-backup-time">
                Running for {{ formatDuration(elapsedSecsFor(backup)) }}
              </span>
              <span
                v-if="estimatedRemainingFor(backup) !== null"
                class="active-backup-time active-backup-time--eta"
              >
                ~{{ formatDuration(estimatedRemainingFor(backup)!) }} left
              </span>
            </div>
            <div
              class="progress-track active-backup-track"
              role="progressbar"
              :aria-label="`Backup ${displayNameFor(backup)} on ${backup.hostname}`"
              :aria-valuenow="estimatedFractionFor(backup) ?? undefined"
              aria-valuemin="0"
              aria-valuemax="100"
            >
              <div
                v-if="estimatedFractionFor(backup) !== null"
                class="progress-bar"
                :style="{ width: `${estimatedFractionFor(backup)}%` }"
              />
              <div
                v-else
                class="progress-bar progress-bar--indeterminate"
              />
            </div>
            <div
              v-if="activityFor(backup) !== null"
              class="active-backup-progress"
            >
              <span class="active-backup-progress-stat">{{ activityFor(backup)!.label }}</span>
              <span
                class="active-backup-progress-script"
                :title="activityFor(backup)!.text"
                >{{ activityFor(backup)!.text }}</span
              >
            </div>
            <div
              v-else-if="backup.progress"
              class="active-backup-progress"
            >
              <span class="active-backup-progress-stat active-backup-progress-stat--files">
                {{ backup.progress.nfiles.toLocaleString() }} files
              </span>
              <span class="active-backup-progress-stat active-backup-progress-stat--size">
                {{ formatBytes(backup.progress.originalSize) }}
              </span>
              <span
                v-if="backup.progress.currentPath"
                class="active-backup-progress-path"
                :title="backup.progress.currentPath"
                ><span class="active-backup-progress-dir">{{
                  splitPath(backup.progress.currentPath).dir
                }}</span
                ><span class="active-backup-progress-file">{{
                  splitPath(backup.progress.currentPath).file
                }}</span></span
              >
            </div>
            <div
              v-else
              class="active-backup-progress-pending"
            >
              Waiting for the first progress report
            </div>
          </li>
        </ul>
      </section>

      <div class="summary-row">
        <BackupStatsWidget :repos="repoOptions" />
        <ProtectionCoverage
          :protection="
            overview?.protection ?? {
              protected_hosts: 0,
              eligible_hosts: 0,
              protected_agent_links: [],
              unassigned_agents: [],
              never_succeeded_targets: 0,
              never_succeeded_agents: [],
              disabled_only_agents: [],
            }
          "
        />
      </div>

      <div class="dashboard-columns">
        <div class="dashboard-column">
          <NeedsAttention
            v-if="hasFindings"
            :findings="overview?.findings ?? []"
            @dismissed="fetchOverview().catch(logger.error)"
          />
          <ProtectionScores />
          <BackupCalendar :repos="repoOptions" />
        </div>
        <!-- Capacity sits under Recent activity so the two columns end at
             about the same height instead of leaving a hole on the right. -->
        <div class="dashboard-column">
          <UpcomingWork
            :operations="overview?.running_operations ?? []"
            :schedules="overview?.upcoming_schedules ?? []"
          />
          <RecentActivityWidget />
          <RepositoryCapacity :repositories="overview?.repository_capacity ?? []" />
        </div>
      </div>

      <div class="rings-row">
        <!-- Success rate ring -->
        <section class="panel">
          <div class="panel-header">
            <h2 class="panel-title">Success rate</h2>
            <ChartRangeControls
              v-model:repo-id="successRepoFilter"
              v-model:days="successDaysFilter"
              :repos="repoOptions"
              :options="rangeOptions"
              label="Success rate range"
            />
          </div>
          <p class="chart-desc">
            Proportion of scheduled backup runs that completed without errors over the selected
            window.
          </p>
          <div class="ring-container">
            <svg
              viewBox="0 0 128 128"
              class="ring-svg"
            >
              <circle
                cx="64"
                cy="64"
                r="54"
                fill="none"
                stroke="var(--border)"
                stroke-width="10"
              />
              <circle
                cx="64"
                cy="64"
                r="54"
                fill="none"
                :stroke="successRingColor"
                stroke-width="10"
                stroke-linecap="round"
                :stroke-dasharray="successRingDasharray"
                stroke-dashoffset="0"
                transform="rotate(-90 64 64)"
                class="ring-progress"
              />
            </svg>
            <div class="ring-center">
              <span class="ring-pct">{{ successRate }}%</span>
              <span class="ring-sub"> {{ successCount }}/{{ successTotal }} OK </span>
            </div>
          </div>
          <div class="chart-legend">
            <span
              class="chart-legend-item chart-legend-item--link legend-pass"
              @click="router.push({ name: 'schedules', query: { filter: 'success' } })"
            >
              <span class="chart-legend-swatch chart-legend-swatch--dot" />
              Passed: {{ successCount }}
            </span>
            <span
              class="chart-legend-item chart-legend-item--link legend-warn"
              @click="router.push(runLogLink({ status: 'warning' }))"
            >
              <span class="chart-legend-swatch chart-legend-swatch--dot" />
              Warned: {{ warnedCount }}
            </span>
            <span
              class="chart-legend-item chart-legend-item--link legend-fail"
              @click="router.push(runLogLink({ status: 'failed' }))"
            >
              <span class="chart-legend-swatch chart-legend-swatch--dot" />
              Failed: {{ failedCount }}
            </span>
          </div>
        </section>

        <!-- Section 3: Storage Donut -->
        <section class="panel">
          <div class="panel-header">
            <h2 class="panel-title">Storage breakdown</h2>
          </div>
          <p class="chart-desc">
            Current on-disk usage per repository — deduplicated (unique chunks across all archives).
          </p>
          <div class="ring-container">
            <svg
              viewBox="0 0 128 128"
              class="ring-svg"
            >
              <circle
                cx="64"
                cy="64"
                r="54"
                fill="none"
                stroke="var(--border)"
                stroke-width="10"
              />
              <circle
                v-for="seg in storageDonuts"
                :key="seg.name"
                cx="64"
                cy="64"
                r="54"
                fill="none"
                :stroke="seg.color"
                stroke-width="10"
                :stroke-dasharray="`${(seg.percentage / 100) * 2 * Math.PI * 54} ${2 * Math.PI * 54}`"
                :stroke-dashoffset="`${-seg.offset}`"
                transform="rotate(-90 64 64)"
              />
            </svg>
            <div class="ring-center">
              <span class="ring-pct ring-pct-sm">
                {{ formatBytes(summary?.total_storage_bytes ?? 0) }}
              </span>
              <span class="ring-sub">{{ storageDonuts.length }} repos</span>
            </div>
          </div>
          <div class="chart-legend chart-legend--stack">
            <div
              v-for="seg in storageLegendItems"
              :key="seg.name"
              class="chart-legend-item chart-legend-item--toggle"
              :class="{ 'chart-legend-item--off': seg.hidden }"
              @click="toggleSegment(seg.name)"
            >
              <span
                class="chart-legend-swatch"
                :style="{ background: seg.hidden ? 'var(--border)' : seg.color }"
              />
              <span class="chart-legend-name">{{ seg.name }}</span>
              <span class="chart-legend-detail"
                >{{ formatBytes(seg.compressedSize) }} compressed &middot;
                {{ formatBytes(seg.size) }} dedup</span
              >
            </div>
          </div>
        </section>
      </div>

      <div class="trends-row">
        <StorageTrendWidget :repos="repoOptions" />
        <TrendsChart :repos="repoOptions" />
      </div>
    </template>
  </div>
</template>

<style scoped>
.dashboard {
  display: flex;
  flex-direction: column;
  gap: var(--space-8);
  max-width: 1100px;
  margin: 0 auto;
}

/* The loading placeholder mirrors the loaded layout: one column of cards
   over a row of tiles. */
.dashboard-skeleton {
  display: flex;
  flex-direction: column;
  gap: var(--space-8);
}

.dashboard-skeleton-tiles {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(140px, 1fr));
  gap: var(--space-6);
}

/* Two counter panels of comparable height. The calendar is deliberately not
   one of them: at a third of the page its seven day columns cannot fit, and
   the overflow was clipping Saturday off the month entirely. */
.summary-row {
  display: grid;
  grid-template-columns: 1fr 1fr;
  gap: var(--space-8);
  align-items: stretch;
  min-width: 0;
}

@media (max-width: 768px) {
  .summary-row {
    grid-template-columns: 1fr;
  }
}

/* Each half is an independent stack rather than a grid cell, because these
   panels size to their content: a short one is followed by the next panel in
   its own column instead of leaving a hole beside a tall neighbour. */
.dashboard-columns {
  display: grid;
  grid-template-columns: 1fr 1fr;
  gap: var(--space-8);
  align-items: start;
}

.dashboard-column {
  display: flex;
  flex-direction: column;
  gap: var(--space-8);
  min-width: 0;
}

/* Section 1: Status Banner */
.status-banner {
  grid-template-columns: repeat(4, 1fr);
}

@media (max-width: 640px) {
  .status-banner {
    grid-template-columns: repeat(2, 1fr);
  }
  .panel-header {
    flex-direction: column;
    align-items: flex-start;
  }
}

.stat-danger {
  color: var(--danger);
}

.stat-warning {
  color: var(--warning);
}

.stat-dot {
  width: 10px;
  height: 10px;
  border-radius: 50%;
  flex-shrink: 0;
}

.rings-row {
  display: grid;
  grid-template-columns: 1fr 1fr;
  gap: var(--space-8);
}

/* Panel */

.panel-header .panel-title {
  margin: 0;
  white-space: nowrap;
}

/* Ring / Donut shared */
.ring-container {
  position: relative;
  width: 160px;
  height: 160px;
  margin: 0 auto var(--space-6);
}

.ring-svg {
  width: 100%;
  height: 100%;
}

.ring-progress {
  transition: stroke-dasharray var(--duration-value) ease;
}

.ring-center {
  position: absolute;
  inset: 0;
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
}

.ring-pct {
  font-size: var(--fs-2xl);
  font-weight: 700;
  color: var(--text-primary);
}

.ring-pct-sm {
  font-size: var(--fs-lg);
}

.ring-sub {
  font-size: var(--fs-2xs);
  color: var(--text-muted);
}

/* Success ring legend */

.legend-pass .chart-legend-swatch {
  background: var(--success);
}

.legend-warn .chart-legend-swatch {
  background: var(--warning);
}

.legend-fail .chart-legend-swatch {
  background: var(--danger);
}

/* Storage legend */

/* Health Cards */

/* Trends Row */
.trends-row {
  display: grid;
  grid-template-columns: minmax(0, 1fr) minmax(0, 1fr);
  gap: var(--space-8);
  align-items: start;
}

@media (max-width: 1024px) {
  /* Below this the calendar column is narrower than a seven-day month grid,
     so the two stacks fold into one full-width column. */
  .dashboard-columns {
    grid-template-columns: 1fr;
  }

  .rings-row {
    grid-template-columns: 1fr;
  }

  .trends-row {
    grid-template-columns: 1fr;
  }
}

/* Active Backups
   Every row has the same fixed shape - identity and timers, a bar, one line
   of stats - so a streaming path or a ticking timer never changes its height
   or pushes its neighbours sideways. */
.active-backups-panel {
  background: var(--bg-card);
  border: 1px solid var(--border);
  border-radius: var(--radius);
  padding: var(--space-7);
}

.active-backups-list {
  list-style: none;
  margin: 0;
  padding: 0;
}

.active-backup-item {
  display: grid;
  grid-template-columns: auto minmax(0, 1fr) auto;
  column-gap: var(--space-5);
  row-gap: var(--space-3);
  align-items: center;
  padding: var(--space-5) 0;
}

.active-backup-item + .active-backup-item {
  border-top: 1px solid var(--border);
}

.active-backup-item:last-child {
  padding-bottom: 0;
}

.active-backup-dot {
  grid-row: 1;
  grid-column: 1;
}

.active-backup-identity {
  display: flex;
  align-items: baseline;
  gap: var(--space-4);
  min-width: 0;
}

.active-backup-schedule {
  flex-shrink: 0;
  max-width: 50%;
  font-weight: 600;
  color: var(--text-primary);
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}

.active-backup-route {
  display: inline-flex;
  align-items: center;
  gap: var(--space-2);
  min-width: 0;
  font-size: var(--fs-sm);
  white-space: nowrap;
  overflow: hidden;
}

.active-backup-link {
  color: var(--accent);
  text-decoration: none;
  overflow: hidden;
  text-overflow: ellipsis;
}

.active-backup-link:hover {
  text-decoration: underline;
}

.active-backup-sep {
  flex-shrink: 0;
  color: var(--text-muted);
}

.active-backup-target {
  color: var(--text-secondary);
  font-family: var(--mono);
  overflow: hidden;
  text-overflow: ellipsis;
}

.active-backup-times {
  display: flex;
  gap: var(--space-4);
  justify-content: flex-end;
  color: var(--text-muted);
  font-size: var(--fs-xs);
  white-space: nowrap;
}

/* Each timer ticks every second; same-width digits keep it from shuffling
   its neighbour sideways as it does. */
.active-backup-time {
  font-variant-numeric: tabular-nums;
}

.active-backup-time--eta {
  color: var(--text-secondary);
}

.active-backup-time--eta::before {
  content: '\00B7';
  margin-right: var(--space-4);
  color: var(--text-muted);
}

.active-backup-track,
.active-backup-progress,
.active-backup-progress-pending {
  grid-column: 2 / -1;
}

.active-backup-track {
  height: 4px;
}

/* One line, always present: stats in fixed-width slots so a growing count
   does not slide the path, and the path ellipsized rather than wrapped. */
.active-backup-progress {
  display: flex;
  align-items: baseline;
  gap: var(--space-5);
  min-width: 0;
  color: var(--text-muted);
  font-size: var(--fs-xs);
  white-space: nowrap;
}

/* The same single line before the first report, ellipsized rather than
   pushing a narrow row wider. */
.active-backup-progress-pending {
  min-width: 0;
  overflow: hidden;
  color: var(--text-muted);
  font-size: var(--fs-xs);
  white-space: nowrap;
  text-overflow: ellipsis;
}

.active-backup-progress-stat {
  flex-shrink: 0;
  font-variant-numeric: tabular-nums;
}

.active-backup-progress-stat--files {
  min-width: 14ch;
}

.active-backup-progress-stat--size {
  min-width: 8ch;
}

.active-backup-progress-script {
  min-width: 0;
  overflow: hidden;
  color: var(--text-secondary);
  font-family: var(--mono);
  text-overflow: ellipsis;
}

.active-backup-progress-path {
  display: flex;
  min-width: 0;
  flex: 1;
  font-family: var(--mono);
}

.active-backup-progress-dir {
  overflow: hidden;
  text-overflow: ellipsis;
  min-width: 2ch;
}

.active-backup-progress-file {
  flex-shrink: 0;
  max-width: 70%;
  overflow: hidden;
  text-overflow: ellipsis;
  color: var(--text-secondary);
}

@media (max-width: 640px) {
  .active-backup-identity {
    flex-direction: column;
    align-items: flex-start;
    gap: 0;
  }

  .active-backup-schedule,
  .active-backup-route {
    max-width: 100%;
  }

  .active-backup-times {
    grid-column: 2 / -1;
    justify-content: flex-start;
  }

  .active-backup-progress-stat--files,
  .active-backup-progress-stat--size {
    min-width: 0;
  }
}
</style>
