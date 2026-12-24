<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { computed } from 'vue'
import DurationInput from './DurationInput.vue'
import PaneRow from './PaneRow.vue'
import { humanizeMinutes } from '../utils/duration'
import { MAX_GIVE_UP_MINUTES, MAX_RECHECK_MINUTES } from '../utils/catchUp'

/**
 * The two rows nested under "Host is not always online": how often a host
 * that was away is asked whether it is back, and how long a run waits for it.
 * Shared by the repository host's and the dependency's sections, which say
 * different things about each row (the `recheckHelp` and `giveUpHelp` slots)
 * but must store them the same way. An agent announces its own return, so it
 * has no re-check row.
 */
const props = defineProps<{
  /** Prefix of the two inputs' ids, e.g. `availability` for `availability-recheck`. */
  idPrefix: string
  showRecheck: boolean
  /** `HelpHint` labels for the two rows. */
  recheckHelpLabel: string
  giveUpHelpLabel: string
}>()

const recheck = defineModel<number>('recheck', { required: true })
const giveUp = defineModel<number>('giveUp', { required: true })

/** The units each field offers, finest first - see `ScheduleSettingsTab`. */
const RECHECK_UNITS = ['minutes', 'hours', 'days'] as const
// Minutes first as the fallback: the API takes any whole number of minutes,
// and a window that is not a whole number of hours must still read as one.
const GIVE_UP_UNITS = ['minutes', 'hours', 'days', 'weeks'] as const

const giveUpHint = computed(() => {
  if (giveUp.value === 0) return 'Waits until the host is back.'
  if (Number.isNaN(giveUp.value)) return undefined
  return `Reported as a failed backup after ${humanizeMinutes(giveUp.value)}.`
})
</script>

<template>
  <div class="pane-nest">
    <PaneRow
      v-if="showRecheck"
      title="Re-check every"
      :label-for="`${props.idPrefix}-recheck`"
      :help="recheckHelpLabel"
    >
      <template #help>
        <slot name="recheckHelp" />
      </template>
      <DurationInput
        :id="`${props.idPrefix}-recheck`"
        v-model="recheck"
        label="Re-check every"
        base-unit="minutes"
        :units="RECHECK_UNITS"
        :min="1"
        :max="MAX_RECHECK_MINUTES"
      />
    </PaneRow>

    <PaneRow
      title="Stop waiting after"
      :label-for="giveUp === 0 ? `${props.idPrefix}-give-up-unit` : `${props.idPrefix}-give-up`"
      :help="giveUpHelpLabel"
      :hint="giveUpHint"
    >
      <template #help>
        <slot name="giveUpHelp" />
      </template>
      <DurationInput
        :id="`${props.idPrefix}-give-up`"
        v-model="giveUp"
        label="Stop waiting after"
        base-unit="minutes"
        :units="GIVE_UP_UNITS"
        :min="1"
        :max="MAX_GIVE_UP_MINUTES"
        zero="never"
      />
    </PaneRow>
  </div>
</template>
