<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { AlertTriangle, ChevronRight } from '@lucide/vue'
import type { RepoRef } from '../types/generated'

/**
 * Append-only repositories whose host does not know a new key yet, each with a
 * link to the settings that hold Reapply. The slot says why.
 */
defineProps<{ repos: RepoRef[] }>()
</script>

<template>
  <div class="override-note">
    <p class="override-lead">
      <AlertTriangle :size="14" />
      <span>
        {{ repos.length }} append-only {{ repos.length === 1 ? 'repository' : 'repositories' }}:
        <slot />
      </span>
    </p>
    <div class="override-links">
      <RouterLink
        v-for="repo in repos"
        :key="repo.id"
        class="override-link"
        :to="{ path: `/repos/${repo.id}`, query: { tab: 'settings', section: 'append-only' } }"
      >
        <span>{{ repo.name }}</span>
        <ChevronRight :size="14" />
      </RouterLink>
    </div>
  </div>
</template>
