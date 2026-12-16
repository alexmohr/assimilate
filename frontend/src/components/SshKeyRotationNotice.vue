<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { computed } from 'vue'
import { AlertTriangle, ChevronRight } from '@lucide/vue'
import type { SshAgentReload, SshKeyRegeneratedResponse } from '../types/generated'

/**
 * What still needs doing after the repository key was regenerated: an SSH
 * agent that kept the old key, and the append-only repositories, whose hosts
 * restrict only the old key until append-only is reapplied.
 */
const props = defineProps<{
  result: SshKeyRegeneratedResponse
}>()

// Read defensively: an answer that lacks these fields (a server older than the
// page) shows the new key and nothing else.
const agent = computed<SshAgentReload | undefined>(() => props.result.ssh_agent)
const agentFailure = computed<string | null>(() =>
  agent.value?.status === 'failed' ? agent.value.message : null,
)
const repos = computed(() => props.result.append_only_repos ?? [])
</script>

<template>
  <div
    v-if="agentFailure !== null"
    class="callout callout--warning"
    role="alert"
    data-testid="ssh-agent-reload-failed"
  >
    <AlertTriangle :size="16" />
    <p>
      <strong>The server's SSH agent still offers the old key.</strong>
      {{ agentFailure }}. Backups sign with the old key until the server restarts.
    </p>
  </div>
  <p
    v-else-if="agent?.status === 'no_agent'"
    class="field-hint"
    data-testid="ssh-agent-none"
  >
    The server runs without an SSH agent, so there was none to load the new key into.
  </p>
  <div
    v-if="repos.length > 0"
    class="override-note"
    data-testid="ssh-key-append-only-repos"
  >
    <p class="override-lead">
      <AlertTriangle :size="14" />
      <span>
        {{ repos.length }} append-only {{ repos.length === 1 ? 'repository' : 'repositories' }}: the
        host lets in only the old key until you open the repository and choose
        <strong>Reapply</strong> under Append-only. Until then its backups fail.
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
