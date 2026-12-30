<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { RouterLink } from 'vue-router'
import type { DashboardOverview } from '../types/dashboard'
import DocsLink from './DocsLink.vue'

defineProps<{ protection: DashboardOverview['protection'] }>()
</script>

<template>
  <section
    id="protection-coverage"
    class="panel"
  >
    <div class="title-with-docs">
      <h2 class="panel-title">Protection coverage</h2>
      <DocsLink topic="dashboardCoverage" />
    </div>
    <RouterLink
      class="coverage-score"
      to="/agents?coverage=protected"
    >
      <strong>{{ protection.protected_hosts }}/{{ protection.eligible_hosts }}</strong>
      <span>eligible hosts protected</span>
    </RouterLink>
    <p
      v-if="protection.unassigned_agents.length === 0 && protection.never_succeeded_targets === 0"
      class="coverage-ok"
    >
      All eligible hosts protected
    </p>
    <dl class="coverage-facts">
      <div>
        <RouterLink to="/agents?coverage=unassigned">
          <dt>Unassigned hosts</dt>
          <dd>{{ protection.unassigned_agents.length }}</dd>
        </RouterLink>
      </div>
      <div>
        <RouterLink to="/agents?coverage=never-succeeded">
          <dt>Targets never succeeded</dt>
          <dd>{{ protection.never_succeeded_targets }}</dd>
        </RouterLink>
      </div>
      <div>
        <RouterLink to="/agents?coverage=disabled-only">
          <dt>Hosts covered only by disabled schedules</dt>
          <dd>{{ protection.disabled_only_agents.length }}</dd>
        </RouterLink>
      </div>
    </dl>
    <div
      v-if="protection.unassigned_agents.length > 0"
      class="host-links"
    >
      <RouterLink
        v-for="host in protection.unassigned_agents"
        :key="host.agent_id"
        :to="`/agents/${encodeURIComponent(host.hostname)}`"
      >
        {{ host.hostname }}
      </RouterLink>
    </div>
  </section>
</template>

<style scoped>
.coverage-score {
  display: flex;
  align-items: baseline;
  gap: var(--space-4);
  margin-bottom: var(--space-6);
  color: inherit;
  text-decoration: none;
}

.coverage-score:hover strong,
.coverage-facts a:hover dt {
  color: var(--accent);
}

.coverage-score strong {
  font-size: var(--fs-2xl);
}

.coverage-score span,
.coverage-ok {
  color: var(--text-muted);
  font-size: var(--fs-xs);
}

.coverage-ok {
  color: var(--success);
}

.coverage-facts {
  display: grid;
  gap: var(--space-4);
  margin: 0;
}

.coverage-facts div {
  border-top: 1px solid var(--border);
}

.coverage-facts a {
  display: flex;
  justify-content: space-between;
  gap: var(--space-6);
  padding-top: var(--space-4);
  color: inherit;
  text-decoration: none;
}

dt,
dd {
  margin: 0;
  font-size: var(--fs-xs);
}

dd {
  font-weight: 700;
}

.host-links {
  display: flex;
  flex-wrap: wrap;
  gap: var(--space-3);
  margin-top: var(--space-6);
}

.host-links a {
  padding: var(--space-2) var(--space-4);
  border-radius: var(--radius-pill);
  background: var(--bg-base);
  color: var(--accent);
  font-size: var(--fs-2xs);
  text-decoration: none;
}
</style>
