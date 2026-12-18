<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { computed } from 'vue'
import { CircleArrowUp } from '@lucide/vue'
import BaseSpinner from './BaseSpinner.vue'
import { rolloutSummary } from '../utils/agentUpgrade'
import type { UpgradeRolloutResponse } from '../types/generated'

/**
 * The Agents page's one-line call-out about agent versions: a rollout under
 * way (or one that finished with failures) wins, since it reopens the
 * progress; otherwise how many agents run an older version than the server
 * ships, with the action that upgrades them.
 */
const props = defineProps<{
  /** How many agents can be upgraded. */
  behind: number
  targetVersion: string | null
  rollout: UpgradeRolloutResponse | null
}>()

const emit = defineEmits<{ upgrade: []; view: [] }>()

const summary = computed(() => (props.rollout ? rolloutSummary(props.rollout) : null))

const showRollout = computed(
  () =>
    props.rollout !== null &&
    (props.rollout.state !== 'finished' || (summary.value?.failed ?? 0) > 0),
)
</script>

<template>
  <div
    v-if="showRollout && rollout && summary"
    class="notice-bar"
    role="status"
    data-testid="agent-upgrade-running"
  >
    <BaseSpinner
      v-if="rollout.state !== 'finished'"
      size="sm"
      label="Upgrading agents"
    />
    <div class="notice-bar-text">
      <span class="notice-bar-title">
        {{
          rollout.state === 'finished'
            ? `Upgrade finished with errors · ${summary.done} of ${summary.total} upgraded`
            : `Upgrading ${summary.settled} of ${summary.total} agents`
        }}
      </span>
    </div>
    <button
      type="button"
      class="btn btn-sm btn-ghost"
      @click="emit('view')"
    >
      View progress
    </button>
  </div>
  <div
    v-else-if="behind > 0 && targetVersion"
    class="notice-bar"
    data-testid="agent-upgrade-notice"
  >
    <CircleArrowUp :size="16" />
    <div class="notice-bar-text">
      <span>
        {{ behind === 1 ? '1 agent runs' : `${behind} agents run` }} an older version than
        <span class="mono">{{ targetVersion }}</span>, the version this server ships.
      </span>
    </div>
    <button
      type="button"
      class="btn btn-sm"
      @click="emit('upgrade')"
    >
      Upgrade all
    </button>
  </div>
</template>
