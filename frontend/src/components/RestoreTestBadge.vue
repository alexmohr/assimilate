<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { computed } from 'vue'
import { useRestoreTests } from '../composables/useRestoreTests'
import { badgeClass } from '../utils/badge'
import { restoreTestBadge, type RestoreTestScope } from '../utils/restoreTest'

/**
 * Whether the archives of a schedule, host or repository passed their latest
 * restore tests. Renders nothing where no schedule tests its archives.
 */
const props = defineProps<{ scope: RestoreTestScope }>()

const targets = useRestoreTests(() => props.scope)
const badge = computed(() => restoreTestBadge(targets.value))
</script>

<template>
  <span
    v-if="badge"
    class="badge"
    :class="badgeClass(badge.tone)"
    data-testid="restore-test-badge"
    :title="badge.title"
  >
    <span class="badge-dot" />
    {{ badge.label }}
  </span>
</template>
