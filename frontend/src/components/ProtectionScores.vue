<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { computed } from 'vue'
import { RouterLink } from 'vue-router'
import { useListSort } from '../composables/useListSort'
import { useProtection } from '../composables/useProtection'
import { badgeClass } from '../utils/badge'
import { agentLink } from '../utils/agent'
import { compareScores, missingRules, protectionTone, scoreLabel } from '../utils/protection'
import SortControls from './SortControls.vue'
import DocsLink from './DocsLink.vue'

/** The protection score of each host, the worst first. */

/** How many hosts fit before the panel outgrows the dashboard. */
const SHOWN = 10

type SortField = 'score' | 'hostname'
const SORT_OPTIONS: readonly { field: SortField; label: string }[] = [
  { field: 'score', label: 'Score' },
  { field: 'hostname', label: 'Name' },
]
const { field, direction, toggle, sign } = useListSort<SortField>('score', 'asc', {
  key: 'dashboard-protection-sort',
  fields: SORT_OPTIONS.map((option) => option.field),
})

const all = useProtection()
const hosts = computed(() =>
  [...all.value].sort((a, b) => {
    const byName = a.hostname.localeCompare(b.hostname)
    switch (field.value) {
      case 'score':
        return compareScores(a, b, sign()) || byName
      case 'hostname':
        return byName * sign()
    }
  }),
)
</script>

<template>
  <section
    v-if="hosts.length > 0"
    id="protection-scores"
    class="panel"
  >
    <div class="panel-header">
      <div class="title-with-docs">
        <h2 class="panel-title">Protection scores</h2>
        <DocsLink topic="protectionScore" />
      </div>
      <SortControls
        :field="field"
        :direction="direction"
        :options="SORT_OPTIONS"
        hide-label
        @toggle="toggle"
      />
    </div>
    <div class="table-wrap">
      <table class="data-table data-table--compact">
        <thead>
          <tr>
            <th>Host</th>
            <th>Score</th>
            <th>Missing</th>
          </tr>
        </thead>
        <tbody>
          <tr
            v-for="host in hosts.slice(0, SHOWN)"
            :key="host.agent_id"
          >
            <td>
              <RouterLink :to="agentLink(host)">{{ host.hostname }}</RouterLink>
              <span
                v-if="host.domain"
                class="muted"
              >
                ({{ host.domain }})</span
              >
            </td>
            <td>
              <span
                class="badge"
                :class="badgeClass(protectionTone(host.score))"
                >{{ scoreLabel(host) }}</span
              >
            </td>
            <td>{{ missingRules(host) }}</td>
          </tr>
        </tbody>
      </table>
    </div>
    <RouterLink
      v-if="hosts.length > SHOWN"
      class="protection-all"
      to="/agents"
      >All {{ hosts.length }} hosts</RouterLink
    >
  </section>
</template>

<style scoped>
.protection-all {
  display: inline-block;
  margin-top: var(--space-5);
  font-size: var(--fs-xs);
}
</style>
