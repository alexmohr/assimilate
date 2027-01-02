<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { runLogLink } from '../utils/activityLink'
import { legacyDetailLink } from '../utils/legacyDetailLink'
import { ref, computed, onMounted, onUnmounted, watch } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import {
  listAgents,
  updateAgent,
  regenerateAgentToken,
  restartAgent as restartAgentApi,
  listAgentRepos,
  listAgentReports,
  createAgentHostnamePattern,
  cancelAgentBackup,
  deleteFailedReports,
  countFailedReports,
} from '../api/agents'
import { listSchedules, getScheduleHealth } from '../api/schedules'
import { getSystemVersion } from '../api/system'
import { getEffectivePermissions } from '../api/users'
import { useAuthStore } from '../stores/auth'
import { useEscapeKey } from '../composables/useEscapeKey'
import { useAgentUpgradeRollout } from '../composables/useAgentUpgradeRollout'
import { useWebSocket } from '../composables/useWebSocket'
import { useClipboard } from '../composables/useClipboard'
import { useElapsedClock } from '../composables/useElapsedTimer'
import { extractError } from '../utils/error'
import { useAsyncAction, type IsCurrent } from '../composables/useAsyncAction'
import { useToast } from '../composables/useToast'
import { logger } from '../utils/logger'
import BaseSpinner from '../components/BaseSpinner.vue'
import MergeAgentDialog from '../components/MergeAgentDialog.vue'
import AgentDeployDialog from '../components/AgentDeployDialog.vue'
import UpgradeAgentsDialog from '../components/UpgradeAgentsDialog.vue'
import SshKeyDeployPanel from '../components/SshKeyDeployPanel.vue'
import type { AgentRow } from '../types/agent'
import type { RoleResponse } from '../types/generated'
import type { ReportRow } from '../types/report'
import type { ScheduleRow } from '../types/schedule'
import { normalizeBackupStatus } from '../utils/backupStatus'
import { agentPowerPhase, type AgentPowerPhase } from '../utils/badge'
import { parseArchiveProgress } from '../utils/archiveProgress'
import { cachedHookOutput } from '../composables/useHookOutputCache'
import { describeDump, runningDump, type RunningDump } from '../utils/databaseDump'
import { appendHookOutput, parseHookOutput, type HookOutputEntry } from '../utils/hookOutput'
import type { ScheduleHealthEntry } from '../utils/scheduleHealth'
import { isSettingsSection, type SettingsSection } from '../utils/agentSettings'
import { isSourcesSection, type SourcesSection } from '../utils/agentSources'
import { domainParams } from '../utils/agent'
import { upgradePlan } from '../utils/agentUpgrade'
import { refusesSshInstall } from '../utils/hostPolicy'
import type { Repo } from '../types/repo'
import BaseModal from '../components/BaseModal.vue'
import BaseTabs, { type TabOption } from '../components/BaseTabs.vue'
import AgentBorgNotice from '../components/AgentBorgNotice.vue'
import AgentHeader from '../components/AgentHeader.vue'
import MountsPanel from '../components/MountsPanel.vue'
import AgentOverviewTab, { type LiveBackup } from '../components/AgentOverviewTab.vue'
import AgentSchedulesTab from '../components/AgentSchedulesTab.vue'
import AgentArchivesTab from '../components/AgentArchivesTab.vue'
import AgentSettingsTab from '../components/AgentSettingsTab.vue'
import AgentRemovalDialogs from '../components/AgentRemovalDialogs.vue'
import AgentSourcesTab from '../components/AgentSourcesTab.vue'
import { useReportsPager } from '../composables/useReportsPager'

/**
 * An agent's detail page: a persistent header, then five tabs. Backups is
 * the archive browser - the same one a schedule's own Backups tab renders -
 * kept separate from Logs, which is the flat run history (any status,
 * expandable warnings/errors) that used to live under Backups here.
 *
 * Settings is a tab rather than a separate route because every other detail
 * view in the app drives its sections off `route.query.tab`, and a route
 * would put a third button back in the header's action row - the row this
 * layout exists to shrink. Settings is self-contained either way, so
 * promoting it later is a router change and nothing else.
 */
type TabId = 'overview' | 'schedules' | 'backups' | 'sources' | 'settings'

function isTabId(value: unknown): value is TabId {
  return (
    value === 'overview' ||
    value === 'schedules' ||
    value === 'backups' ||
    value === 'sources' ||
    value === 'settings'
  )
}

const props = defineProps<{ hostname: string }>()
const route = useRoute()
const router = useRouter()

// An old link (a Logs tab, a moved settings section) lands where that place lives now.
watch(
  () => route.query,
  (query) => {
    const to = legacyDetailLink(query, { hostname: props.hostname })
    if (to) router.replace(to)
  },
  { immediate: true },
)
const authStore = useAuthStore()

const activeTab = computed<TabId>({
  get() {
    return isTabId(route.query.tab) ? route.query.tab : 'overview'
  },
  set(val: TabId) {
    router.replace({ query: { ...route.query, tab: val } })
  },
})

const settingsSection = computed<SettingsSection>({
  get() {
    return isSettingsSection(route.query.section) ? route.query.section : 'identity'
  },
  set(val: SettingsSection) {
    router.replace({ query: { ...route.query, section: val } })
  },
})

const sourcesSection = computed<SourcesSection>({
  get() {
    return isSourcesSection(route.query.section) ? route.query.section : 'files'
  },
  set(val) {
    router.replace({ query: { ...route.query, section: val } })
  },
})

const agent = ref<AgentRow | null>(null)
/**
 * Set only when `props.hostname` matches more than one agent and the
 * `domain` query param doesn't pick one out - the page shows a picker
 * instead of guessing which agent the caller meant.
 */
const ambiguousMatches = ref<AgentRow[]>([])
const routeDomain = computed<string | undefined>(() =>
  typeof route.query.domain === 'string' ? route.query.domain : undefined,
)
const repos = ref<Repo[]>([])
const schedules = ref<ScheduleRow[]>([])
const reportsPager = useReportsPager((limit, offset) => {
  if (!agent.value) return Promise.resolve({ reports: [], total: 0 })
  return listAgentReports(agent.value.hostname, { limit, offset }, agent.value.domain)
})
const reports = reportsPager.reports
const scheduleHealth = ref<ScheduleHealthEntry[]>([])
const { loading, error, runLatest, latestGuard } = useAsyncAction()

const agentSchedules = computed(() => {
  const hostname = agent.value?.hostname
  return hostname ? schedules.value.filter((s) => s.target_hostnames.includes(hostname)) : []
})

/**
 * Every tab carries its tally, including zero, except Backups: the true
 * archive count isn't known until each repository section has loaded, so
 * showing one up front would either lag or undercount - the same reasoning
 * that already keeps a schedule's own Backups tab uncounted.
 */
const tabs = computed<TabOption<TabId>[]>(() => [
  { id: 'overview', label: 'Overview' },
  { id: 'schedules', label: 'Schedules', count: agentSchedules.value.length },
  { id: 'backups', label: 'Backups' },
  { id: 'sources', label: 'Sources' },
  { id: 'settings', label: 'Settings' },
])

function isOverdueQuery(value: unknown): value is 'overdue' {
  return value === 'overdue'
}
const overdueHighlighted = computed(() => isOverdueQuery(route.query.health))

const isAdmin = computed(() => authStore.isAdmin)
const isImported = computed(() => agent.value?.is_imported ?? false)

/** What the caller's roles let them do; read only for someone who is not an admin. */
const rolePermissions = ref<RoleResponse | null>(null)

const canDelete = computed(() => {
  const role = rolePermissions.value
  if (isAdmin.value || role === null) return isAdmin.value
  const owned = agent.value?.owner_id != null && agent.value.owner_id === authStore.user?.id
  return role.can_delete_agent || (owned && role.can_delete_own_agent)
})

watch(
  () => (isAdmin.value ? undefined : authStore.user?.id),
  async (userId) => {
    if (userId === undefined) return
    try {
      rolePermissions.value = await getEffectivePermissions(userId)
    } catch (e: unknown) {
      logger.error('could not load the role permissions', e)
    }
  },
  { immediate: true },
)

/** Merge back the fields the defaults panel just wrote, leaving the rest. */
function onDefaultsSaved(updated: AgentRow): void {
  agent.value = agent.value ? { ...agent.value, ...updated } : updated
}

// Merge dialog
const allAgents = ref<AgentRow[]>([])
const showMergeDialog = ref(false)

useEscapeKey(showMergeDialog, () => {
  showMergeDialog.value = false
})

// Token regen
const showTokenDialog = ref(false)
const regenToken = ref<string | null>(null)
const regenLoading = ref(false)
const regenError = ref<string | null>(null)
const { copied: tokenCopied, copy: copyToClipboard } = useClipboard()

// Restart agent
const restartLoading = ref(false)
const restartError = ref<string | null>(null)

// Deploy/Upgrade agent
const availableAgentVersion = ref<string | null>(null)
const serverCommitCount = ref<number | null>(null)
const showDeployDialog = ref(false)
const deployForceRedeploy = ref(false)
const signedAgentAvailable = ref(false)
const signedWindowsAgentAvailable = ref(false)
const showSelfUpdateDialog = ref(false)
const upgradeRollout = useAgentUpgradeRollout()

// Deploy SSH key
const showDeploySshKey = ref(false)

useEscapeKey(showDeploySshKey, () => {
  showDeploySshKey.value = false
})

function deployButtonLabel(): string | null {
  if (!agent.value) return null
  if (!agent.value.agent_version) return 'Deploy'
  const commitCount = agent.value.agent_commit_count ?? null
  if (serverCommitCount.value !== null && commitCount !== null) {
    return commitCount >= serverCommitCount.value ? null : 'Upgrade'
  }
  if (!availableAgentVersion.value) return null
  return agent.value.agent_version === availableAgentVersion.value ? null : 'Upgrade'
}

const canInstallOverSsh = computed(() => !refusesSshInstall(agent.value?.host_policy ?? null))

/**
 * Suppressed where it cannot be acted on, so the accented slot stays honest:
 * without SSH, an upgrade needs to know which version the server's build is.
 */
const headerDeployLabel = computed(() =>
  !isImported.value &&
  authStore.canDeployAgent &&
  (canInstallOverSsh.value || availableAgentVersion.value !== null)
    ? deployButtonLabel()
    : null,
)

/**
 * Once an agent has been deployed at least once, it can always be redeployed,
 * save where nothing is installed over SSH.
 */
const canRedeploy = computed(
  () =>
    !isImported.value &&
    authStore.canDeployAgent &&
    canInstallOverSsh.value &&
    !!agent.value?.agent_version,
)

async function forgetFinishedRollout(): Promise<void> {
  if (upgradeRollout.status.value?.state === 'finished') await upgradeRollout.dismiss()
}

/**
 * Deploys or upgrades the agent. A host that can update itself does so, as in
 * "Upgrade all"; any other is deployed to over SSH. The server runs one rollout
 * at a time, so one already under way is shown instead of starting another.
 * It also refuses one while it cannot tell which version its build is.
 */
async function openDeployDialog(target: AgentRow): Promise<void> {
  const context = {
    signedAgentAvailable: signedAgentAvailable.value && availableAgentVersion.value !== null,
    signedWindowsAgentAvailable: signedWindowsAgentAvailable.value,
    canSsh: authStore.canDeployAgent,
  }
  // An SSH deploy installs on Linux with systemd only: the dialog says what to do instead.
  if (upgradePlan(target, context).kind !== 'self_update' && canInstallOverSsh.value) {
    openSshDeploy()
    return
  }
  await upgradeRollout.resume()
  await forgetFinishedRollout()
  showSelfUpdateDialog.value = true
}

function openSshDeploy(): void {
  showSelfUpdateDialog.value = false
  deployForceRedeploy.value = false
  showDeployDialog.value = true
  void forgetFinishedRollout()
}

function openRedeployDialog(): void {
  deployForceRedeploy.value = true
  showDeployDialog.value = true
}

// Hostname & display name editing. A dialog rather than the inline panel this
// used to be: the panel appeared mid-page and pushed six cards down, while
// every other form in the app opens through BaseModal.
const editingIdentity = ref(false)
const identityHostname = ref('')
const identityDomain = ref('')
const identityDisplayName = ref('')
const identitySaving = ref(false)
const identityError = ref<string | null>(null)

function startEditIdentity(): void {
  if (!agent.value) return
  identityHostname.value = agent.value.hostname
  identityDomain.value = agent.value.domain ?? ''
  identityDisplayName.value = agent.value.display_name ?? ''
  identityError.value = null
  editingIdentity.value = true
}

function cancelEditIdentity(): void {
  editingIdentity.value = false
}

async function saveIdentity(): Promise<void> {
  if (!agent.value) return
  identitySaving.value = true
  identityError.value = null
  try {
    const oldHostname = agent.value.hostname
    const newHostname = identityHostname.value.trim()
    const newDomain = identityDomain.value.trim() || null
    const hostnameChanged = newHostname !== oldHostname && newHostname.length > 0
    const domainChanged = newDomain !== (agent.value.domain ?? null)
    const updated = await updateAgent(
      oldHostname,
      {
        hostname: hostnameChanged ? newHostname : undefined,
        display_name: identityDisplayName.value.trim() || null,
        domain: newDomain,
      },
      agent.value.domain,
    )
    // Settle the page on the saved identity before navigating: the route
    // change reloads the agent under its new name, and that load must be the
    // last write - not this merge landing on top of it (or on the null it
    // clears `agent` to) once the navigation has already started.
    agent.value = { ...agent.value, ...updated }
    editingIdentity.value = false
    if (hostnameChanged) {
      pendingAliasOldHostname.value = oldHostname
      pendingAliasNewHostname.value = newHostname
      showAliasConfirm.value = true
      await router.replace({ path: `/agents/${newHostname}`, query: domainParams(newDomain) })
    } else if (domainChanged) {
      await router.replace({ path: `/agents/${oldHostname}`, query: domainParams(newDomain) })
    }
  } catch (e: unknown) {
    identityError.value = extractError(e)
  } finally {
    identitySaving.value = false
  }
}

// Delete / hide / delete archives, raised from the header's overflow menu.
const removalDialogs = ref<InstanceType<typeof AgentRemovalDialogs> | null>(null)

/** Unhiding keeps the reader here, so the page drops its hidden state in place. */
async function unhideAgent(): Promise<void> {
  const unhidden = (await removalDialogs.value?.unhide()) ?? false
  if (unhidden && agent.value) agent.value = { ...agent.value, is_hidden: false }
}

// Hostname alias confirmation
const settingsTab = ref<InstanceType<typeof AgentSettingsTab> | null>(null)
const showAliasConfirm = ref(false)
const pendingAliasOldHostname = ref('')
const pendingAliasNewHostname = ref('')

useEscapeKey(showAliasConfirm, () => {
  showAliasConfirm.value = false
})

const aliasSaving = ref(false)

async function confirmAddAlias(): Promise<void> {
  if (aliasSaving.value) return
  aliasSaving.value = true
  try {
    await createAgentHostnamePattern(
      pendingAliasNewHostname.value,
      pendingAliasOldHostname.value,
      agent.value?.domain,
    )
    // Only mounted while the Settings tab is showing its identity section; when
    // it is not, the list reloads from scratch the next time it is opened.
    await settingsTab.value?.reloadAliases(pendingAliasNewHostname.value)
    showAliasConfirm.value = false
  } catch (e: unknown) {
    // Kept open so the user can retry, or decline, knowing it did not stick.
    toastError(extractError(e, 'Failed to add hostname pattern'))
  } finally {
    aliasSaving.value = false
  }
}

function declineAlias(): void {
  showAliasConfirm.value = false
}

// Adoption is two requests (rename, then a fresh token); a second click
// while they are in flight would run both again and mint a second token.
const adoptLoading = ref(false)

async function adoptHost(): Promise<void> {
  if (!agent.value || adoptLoading.value) return
  adoptLoading.value = true
  try {
    const cleanDisplayName =
      agent.value.display_name?.replace(/\s*\(imported\)$/, '').trim() || null
    await updateAgent(
      agent.value.hostname,
      { display_name: cleanDisplayName, domain: agent.value.domain },
      agent.value.domain,
    )
    const res = await regenerateAgentToken(agent.value.hostname, agent.value.domain)
    agent.value = {
      ...agent.value,
      ...res.agent,
      id: Number(res.agent.id),
      is_imported: false,
      display_name: cleanDisplayName,
    }
    regenToken.value = res.token
    tokenCopied.value = false
    showTokenDialog.value = true
  } catch (e: unknown) {
    toastError(extractError(e, 'Failed to adopt host'))
  } finally {
    adoptLoading.value = false
  }
}

function openMergeDialog(): void {
  showMergeDialog.value = true
}

function onMerged(): void {
  showMergeDialog.value = false
  router.push('/agents')
}

useEscapeKey(showTokenDialog, () => {
  showTokenDialog.value = false
})

/**
 * The other half of a preview row: a failed or warned run has no archive to
 * browse, so it opens on its own row in the Activity log, output expanded.
 */
function openReportDetail(r: ReportRow): void {
  router.push(runLogLink({ hostname: props.hostname, scheduleId: r.schedule_id, reportId: r.id }))
}

// SSH-key deploy, merge, redeploy, the failed-reports cleanup dialog and the
// identity-edit dialog all operate on the currently-resolved `agent` object.
// The first three are gated `v-if="agent"` (merge/redeploy additionally on
// their own `show*` flag); the cleanup and identity-edit dialogs aren't
// gated on `agent` at all in the template, so they'd otherwise stay open
// with stale data and silently no-op on save (`confirmCleanFailedReports`
// and `saveIdentity` both return early when `agent.value` is null). Once the
// host can no longer be uniquely resolved - ambiguous, or gone entirely -
// keeping any of these open would mean it silently keeps acting on a
// stale/orphaned agent, so close them all alongside `agent`/`ambiguousMatches`
// rather than relying on `v-if="agent"` alone (which only helps when
// `agent.value` is actually nulled).
function closeAgentScopedModals(): void {
  showDeploySshKey.value = false
  showMergeDialog.value = false
  showDeployDialog.value = false
  showSelfUpdateDialog.value = false
  showCleanFailedDialog.value = false
  editingIdentity.value = false
}

// A background refresh (see `refreshAgent` below) must leave the last-good
// `agent` on screen if this throws or the host briefly drops out of the
// list, rather than blanking the page - so `agent` is only written once a
// match is confirmed, never on the "not found" path. `ambiguousMatches` is
// the one exception: it IS cleared on "not found" too, since at that point
// there is definitely no ambiguity left to show - leaving it would strand
// the disambiguation picker on screen (with stale, dead candidates) if a
// background refresh goes straight from "ambiguous" to "gone entirely".
//
// `isCurrent` turns false once a newer `loadAgent` has started - a rename's
// route change, or clicking through to another host - so a response for the
// host the page has already left is dropped instead of written over it.
async function fetchAgent(isCurrent: IsCurrent): Promise<void> {
  const agentRows = await listAgents()
  if (!isCurrent()) return
  allAgents.value = agentRows
  const matches = agentRows.filter((m) => m.hostname === props.hostname)
  const domain = routeDomain.value
  let resolved: AgentRow | null
  if (domain !== undefined) {
    resolved = matches.find((m) => (m.domain ?? '') === domain) ?? null
  } else if (matches.length > 1) {
    // The breadcrumb reads `agent.value` directly, outside the template's
    // v-else-if chain - null it so a background refresh that turns a
    // previously-resolved single match ambiguous (e.g. a duplicate hostname
    // appearing) doesn't leave a stale domain hint next to the hostname
    // while the picker below asks which one is meant.
    agent.value = null
    ambiguousMatches.value = matches
    closeAgentScopedModals()
    return
  } else {
    resolved = matches[0] ?? null
  }
  if (!resolved) {
    ambiguousMatches.value = []
    closeAgentScopedModals()
    throw new Error(`Agent "${props.hostname}" not found`)
  }
  ambiguousMatches.value = []
  agent.value = resolved
  await loadTabData(isCurrent)
}

async function loadAgent(): Promise<void> {
  // Cleared up front (rather than left to `fetchAgent`) so a hostname/domain
  // change doesn't briefly show the *previous* host's stale disambiguation
  // picker, or breadcrumb domain hint, while this fresh load is still in
  // flight behind the spinner - and, if it fails, doesn't leave either
  // showing the old host's data next to the "not found" error banner.
  // `refreshAgent` below must NOT do this: a background refresh is meant to
  // leave the last-good `agent` on screen on failure, not clear it.
  ambiguousMatches.value = []
  agent.value = null
  // Nor the previous agent's runs: the Overview reads `reports`, and
  // switching agents without a full remount (the ambiguous-hostname picker
  // resolving to another domain match) would show them until the fresh
  // reportsPager.load() inside fetchAgent resolves.
  reports.value = []
  reportsPager.total.value = 0
  activeBackups.value = []
  await runLatest(fetchAgent)
}

/**
 * Re-fetches agent data in the background (WS-driven updates, reconnects)
 * without toggling `loading` - that would unmount and remount the whole
 * settings tab, discarding any in-progress edit in it. See `refreshRepo` in
 * RepoDetailView.vue for the same pattern.
 */
async function refreshAgent(): Promise<void> {
  const isCurrent = latestGuard()
  try {
    await fetchAgent(isCurrent)
    if (!isCurrent()) return
    error.value = null
  } catch (e: unknown) {
    logger.error('background agent refresh failed', e)
    if (!isCurrent()) return
    // Normally a failed background refresh leaves whatever was already on
    // screen alone - the whole point of this path vs. loadAgent(). But if
    // there's no last-good agent AND no ambiguity picker to fall back on
    // (e.g. the picker's last remaining candidates vanished between two
    // refreshes), the loading/ambiguous/error/agent v-else-if chain has
    // nothing left to render at all. Surface the error banner in that case
    // only - there's no existing state this would clobber.
    if (!agent.value && ambiguousMatches.value.length === 0) {
      error.value = extractError(e)
    }
  }
}

let tabLoads = 0

async function loadTabData(isCurrent: IsCurrent): Promise<void> {
  if (!agent.value) return
  const hostname = agent.value.hostname
  const mine = ++tabLoads
  const loadedBefore = reports.value
  const eventsBefore = backupEvents
  // Fetched independently of the Promise.all below: it backs a menu badge,
  // not the page itself, so a failure here (e.g. a not-yet-registered host)
  // must not take down the rest of the tab data with it.
  countFailedReports(hostname, agent.value.domain)
    .then((count) => {
      if (isCurrent()) failedReportCount.value = count
    })
    .catch((e: unknown) => logger.error('countFailedReports failed', e))
  try {
    const [repoRows, scheduleRows, , healthRows] = await Promise.all([
      listAgentRepos(hostname, agent.value.domain),
      listSchedules(),
      reportsPager.load(),
      getScheduleHealth(),
    ])
    if (!isCurrent()) return
    repos.value = repoRows
    schedules.value = scheduleRows
    scheduleHealth.value = healthRows.filter((h) => h.hostname === hostname)
    // The pager keeps the reports it had when its load failed, and a newer
    // load brings a newer list: neither says what runs now.
    if (mine === tabLoads && reports.value !== loadedBefore) rebuildActiveBackups(eventsBefore)
  } catch (e: unknown) {
    logger.error('loadTabData failed', e)
  }
}

/**
 * Makes the running backups match the reports just loaded, so one that ended
 * while the connection was down goes away. A backup that started or ended
 * after `since`, when those reports were asked for, stays as the event left
 * it, and so does one that started before the oldest report on this page.
 */
function rebuildActiveBackups(since: number): void {
  const running = new Map<string, ReportRow>()
  for (const r of reports.value) {
    const status = normalizeBackupStatus(r.status)
    if (r.repo_name && (status === 'pending' || status === 'started') && !running.has(r.repo_name))
      running.set(r.repo_name, r)
  }
  const isNewer = (targetName: string): boolean => (lastBackupEvent.get(targetName) ?? 0) > since
  const oldest = reports.value.at(-1)
  const listedFrom =
    oldest !== undefined && reports.value.length < reportsPager.total.value
      ? Date.parse(oldest.started_at)
      : 0
  const kept = activeBackups.value.filter(
    (b) => running.has(b.targetName) || isNewer(b.targetName) || b.startedAt < listedFrom,
  )
  const added = [...running]
    .filter(([name]) => !isNewer(name) && !kept.some((b) => b.targetName === name))
    .map(([targetName, r]) => ({
      targetName,
      repoId: r.repo_id,
      archiveName: r.archive_name,
      startedAt: Date.parse(r.started_at),
      progress: null,
      hookOutput: cachedHookOutput((o) => o.agentId === agent.value?.id && o.repoId === r.repo_id),
      dump: null,
    }))
  activeBackups.value = [...kept, ...added]
}

function repoNameForSchedule(s: ScheduleRow): string {
  return (
    repos.value.find((r) => r.id === s.repo_id)?.name ??
    (s.repo_id != null ? `repo #${s.repo_id}` : 'no repository')
  )
}

function navigateToSchedule(s: ScheduleRow): void {
  router.push(`/schedules/${s.id}`)
}

function goToActivityLog(): void {
  router.push(`/activity?category=backup&hostname=${encodeURIComponent(props.hostname)}`)
}

// Token regeneration
async function regenerateToken(): Promise<void> {
  regenLoading.value = true
  regenError.value = null
  regenToken.value = null
  tokenCopied.value = false
  try {
    const res = await regenerateAgentToken(props.hostname, agent.value?.domain)
    regenToken.value = res.token
    agent.value = res.agent
    showTokenDialog.value = true
  } catch (e: unknown) {
    regenError.value = extractError(e)
    showTokenDialog.value = true
  } finally {
    regenLoading.value = false
  }
}

async function restartAgent(): Promise<void> {
  restartLoading.value = true
  restartError.value = null
  try {
    await restartAgentApi(props.hostname, agent.value?.domain)
  } catch (e: unknown) {
    restartError.value = extractError(e)
  } finally {
    restartLoading.value = false
  }
}

const { success: toastSuccess, error: toastError } = useToast()
const cancellingRepoIds = ref<number[]>([])

async function cancelBackupInProgress(repoId: number): Promise<void> {
  cancellingRepoIds.value = [...cancellingRepoIds.value, repoId]
  try {
    await cancelAgentBackup(props.hostname, repoId, agent.value?.domain)
    toastSuccess('Cancel request sent.')
  } catch (e: unknown) {
    toastError(extractError(e))
  } finally {
    cancellingRepoIds.value = cancellingRepoIds.value.filter((id) => id !== repoId)
  }
}

// Clean up failed backup reports (overflow menu). Counted separately from
// `reports.value` (which the report list's own `limit` bounds) so the menu
// label and confirmation dialog never understate how many records the
// unbounded delete is actually about to remove.
const failedReportCount = ref(0)
const showCleanFailedDialog = ref(false)
const cleaningFailedReports = ref(false)

async function confirmCleanFailedReports(): Promise<void> {
  if (!agent.value) return
  cleaningFailedReports.value = true
  try {
    const result = await deleteFailedReports(agent.value.hostname, agent.value.domain)
    showCleanFailedDialog.value = false
    toastSuccess(
      result.deleted === 1
        ? 'Deleted 1 failed backup report.'
        : `Deleted ${result.deleted} failed backup reports.`,
    )
    await refreshAgent()
  } catch (e: unknown) {
    toastError(extractError(e))
  } finally {
    cleaningFailedReports.value = false
  }
}

watch([() => props.hostname, routeDomain], () => {
  powerPhase.value = null
  loadAgent()
})
onMounted(() => {
  loadAgent()
  getSystemVersion()
    .then((res) => {
      availableAgentVersion.value = res.agent_version
      signedAgentAvailable.value = res.signed_agent_available === true
      signedWindowsAgentAvailable.value = res.signed_windows_agent_available === true
      serverCommitCount.value = res.server_commit_count
    })
    .catch(logger.error)
})

const { onMessage, status: wsStatus } = useWebSocket()
onMessage('DataChanged', () => refreshAgent())

/**
 * Whether a live event is about the agent this page shows. Matched on the
 * agent's id: a hostname is unique only per domain, so another agent can
 * share it. Until the agent has loaded nothing matches; the load itself
 * picks up any backup already running.
 */
function isThisAgent(agentId: number): boolean {
  return agent.value !== null && agent.value.id === agentId
}

onMessage('AgentConnected', (payload) => {
  if (!isThisAgent(payload.agent_id)) return
  powerPhase.value = null
  refreshAgent()
})
onMessage('AgentDisconnected', () => refreshAgent())

/**
 * The transient phase `AgentHeader` shows in place of Online/Offline while
 * this host is being reached or powered down around a backup - derived
 * entirely from the run's own event stream rather than a dedicated "current
 * phase" field, matching how the run detail timeline is built. Only events
 * about this agent's own host move the needle: a `repository`-target event
 * belongs to the same run but says nothing about this page's host.
 */
const powerPhase = ref<AgentPowerPhase | null>(null)

// Safety net for a phase that never resolves - e.g. a shutdown/agent-stop
// attempt whose SSH command fails partway (the host never goes offline, the
// agent never disconnects, so neither a `host_offline` RunEvent nor an
// `AgentConnected` message ever arrives to clear it). Generous relative to
// the server's own wake/shutdown timeouts so it never fires during a normal
// wait, just as a last resort against a badge stuck forever.
const POWER_PHASE_TIMEOUT_MS = 5 * 60 * 1000
let powerPhaseTimeout: ReturnType<typeof setTimeout> | undefined
watch(powerPhase, (phase) => {
  clearTimeout(powerPhaseTimeout)
  if (phase) {
    powerPhaseTimeout = setTimeout(() => {
      powerPhase.value = null
    }, POWER_PHASE_TIMEOUT_MS)
  }
})
onUnmounted(() => clearTimeout(powerPhaseTimeout))

onMessage('RunEvent', (payload) => {
  if (!isThisAgent(payload.agent_id) || payload.target !== 'source') return
  powerPhase.value = agentPowerPhase(payload.event_type)
})

interface ArchiveProgressData {
  nfiles: number
  originalSize: number
  currentPath: string
}

interface ActiveBackup {
  targetName: string
  repoId: number | null
  archiveName: string | null
  startedAt: number
  progress: ArchiveProgressData | null
  hookOutput: HookOutputEntry[]
  dump: RunningDump | null
}

const activeBackups = ref<ActiveBackup[]>([])
/** Counts the live backup events, and per repository which one was its last. */
let backupEvents = 0
const lastBackupEvent = new Map<string, number>()
const hasActiveBackups = computed(() => activeBackups.value.length > 0)
const { now } = useElapsedClock(hasActiveBackups)

/** The clock lives here, so the Overview tab is handed plain numbers. */
const liveBackups = computed<LiveBackup[]>(() =>
  activeBackups.value.map((b) => ({
    targetName: b.targetName,
    repoId: b.repoId,
    archiveName: b.archiveName,
    elapsedSecs: Math.max(0, Math.floor((now.value - b.startedAt) / 1000)),
    progress: b.progress,
    hookOutput: b.hookOutput,
    dump: b.dump && describeDump(b.dump, now.value),
  })),
)

onMessage('BackupStarted', (payload) => {
  if (!isThisAgent(payload.agent_id)) return
  lastBackupEvent.set(payload.target_name, ++backupEvents)
  const running = activeBackups.value.find((b) => b.targetName === payload.target_name)
  if (running) {
    // A reconnect replays the run's output from the start of what the server kept.
    running.hookOutput = []
    return
  }
  activeBackups.value = [
    ...activeBackups.value,
    {
      targetName: payload.target_name,
      repoId: repos.value.find((r) => r.name === payload.target_name)?.id ?? null,
      archiveName: payload.archive_name ?? null,
      startedAt: Date.parse(payload.started_at),
      progress: null,
      hookOutput: [],
      dump: null,
    },
  ]
})

onMessage('BackupCompleted', (payload) => {
  dropActiveBackup(payload.agent_id, payload.target_name)
  refreshAgent()
})

// A backup that was cancelled, or lost with an agent that restarted, never
// completes - this is the only event that ends its progress card.
onMessage('BackupStopped', (payload) => {
  dropActiveBackup(payload.agent_id, payload.target_name)
})

function dropActiveBackup(agentId: number, targetName: string): void {
  if (!isThisAgent(agentId)) return
  lastBackupEvent.set(targetName, ++backupEvents)
  activeBackups.value = activeBackups.value.filter((b) => b.targetName !== targetName)
}

/** The backup into `repoId` this page shows as running, if any. */
function activeBackupInto(repoId: number): ActiveBackup | undefined {
  const targetName = repos.value.find((r) => r.id === repoId)?.name
  return activeBackups.value.find((b) => b.targetName === targetName)
}

onMessage('DatabaseDump', (payload) => {
  if (!isThisAgent(payload.agent_id)) return
  const backup = activeBackupInto(payload.repo_id)
  if (backup) backup.dump = runningDump(payload.dump, backup.dump)
})

onMessage('BackupLog', (payload) => {
  if (!isThisAgent(payload.agent_id)) return
  const backup = activeBackupInto(payload.repo_id)
  if (!backup) return
  const progress = parseArchiveProgress(payload.line)
  if (progress !== null) {
    backup.progress = {
      nfiles: progress.nfiles,
      originalSize: progress.original_size,
      currentPath: progress.path ?? '',
    }
  }
  const hook = parseHookOutput(payload.line)
  if (hook !== null) backup.hookOutput = appendHookOutput(backup.hookOutput, hook)
})

watch(wsStatus, (newStatus, oldStatus) => {
  if (newStatus === 'connected' && oldStatus !== 'connected') {
    refreshAgent()
  }
})
</script>

<template>
  <div class="host-detail">
    <nav class="detail-breadcrumb">
      <RouterLink
        to="/agents"
        class="crumb-link"
      >
        Agents
      </RouterLink>
      <span class="crumb-sep">/</span>
      <span class="crumb-current">{{ props.hostname }}</span>
      <span
        v-if="agent?.domain"
        class="muted"
        >({{ agent.domain }})</span
      >
    </nav>

    <BaseSpinner
      v-if="loading"
      size="lg"
    />
    <div v-else-if="ambiguousMatches.length > 0">
      <p class="pane-lede">
        More than one host is named <strong>{{ props.hostname }}</strong>. Choose which one:
      </p>
      <div class="card-grid">
        <div
          v-for="m in ambiguousMatches"
          :key="m.id"
          class="entity-card"
          @click="router.push({ path: `/agents/${props.hostname}`, query: domainParams(m.domain) })"
        >
          <div class="card-top">
            <div class="card-info">
              <span class="card-name">{{ m.domain ?? 'No domain set' }}</span>
              <span
                v-if="m.display_name"
                class="muted"
                >{{ m.display_name }}</span
              >
            </div>
          </div>
        </div>
      </div>
    </div>
    <div
      v-else-if="error"
      class="error-banner"
    >
      {{ error }}
    </div>

    <template v-else-if="agent">
      <AgentHeader
        :agent="agent"
        :power-phase="powerPhase"
        :deploy-label="headerDeployLabel"
        :can-redeploy="canRedeploy"
        :restart-loading="restartLoading"
        :regen-loading="regenLoading"
        :restart-error="restartError"
        :is-admin="isAdmin"
        :can-delete="canDelete"
        :failed-report-count="failedReportCount"
        :adopt-loading="adoptLoading"
        @adopt="adoptHost"
        @merge="openMergeDialog"
        @deploy="openDeployDialog(agent)"
        @redeploy="openRedeployDialog"
        @activity-log="goToActivityLog"
        @edit-identity="startEditIdentity"
        @deploy-ssh-key="showDeploySshKey = true"
        @regenerate-token="regenerateToken"
        @restart="restartAgent"
        @clean-failed-reports="showCleanFailedDialog = true"
        @delete-agent="removalDialogs?.requestDelete()"
        @hide-agent="removalDialogs?.hide()"
        @unhide-agent="unhideAgent"
        @delete-archives="removalDialogs?.requestDeleteArchives()"
      />

      <AgentBorgNotice
        :agent="agent"
        :can-check="isAdmin"
      />

      <AgentRemovalDialogs
        v-if="canDelete"
        ref="removalDialogs"
        :agent="agent"
      />

      <BaseTabs
        v-model="activeTab"
        :tabs="tabs"
        label="Agent sections"
      />

      <MountsPanel
        :agent-id="agent.id"
        :is-admin="isAdmin"
      />

      <div class="tab-content fade-in">
        <AgentOverviewTab
          v-if="activeTab === 'overview'"
          :agent="agent"
          :repos="repos"
          :schedules="agentSchedules"
          :health="scheduleHealth"
          :reports="reports"
          :live-backups="liveBackups"
          :cancelling-repo-ids="cancellingRepoIds"
          :repo-name-for="repoNameForSchedule"
          @open-report-detail="openReportDetail"
          @cancel-backup="cancelBackupInProgress"
        />

        <AgentSchedulesTab
          v-else-if="activeTab === 'schedules'"
          :agent="agent"
          :schedules="agentSchedules"
          :health="scheduleHealth"
          :highlight-overdue="overdueHighlighted"
          :repo-name-for="repoNameForSchedule"
          @open="navigateToSchedule"
        />

        <AgentArchivesTab
          v-else-if="activeTab === 'backups' && agent"
          :hostname="agent.hostname"
          :domain="agent.domain"
          :repos="repos"
          :is-admin="isAdmin"
        />

        <AgentSourcesTab
          v-else-if="activeTab === 'sources' && agent"
          v-model:section="sourcesSection"
          :agent="agent"
          :is-admin="isAdmin"
          :schedules="agentSchedules"
          @saved="onDefaultsSaved"
        />

        <AgentSettingsTab
          v-else-if="activeTab === 'settings'"
          ref="settingsTab"
          v-model:section="settingsSection"
          :agent="agent"
          :is-admin="isAdmin"
          :regen-loading="regenLoading"
          @edit-identity="startEditIdentity"
          @regenerate-token="regenerateToken"
          @saved="onDefaultsSaved"
          @machine-changed="refreshAgent"
        />
      </div>
    </template>

    <!-- Edit Identity -->
    <BaseModal
      :open="editingIdentity"
      title="Edit agent identity"
      @close="cancelEditIdentity"
    >
      <div class="field">
        <label
          class="field-label"
          for="identity-hostname"
          >Hostname</label
        >
        <input
          id="identity-hostname"
          v-model="identityHostname"
          class="input"
          placeholder="hostname"
          @keyup.enter="saveIdentity"
        />
      </div>
      <div class="field">
        <label
          class="field-label"
          for="identity-domain"
          >Domain</label
        >
        <input
          id="identity-domain"
          v-model="identityDomain"
          class="input"
          placeholder="Optional, e.g. lab.example.com"
          @keyup.enter="saveIdentity"
        />
        <span class="field-hint">Only needed if another host already uses this hostname.</span>
      </div>
      <div class="field">
        <label
          class="field-label"
          for="identity-display-name"
          >Display name</label
        >
        <input
          id="identity-display-name"
          v-model="identityDisplayName"
          class="input"
          placeholder="Optional friendly name"
          @keyup.enter="saveIdentity"
        />
      </div>
      <div
        v-if="identityError"
        class="form-error"
      >
        {{ identityError }}
      </div>

      <template #footer>
        <button
          class="btn btn-ghost"
          @click="cancelEditIdentity"
        >
          Cancel
        </button>
        <button
          class="btn btn-primary"
          :disabled="identitySaving"
          @click="saveIdentity"
        >
          {{ identitySaving ? 'Saving...' : 'Save' }}
        </button>
      </template>
    </BaseModal>

    <!-- Deploy SSH Key -->
    <BaseModal
      v-if="agent"
      :open="showDeploySshKey"
      title="Deploy SSH key"
      @close="showDeploySshKey = false"
    >
      <SshKeyDeployPanel
        :ssh-host="agent.hostname"
        server-key="admin"
        show-credentials
      />

      <template #footer>
        <button
          class="btn btn-ghost"
          @click="showDeploySshKey = false"
        >
          Close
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
        agent? Only failed runs that produced no archive are removed — nothing on disk is touched.
        This action cannot be undone.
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

    <!-- Token Dialog -->
    <BaseModal
      :open="showTokenDialog"
      :title="regenToken ? 'New Token Generated' : 'Error'"
      @close="showTokenDialog = false"
    >
      <template v-if="regenToken">
        <p class="token-warning">Copy this token now. It will not be shown again.</p>
        <div class="token-box">
          <code class="token-text">{{ regenToken }}</code>
          <button
            class="btn btn-sm btn-ghost"
            @click="copyToClipboard(regenToken ?? '')"
          >
            {{ tokenCopied ? 'Copied!' : 'Copy' }}
          </button>
        </div>
      </template>
      <div
        v-else-if="regenError"
        class="form-error"
      >
        {{ regenError }}
      </div>

      <template #footer>
        <button
          class="btn btn-primary"
          @click="showTokenDialog = false"
        >
          Done
        </button>
      </template>
    </BaseModal>

    <!-- Hostname Alias Confirmation Dialog -->
    <BaseModal
      :open="showAliasConfirm"
      title="Add hostname pattern?"
      docs="agentAliases"
      @close="declineAlias"
    >
      <p>
        Hostname changed from <strong>{{ pendingAliasOldHostname }}</strong> to
        <strong>{{ pendingAliasNewHostname }}</strong>.
      </p>
      <p>
        Add <code>{{ pendingAliasOldHostname }}</code> as an alternative hostname pattern so
        existing archives still match?
      </p>

      <template #footer>
        <button
          class="btn btn-ghost"
          @click="declineAlias"
        >
          No
        </button>
        <button
          class="btn btn-primary"
          :disabled="aliasSaving"
          @click="confirmAddAlias"
        >
          {{ aliasSaving ? 'Adding...' : 'Add pattern' }}
        </button>
      </template>
    </BaseModal>

    <!-- Merge Agent Dialog -->
    <MergeAgentDialog
      v-if="showMergeDialog && agent"
      :source="agent"
      :all-agents="allAgents"
      @merged="onMerged"
      @cancel="showMergeDialog = false"
    />

    <!-- Upgrade of a host that can update itself, without SSH -->
    <UpgradeAgentsDialog
      v-if="showSelfUpdateDialog && agent && availableAgentVersion"
      :agents="[agent]"
      :target-version="upgradeRollout.status.value?.target_version ?? availableAgentVersion"
      :signed-agent-available="signedAgentAvailable"
      :signed-windows-agent-available="signedWindowsAgentAvailable"
      :can-ssh="authStore.canDeployAgent"
      :backing-up="new Set(hasActiveBackups ? [agent.id] : [])"
      :rollout="upgradeRollout"
      :offer-ssh="agent.host_policy?.policy.ssh_deploy !== false && canInstallOverSsh"
      @close="showSelfUpdateDialog = false"
      @use-ssh="openSshDeploy"
    />

    <!-- Deploy Agent Dialog -->
    <AgentDeployDialog
      v-if="showDeployDialog && agent"
      :hostname="agent.hostname"
      :domain="agent.domain"
      :agent-version="agent.agent_version ?? null"
      :available-version="availableAgentVersion"
      :last-ssh-user="agent.last_ssh_user"
      :recorded-destination-only="!isAdmin"
      :recorded-ssh-host="agent.power?.ssh_host ?? null"
      :recorded-ssh-port="agent.power?.ssh_port ?? null"
      :force-redeploy="deployForceRedeploy"
      @close="
        () => {
          showDeployDialog = false
          deployForceRedeploy = false
        }
      "
      @deployed="refreshAgent"
    />
  </div>
</template>

<style scoped>
.host-detail {
  max-width: 1100px;
}

.state-error {
  color: var(--danger);
}
</style>
