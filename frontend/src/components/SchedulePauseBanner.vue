<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { ref } from 'vue'
import { CirclePause } from '@lucide/vue'
import { getSchedulePause, resumeSchedules } from '../api/schedulePause'
import { useTimeout } from '../composables/useTimeout'
import { useToast } from '../composables/useToast'
import { useWebSocket } from '../composables/useWebSocket'
import { useAuthStore } from '../stores/auth'
import { extractError } from '../utils/error'
import { formatDateShort } from '../utils/format'
import { logger } from '../utils/logger'

/**
 * Says that every schedule is paused, wherever schedules are shown as enabled
 * or a next run is promised. Shows nothing otherwise.
 */

/** The longest delay a browser timer takes; a longer one fires at once. */
const MAX_TIMER_MS = 2_147_483_647

const auth = useAuthStore()
const toast = useToast()
const { onMessage } = useWebSocket()
const { start: startTimer, clear: clearTimer } = useTimeout()
const pausedUntil = ref<string | null>(null)
const resuming = ref(false)

function show(until: string | null): void {
  pausedUntil.value = until
  clearTimer()
  if (until === null) return
  // Nothing is pushed when a pause ends by itself.
  const left = Math.max(new Date(until).getTime() - Date.now(), 0) + 1000
  startTimer(() => void load(), Math.min(left, MAX_TIMER_MS))
}

async function load(): Promise<void> {
  try {
    show((await getSchedulePause()).paused_until)
  } catch (e: unknown) {
    logger.error('failed to load the schedule pause', e)
  }
}

async function resume(): Promise<void> {
  resuming.value = true
  try {
    show((await resumeSchedules()).paused_until)
  } catch (e: unknown) {
    toast.error(extractError(e, 'Resume schedules'))
  } finally {
    resuming.value = false
  }
}

onMessage('DataChanged', () => void load())
void load()
</script>

<template>
  <div
    v-if="pausedUntil"
    class="notice-bar"
    role="status"
    data-testid="schedule-pause"
  >
    <CirclePause :size="16" />
    <div class="notice-bar-text">
      <span class="notice-bar-title"
        >All schedules are paused until {{ formatDateShort(pausedUntil) }}</span
      >
      <span>Runs that come due before then start once, when the pause ends.</span>
    </div>
    <button
      v-if="auth.isAdmin"
      type="button"
      class="btn btn-sm"
      :disabled="resuming"
      @click="resume"
    >
      {{ resuming ? 'Resuming...' : 'Resume' }}
    </button>
  </div>
</template>
