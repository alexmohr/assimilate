<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { computed, onBeforeUnmount, ref, toRef, useTemplateRef, watch } from 'vue'
import { ChevronLeft, Trash2 } from '@lucide/vue'
import ArchiveBrowserLayout from './ArchiveBrowserLayout.vue'
import ArchiveFileBrowser, { type ArchiveReveal } from './ArchiveFileBrowser.vue'
import ArchiveSelector from './ArchiveSelector.vue'
import BaseModal from './BaseModal.vue'
import FileSearch from './FileSearch.vue'
import { isDirectoryEntry } from '../utils/archiveSelection'
import type { CrossSearchEntryResponse } from '../types/generated'
import DeleteArchiveNowDialog from './DeleteArchiveNowDialog.vue'
import { requestArchiveDelete, requestArchiveForceDelete } from '../composables/useArchiveBrowser'
import { useArchiveDeletion } from '../composables/useArchiveDeletion'
import { useQueuedDeletions } from '../composables/useQueuedDeletions'
import {
  DEFAULT_ARCHIVE_NAME_QUERY_KEY,
  DEFAULT_ARCHIVE_PATH_QUERY_KEY,
  useArchiveSelectionRoute,
} from '../composables/useArchivePathRoute'
import { archiveKey, sameArchive, type RepoArchive } from '../utils/repoArchive'

/**
 * The archive screen: a list of archives on the left, the selected archive's
 * card on the right, and one deletion flow shared by both panes. The list's
 * search can also look for files across the archives; the matches then take
 * the right-hand card until one is opened. On a phone the two take turns:
 * opening an archive replaces the list, and "All archives" brings it back.
 *
 * Every screen that browses borg archives renders this - the repository's
 * Archives tab, a schedule's and an agent's Backups tab and the standalone
 * Archives page. They differ only in where the archive list comes from, which
 * is why it arrives as a prop rather than being fetched here. The list may
 * span several repositories (an agent backing up to two, a schedule with two
 * targets); each archive names its own, and browsing, restoring and deleting
 * it all act against that one.
 */
const props = withDefaults(
  defineProps<{
    archives: RepoArchive[]
    loading?: boolean
    error?: string | null
    /** Gates restore and delete; browsing and downloading are open to any viewer. */
    isAdmin?: boolean
    /** Silent refetch of `archives`, used to clear stale deletion markers. */
    reload?: (silent: boolean) => Promise<unknown>
    /** Refreshes whatever else a delete invalidates, e.g. the repository's stats. */
    refreshAfterDelete?: () => Promise<unknown>
    /** Drops the toolbar and rows, leaving the `banner` slot in their place. */
    hideControls?: boolean
    emptyTitle?: string
    emptyDescription?: string
    /**
     * The route query parameter the browser keeps its open directory under.
     * Only a page that renders more than one explorer needs to set it, so
     * each keeps its own.
     */
    pathQueryKey?: string
    /**
     * The route query parameter the open archive is kept under. Set alongside
     * `pathQueryKey` by a page that renders more than one explorer.
     */
    archiveQueryKey?: string
    /**
     * The repositories in `archives` that are append-only, when the caller
     * already knows. Without it the explorer looks them up itself.
     */
    appendOnlyRepoIds?: readonly number[]
  }>(),
  {
    loading: false,
    error: null,
    isAdmin: false,
    reload: () => Promise.resolve(),
    refreshAfterDelete: () => Promise.resolve(),
    hideControls: false,
    emptyTitle: 'No archives',
    emptyDescription: 'Archives appear here once a backup has run against this repository.',
    pathQueryKey: undefined,
    archiveQueryKey: DEFAULT_ARCHIVE_NAME_QUERY_KEY,
    appendOnlyRepoIds: undefined,
  },
)

const selected = defineModel<RepoArchive | null>('selected', { required: true })

/** A search for files across the archives, shown instead of the open archive. */
interface FileSearchState {
  query: string
  archives: RepoArchive[]
}

const fileSearch = ref<FileSearchState | null>(null)

/** A file the search found, to show and tick once its archive is open. */
const reveal = ref<ArchiveReveal | null>(null)

function openFileSearch(query: string, archives: RepoArchive[]): void {
  fileSearch.value = { query, archives }
}

/** Opens a match in the newest archive that holds it, at its folder, ticked. */
function openHit(archive: RepoArchive, entry: CrossSearchEntryResponse): void {
  fileSearch.value = null
  reveal.value = {
    archiveKey: archiveKey(archive),
    path: entry.path.replace(/^\/+/, ''),
    isDir: isDirectoryEntry(entry),
  }
  pick(archive)
}

/** The phone layout's way back from an open archive or a search to the list. */
function backToList(): void {
  fileSearch.value = null
  pick(null)
}

const selector = useTemplateRef<InstanceType<typeof ArchiveSelector>>('selector')

/** Whether the list holds more than one repository's archives. */
const multiRepo = computed(() => new Set(props.archives.map((a) => a.repo_id)).size > 1)

/**
 * What the route keeps for `archive`: its name, the way a single
 * repository's screens always have, or - once the list spans several
 * repositories, where one name can be two archives - `<repo id>/<name>`.
 * borg refuses a slash in an archive name, so the two forms never collide.
 */
function routeValue(archive: RepoArchive): string {
  return multiRepo.value ? archiveKey(archive) : archive.name
}

/** The archive a route value names, in either form. */
function named(value: string): RepoArchive | undefined {
  return (
    props.archives.find((a) => archiveKey(a) === value) ??
    props.archives.find((a) => a.name === value)
  )
}

const archiveRoute = useArchiveSelectionRoute(
  () => props.archiveQueryKey,
  () => props.pathQueryKey ?? DEFAULT_ARCHIVE_PATH_QUERY_KEY,
)

/**
 * The archive named in the route, handed to the browser so it knows when the
 * route's directory is the open archive's. Undefined without a router, which
 * leaves the browser managing its directory on its own.
 *
 * The browser compares by name alone, so a route still naming the same name
 * in another repository - the copy a pending navigation is leaving - counts
 * as naming none: its directory is that copy's, not the one now shown.
 */
const routeArchiveName = computed(() => {
  if (!archiveRoute.enabled) return undefined
  const value = archiveRoute.name.value
  if (value === null) return null
  const match = named(value)
  if (match && selected.value?.name === match.name && !sameArchive(selected.value, match)) {
    return null
  }
  return match?.name ?? value
})

/**
 * A pick in the list is a new history entry, so Back returns to the archive
 * and directory open before it. The selection changes at once; the route
 * catches up when the navigation lands.
 */
let pushedName: string | null = null
/** Whether the archive the route named on arrival has been read or replaced. */
let routeRead = false

function pick(archive: RepoArchive | null): void {
  if (archiveRoute.enabled && archive !== null && routeValue(archive) !== archiveRoute.name.value) {
    pushedName = routeValue(archive)
    routeRead = true
    archiveRoute.push(pushedName)
  }
  selected.value = archive
}

/** A row picked in the list opens its archive, closing a file search if one is shown. */
function openFromList(archive: RepoArchive | null): void {
  fileSearch.value = null
  pick(archive)
}

// Back, Forward and links name the archive, so the selection follows the
// route. Only a change of the route moves it: the list reloads on its own
// schedule, and the route may still name the archive a pending navigation is
// about to replace.
watch(archiveRoute.name, (name) => {
  routeRead = true
  // The pick's entry has landed; a later move to another archive is not it.
  if (name === pushedName) pushedName = null
  if (name === null) {
    selected.value = null
    return
  }
  const match = named(name)
  if (match && !sameArchive(selected.value, match)) selected.value = match
})

// A link names its archive before the list has loaded, so the first list that
// holds it opens it - once; after that the route watcher above is in charge.
watch(
  () => props.archives,
  () => {
    const name = archiveRoute.name.value
    if (routeRead || name === null) return
    const match = named(name)
    if (match) {
      routeRead = true
      selected.value = match
    }
  },
  { immediate: true },
)

// The page can change the selection itself (a repository switch, a delete, a
// deep link to one archive), and the route follows without a history entry.
watch(
  () => (selected.value === null ? null : routeValue(selected.value)),
  (name) => {
    // A pick already pushed its own entry; replacing now would cancel it.
    if (name !== null && name === pushedName) return
    const pushInFlight = pushedName !== null
    pushedName = null
    if (!archiveRoute.enabled) return
    routeRead = true
    if (pushInFlight || name !== archiveRoute.name.value) archiveRoute.replace(name)
  },
)

onBeforeUnmount(() => archiveRoute.release())

const archivesRef = toRef(props, 'archives')

/**
 * The archives the open one can be compared with: its own repository's. A
 * name is only unique within a repository, and the comparison names the other
 * archive by name alone.
 */
const sameRepoArchives = computed<RepoArchive[]>(() => {
  const open = selected.value
  return open === null ? [] : props.archives.filter((a) => a.repo_id === open.repo_id)
})

const queuedDeletions = useQueuedDeletions({
  archives: () => props.archives,
  isAdmin: () => props.isAdmin,
  appendOnlyRepoIds: () => props.appendOnlyRepoIds,
})

/** Whether the delete being confirmed skips metadata borg cannot read. */
const forced = ref(false)

const {
  pending,
  deleteLoading,
  isDeleting,
  request,
  close,
  confirm,
  forget,
  pruneToPresent,
  sweepIdle,
} = useArchiveDeletion({
  sortedArchives: archivesRef,
  deleteArchiveByName: (archive) =>
    forced.value
      ? requestArchiveForceDelete(archive.repo_id, archive.name)
      : requestArchiveDelete(archive.repo_id, archive.name),
  reloadArchives: (silent) => props.reload(silent),
  refreshRepo: () => props.refreshAfterDelete(),
  onDeleted: (archive) => {
    if (sameArchive(selected.value, archive)) selected.value = null
  },
  // An append-only repository keeps a deleted archive for a while, and longer
  // while its maintenance is stopped: the archive stays, marked, until then.
  willBeQueued: (archive) =>
    queuedDeletions.isStopped(archive.repo_id) || queuedDeletions.delayDays(archive.repo_id) > 0,
  onQueued: queuedDeletions.markQueued,
})

// Every confirmation starts unforced, whatever the last one was left at.
watch(pending, () => (forced.value = false))

const confirmLabel = computed(() => {
  if (pendingIsQueued.value) return forced.value ? 'Queue forced deletion' : 'Queue deletion'
  return forced.value ? 'Force delete' : 'Delete archive'
})

/** Whether the delete being confirmed waits until maintenance is resumed. */
const pendingIsQueued = computed(
  () => pending.value !== null && queuedDeletions.isStopped(pending.value.repo_id),
)

/** How many days the archive being confirmed is kept before it is deleted. */
const pendingDelayDays = computed(() =>
  pending.value === null ? 0 : queuedDeletions.delayDays(pending.value.repo_id),
)

/** Whether it is not known (yet) if the archive being confirmed is kept at first. */
const pendingIsUnknown = computed(
  () => pending.value !== null && !queuedDeletions.isKnown(pending.value.repo_id),
)

/** What the confirmation says is done to the archive. */
const pendingVerb = computed(() => {
  if (pendingIsQueued.value) return 'Queue'
  return pendingIsUnknown.value || pendingDelayDays.value > 0 ? 'Delete' : 'Permanently delete'
})

/** The queued archive an admin wants deleted without waiting any longer. */
const deletingNow = ref<RepoArchive | null>(null)

/**
 * Whether a delete of `archive` is in flight: one asked for here, or one an
 * append-only repository has on its queue, which outlives a page reload.
 */
function beingDeleted(archive: RepoArchive): boolean {
  return isDeleting(archive) || queuedDeletions.isDeleting(archive)
}

// `beingDeleted` is a function over private refs, so the selector - which needs
// the whole set to render its rows - gets the copies it covers instead.
const deletingList = computed(() => props.archives.filter(beingDeleted).map(archiveKey))

const selectedDeleting = computed(() => selected.value !== null && beingDeleted(selected.value))

const selectedWaitingReason = computed(() =>
  selected.value === null ? null : queuedDeletions.waitingReason(selected.value),
)

const selectedDueAt = computed(() =>
  selected.value === null ? null : queuedDeletions.dueAt(selected.value),
)

const selectedQueued = computed(
  () => selected.value !== null && queuedDeletions.isQueued(selected.value),
)

/**
 * The parent owns the WebSocket subscription, so it forwards the events that
 * touch archive state here rather than this component opening its own.
 */
defineExpose({
  isDeleting,
  pending,
  request,
  confirm,
  /** Clears the search and collapse state, e.g. when the repository changes. */
  resetList(): void {
    selector.value?.reset()
  },
  // Forwarded rather than recomputed by the caller: the selector's list already
  // decides what "unmatched" means, and a second definition beside it is free
  // to drift the day that rule changes.
  unmatchedCount: computed(() => selector.value?.unmatchedCount ?? 0),
  unmatchedHostnames: computed<string[]>(() => selector.value?.unmatchedHostnames ?? []),
  /** The server names the archive that finished deleting, so drop its marker. */
  onArchiveDeleted(name: string, repoId: number): void {
    forget(name, repoId)
    // Only when the cleared copy is the one on screen: the same name exists in
    // every repository a schedule targets, and another repository's delete
    // says nothing about what this pane is showing.
    if (sameArchive(selected.value, { repo_id: repoId, name })) selected.value = null
  },
  onDataChanged(): void {
    pruneToPresent()
    void queuedDeletions.reload()
  },
  onRepoIdle: sweepIdle,
})
</script>

<template>
  <ArchiveBrowserLayout
    narrow-list
    :detail-open="selected !== null || fileSearch !== null"
  >
    <template #list>
      <ArchiveSelector
        ref="selector"
        :selected="selected"
        :archives="archives"
        :loading="loading"
        :error="error"
        :deleting-keys="deletingList"
        :queued-keys="queuedDeletions.queuedKeys.value"
        :due-dates="queuedDeletions.dueDates.value"
        :hide-controls="hideControls"
        :file-search="!hideControls"
        refreshable
        :empty-title="emptyTitle"
        :empty-description="emptyDescription"
        @update:selected="openFromList"
        @search-files="openFileSearch"
        @refresh="reload(false)"
      >
        <template
          v-if="$slots.actions"
          #actions
        >
          <slot name="actions" />
        </template>
        <template
          v-if="$slots.banner"
          #banner
        >
          <slot name="banner" />
        </template>
      </ArchiveSelector>
    </template>

    <template #browser>
      <div class="explorer-detail">
        <button
          class="btn btn-sm btn-ghost explorer-back"
          type="button"
          @click="backToList"
        >
          <ChevronLeft :size="14" />
          All archives
        </button>
        <FileSearch
          v-if="fileSearch !== null"
          :query="fileSearch.query"
          :archives="fileSearch.archives"
          @close="fileSearch = null"
          @open="openHit"
        />
        <div
          v-else
          class="panel panel--sectioned browser-panel"
        >
          <ArchiveFileBrowser
            :repo-id="selected?.repo_id ?? null"
            :repo-name="selected?.repo_name ?? ''"
            :archive="selected"
            :archive-key="selected === null ? null : archiveKey(selected)"
            :archives="sameRepoArchives"
            :is-admin="isAdmin"
            :deleting="selectedDeleting"
            :queued="selectedQueued"
            :due-at="selectedDueAt"
            :waiting-reason="selectedWaitingReason"
            :keeping="queuedDeletions.keeping.value"
            :path-query-key="pathQueryKey"
            :route-archive-name="routeArchiveName"
            :reveal="reveal"
            @delete-archive="selected !== null && request(selected)"
            @delete-now="deletingNow = selected"
            @keep-archive="selected !== null && queuedDeletions.keep(selected)"
            @revealed="reveal = null"
          />
        </div>
      </div>
    </template>
  </ArchiveBrowserLayout>

  <BaseModal
    :open="pending !== null"
    :title="pendingIsQueued ? 'Queue archive deletion' : 'Delete archive'"
    size="sm"
    @close="close"
  >
    <div class="archive-delete-message">
      <div class="archive-delete-icon">
        <Trash2 :size="20" />
      </div>
      <div>
        <p>
          {{ pendingVerb }}
          <strong>{{ pending?.name }}</strong>
          <template v-if="pending?.repo_name">
            {{ pendingIsQueued ? 'for deletion from' : 'from' }}
            <strong>{{ pending.repo_name }}</strong>
          </template>
          ?
        </p>
        <p
          v-if="pendingIsQueued"
          class="muted"
        >
          Maintenance of this append-only repository is stopped, so nothing is removed now. Once
          maintenance is resumed, its next run deletes the archive, and until then you can keep it.
        </p>
        <p
          v-else-if="pendingDelayDays > 0"
          class="muted"
        >
          This append-only repository keeps the archive for
          {{ pendingDelayDays === 1 ? '1 more day' : `${pendingDelayDays} more days` }}, in which
          you can change your mind. After that it is deleted and cannot be recovered.
        </p>
        <p
          v-else-if="pendingIsUnknown"
          class="muted"
        >
          If this repository keeps deleted archives for some days, you can change your mind until
          then. If it does not, the archive cannot be recovered.
        </p>
        <p
          v-else
          class="muted"
        >
          This archive and its stored backup data cannot be recovered.
        </p>
        <label class="archive-delete-force">
          <input
            v-model="forced"
            type="checkbox"
            :disabled="deleteLoading"
          />
          Force delete
        </label>
        <p class="muted">
          Only for an archive borg cannot delete because its metadata is damaged. Borg skips what it
          cannot read, so data only this archive used may stay in the repository as orphaned chunks.
        </p>
      </div>
    </div>
    <template #footer>
      <button
        class="btn btn-ghost"
        :disabled="deleteLoading"
        @click="close"
      >
        Cancel
      </button>
      <button
        class="btn btn-danger"
        :disabled="deleteLoading"
        @click="confirm"
      >
        {{ deleteLoading ? 'Deleting...' : confirmLabel }}
      </button>
    </template>
  </BaseModal>

  <DeleteArchiveNowDialog
    :repo-id="deletingNow?.repo_id ?? null"
    :archive-name="deletingNow?.name ?? null"
    @close="deletingNow = null"
    @started="queuedDeletions.reload()"
  />
</template>

<style scoped>
.explorer-detail {
  display: flex;
  flex-direction: column;
  align-items: stretch;
  gap: var(--space-4);
}

/* Only the phone layout shows one pane at a time, so only there is there a
   list to go back to. */
.explorer-back {
  display: none;
}

@media (max-width: 768px) {
  .explorer-back {
    display: inline-flex;
    align-self: flex-start;
    padding-left: 0;
    border-color: transparent;
    background: none;
    color: var(--accent);
  }
}

/* The card's menu drops out of its header, so the card must not clip it. */
.browser-panel {
  min-height: 18rem;
  overflow: visible;
}

.archive-delete-message {
  display: flex;
  gap: var(--space-6);
  align-items: flex-start;
}

.archive-delete-force {
  display: flex;
  align-items: center;
  gap: var(--space-3);
}

.archive-delete-icon {
  display: flex;
  align-items: center;
  justify-content: center;
  width: 2.75rem;
  height: 2.75rem;
  flex: 0 0 auto;
  border-radius: 50%;
  color: var(--danger);
  background: var(--danger-subtle);
}
</style>
