<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { computed, onMounted, ref, watch } from 'vue'
import { listMounts, unmountArchive } from '../api/mounts'
import { useToast } from '../composables/useToast'
import { useWebSocket } from '../composables/useWebSocket'
import type { ArchiveMount } from '../types/generated'
import { extractError } from '../utils/error'
import { formatDate, relativeTime } from '../utils/format'
import { logger } from '../utils/logger'
import { mountedWhat, mountStatusLabel, mountStatusTone } from '../utils/mounts'

/**
 * The archives mounted from one repository, from a schedule's repositories or
 * on one agent, kept current from the server's `MountsChanged` pushes. Shows
 * nothing while there are none, so a page carries it at no cost; while there is
 * one it says what the mount holds up, because backups of the repository wait
 * for it.
 */
const props = defineProps<{
  /** Only this repository's mounts. */
  repoId?: number
  /** Only the mounts from these repositories, each named. */
  repoIds?: readonly number[]
  /** Only the mounts on this agent. */
  agentId?: number
  /** Gates unmounting, as restoring is. */
  isAdmin: boolean
}>()

const mounts = ref<ArchiveMount[]>([])
/** Mounts whose unmount was asked for and not answered yet. */
const unmounting = ref<readonly string[]>([])
const { error: toastError } = useToast()
const { onMessage, status } = useWebSocket()

const shown = computed(() =>
  mounts.value.filter(
    (mount) =>
      (props.repoId === undefined || mount.repo_id === props.repoId) &&
      (props.repoIds === undefined || props.repoIds.includes(mount.repo_id)) &&
      (props.agentId === undefined || mount.agent_id === props.agentId),
  ),
)

const anyActive = computed(() => shown.value.some((mount) => mount.status !== 'failed'))

let latest = 0

async function load(): Promise<void> {
  const mine = ++latest
  try {
    const listed = await listMounts()
    // Pushes follow each other quickly; only the newest read counts.
    if (mine === latest) mounts.value = listed
  } catch (e: unknown) {
    logger.warn('could not read the mounted archives', e)
  }
}

async function unmount(mount: ArchiveMount): Promise<void> {
  unmounting.value = [...unmounting.value, mount.id]
  try {
    await unmountArchive(mount.id)
    await load()
  } catch (e: unknown) {
    toastError(extractError(e))
  } finally {
    unmounting.value = unmounting.value.filter((id) => id !== mount.id)
  }
}

function isBusy(mount: ArchiveMount): boolean {
  return mount.status === 'unmounting' || unmounting.value.includes(mount.id)
}

function actionLabel(mount: ArchiveMount): string {
  if (mount.status === 'failed') return 'Dismiss'
  return isBusy(mount) ? 'Unmounting...' : 'Unmount'
}

onMessage('MountsChanged', () => {
  void load()
})

// Pushes sent while the UI WebSocket was down are lost.
watch(
  () => status.value,
  (now) => {
    if (now === 'connected') void load()
  },
)

onMounted(() => {
  void load()
})
</script>

<template>
  <section
    v-if="shown.length > 0"
    class="mounts-panel"
    data-testid="mounts-panel"
  >
    <div class="section-head">
      <h2 class="section-title">Mounted archives</h2>
    </div>
    <div class="rows">
      <div
        v-for="mount in shown"
        :key="mount.id"
        class="mount-row"
        :data-mount-id="mount.id"
      >
        <div class="mount-text">
          <span class="mount-title">
            <span class="mount-name">{{ mountedWhat(mount) }}</span>
            <span
              class="badge"
              :class="`badge--${mountStatusTone(mount.status)}`"
              >{{ mountStatusLabel(mount.status) }}</span
            >
          </span>
          <span
            v-if="mount.mount_point"
            class="mono mount-point"
            >{{ mount.mount_point }}</span
          >
          <span
            v-if="mount.error_message"
            class="state-error mount-error"
            >{{ mount.error_message }}</span
          >
          <span class="mount-meta">
            <RouterLink
              v-if="repoId === undefined"
              :to="`/repos/${mount.repo_id}`"
              >{{ mount.repo_name }}</RouterLink
            >
            <span v-if="agentId === undefined">on {{ mount.hostname }}</span>
            <span :title="formatDate(mount.requested_at)">
              {{ relativeTime(mount.requested_at)
              }}{{ mount.requested_by === null ? '' : ` by ${mount.requested_by}` }}
            </span>
            <span v-if="mount.status !== 'failed'">
              unmounts after {{ mount.idle_timeout_minutes }} min unused
            </span>
          </span>
        </div>
        <button
          v-if="isAdmin"
          class="btn btn-sm btn-ghost"
          type="button"
          :disabled="isBusy(mount)"
          @click="unmount(mount)"
        >
          {{ actionLabel(mount) }}
        </button>
      </div>
    </div>
    <p
      v-if="anyActive"
      class="field-hint"
    >
      Backups and maintenance of the repository wait until the archive is unmounted.
    </p>
  </section>
</template>

<style scoped>
.mounts-panel {
  display: flex;
  flex-direction: column;
  gap: var(--space-3);
  margin: var(--space-6) 0;
}

.mount-row {
  display: flex;
  align-items: center;
  gap: var(--space-5);
  padding: var(--space-5) var(--space-6);
  border-top: 1px solid var(--border-subtle);
  font-size: var(--fs-sm);
}

.mount-row:first-child {
  border-top: none;
}

.mount-text {
  display: flex;
  flex: 1;
  flex-direction: column;
  gap: var(--space-2);
  min-width: 0;
}

.mount-title {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--space-3);
}

/* Archive names and paths are long unbroken tokens. */
.mount-name,
.mount-point,
.mount-error {
  overflow-wrap: anywhere;
}

.mount-name {
  font-weight: 600;
}

.mount-point {
  font-size: var(--fs-xs);
}

.mount-meta {
  display: flex;
  flex-wrap: wrap;
  gap: var(--space-2) var(--space-6);
  font-size: var(--fs-xs);
  color: var(--text-muted);
}
</style>
