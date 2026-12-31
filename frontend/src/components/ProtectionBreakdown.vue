<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { computed } from 'vue'
import { RouterLink } from 'vue-router'
import { useHostProtection } from '../composables/useProtection'
import { badgeClass } from '../utils/badge'
import {
  fixRoute,
  outcomeLabel,
  outcomeTone,
  protectionTone,
  rankedRules,
  ruleLabel,
  rulePoints,
  scoreLabel,
} from '../utils/protection'

/** What a host's protection score is made of, and where to fix what is missing. */
const props = defineProps<{ agentId: number }>()

const host = useHostProtection(() => props.agentId)
/** A rule the host has no need of asks for nothing, so it is left out. */
const rules = computed(() =>
  rankedRules(host.value?.rules ?? []).filter((result) => result.outcome !== 'not_applicable'),
)
</script>

<template>
  <section
    v-if="host"
    class="panel"
    data-testid="protection-breakdown"
  >
    <div class="panel-header">
      <h2 class="panel-title">Protection score</h2>
      <span
        class="badge"
        :class="badgeClass(protectionTone(host.score))"
        >{{ host.score === null ? 'Not known yet' : scoreLabel(host) }}</span
      >
    </div>
    <p class="protection-note">
      The points earned out of those that count. What is unknown does not count.
      <template v-if="host.limited_view">
        Only the repositories you may see are taken into account.
      </template>
    </p>
    <div class="table-wrap">
      <table class="data-table data-table--compact">
        <thead>
          <tr>
            <th>Rule</th>
            <th>Result</th>
            <th>Points</th>
            <th>Why</th>
            <th></th>
          </tr>
        </thead>
        <tbody>
          <tr
            v-for="result in rules"
            :key="result.rule"
            :data-rule="result.rule"
          >
            <td class="name-cell">{{ ruleLabel(result.rule) }}</td>
            <td>
              <span
                class="badge"
                :class="badgeClass(outcomeTone(result.outcome))"
                >{{ outcomeLabel(result.outcome) }}</span
              >
            </td>
            <td class="protection-points">{{ rulePoints(result) }}</td>
            <td>{{ result.detail }}</td>
            <td>
              <RouterLink
                v-if="result.fix"
                :to="fixRoute(result.fix, agentId)"
                :aria-label="`Fix: ${ruleLabel(result.rule)}`"
                >Fix</RouterLink
              >
            </td>
          </tr>
        </tbody>
      </table>
    </div>
  </section>
</template>

<style scoped>
.protection-note {
  margin: 0 0 var(--space-5);
  color: var(--text-muted);
  font-size: var(--fs-xs);
}

.protection-points {
  white-space: nowrap;
}
</style>
