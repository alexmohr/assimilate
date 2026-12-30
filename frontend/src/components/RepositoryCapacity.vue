<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { RouterLink } from 'vue-router'
import type { DashboardRepositoryCapacity } from '../types/dashboard'
import { formatBytes, relativeTime } from '../utils/format'
import DocsLink from './DocsLink.vue'

defineProps<{ repositories: DashboardRepositoryCapacity[] }>()
</script>

<template>
  <section
    id="repository-capacity"
    class="panel"
  >
    <div class="title-with-docs">
      <h2 class="panel-title">Repository capacity</h2>
      <DocsLink topic="dashboardCapacity" />
    </div>
    <div
      v-if="repositories.length === 0"
      class="capacity-empty"
    >
      No enabled repositories
    </div>
    <RouterLink
      v-for="repo in repositories"
      :key="repo.repo_id"
      :to="`/repos/${repo.repo_id}`"
      class="capacity-row"
    >
      <span
        class="quota-dot"
        :class="`quota-${repo.quota_status}`"
      />
      <span>
        <strong>{{ repo.repo_name }}</strong>
        <small>{{ formatBytes(repo.deduplicated_size) }} deduplicated</small>
      </span>
      <span class="quota-value">
        <template v-if="repo.quota_utilization_percent !== null">
          {{ Math.round(repo.quota_utilization_percent) }}% of
          {{ formatBytes(repo.quota_bytes ?? 0) }}
        </template>
        <template v-else>No quota</template>
      </span>
      <span class="history-value">
        {{
          repo.threshold_estimate ? relativeTime(repo.threshold_estimate) : 'Insufficient history'
        }}
      </span>
    </RouterLink>
  </section>
</template>

<style scoped>
.capacity-row {
  display: grid;
  grid-template-columns: 10px minmax(0, 1fr) auto auto;
  gap: var(--space-5);
  align-items: center;
  padding: var(--space-5) 0;
  border-top: 1px solid var(--border);
  color: inherit;
  text-decoration: none;
}

.capacity-row > span:nth-child(2) {
  display: flex;
  flex-direction: column;
  min-width: 0;
}

small,
.quota-value,
.history-value,
.capacity-empty {
  color: var(--text-muted);
  font-size: var(--fs-2xs);
}

.quota-dot {
  width: 9px;
  height: 9px;
  border-radius: 50%;
}

.quota-unconfigured {
  background: var(--text-muted);
}

.quota-healthy {
  background: var(--success);
}

.quota-warning {
  background: var(--warning);
}

.quota-critical {
  background: var(--danger);
}

@media (max-width: 768px) {
  .capacity-row {
    grid-template-columns: 10px minmax(0, 1fr) auto;
  }

  .history-value {
    display: none;
  }
}
</style>
