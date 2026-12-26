<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { Shield } from '@lucide/vue'
import type { HostProtection } from '../types/generated'
import { badgeClass } from '../utils/badge'
import { missingRules, protectionTone, scoreLabel } from '../utils/protection'

/** A host's protection score. Renders nothing while there is none. */
defineProps<{
  host: HostProtection | undefined
  /** An icon in place of the word, for a row of a list. */
  compact?: boolean
}>()
</script>

<template>
  <span
    v-if="host && host.score !== null"
    class="badge"
    :class="badgeClass(protectionTone(host.score))"
    data-testid="protection-badge"
    :title="`Protection score ${scoreLabel(host)}. Missing: ${missingRules(host)}`"
  >
    <Shield
      v-if="compact"
      :size="12"
      aria-label="Protection"
    />
    <template v-else>Protection</template>
    {{ scoreLabel(host) }}
  </span>
</template>
