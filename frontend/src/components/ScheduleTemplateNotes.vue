<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { computed } from 'vue'
import { Info, TriangleAlert } from '@lucide/vue'
import { excludedLiveDatabases, remainingTemplatePaths } from '../utils/scheduleTemplate'
import type { ScheduleFormState } from '../types/scheduleForm'
import type { ScheduleTemplate } from '../types/generated'

/**
 * What to know about the sources a template filled in: that a path a host does
 * not have fails its backup, that live database files are left out in favour
 * of dumps, and the template's own notes. The first two follow the form, so
 * they go away once the user has taken the paths or excludes out.
 */
const props = defineProps<{
  template: ScheduleTemplate
  form: ScheduleFormState
  usePerHostPaths: boolean
}>()

const paths = computed(() =>
  remainingTemplatePaths(props.form, props.template, props.usePerHostPaths),
)
const liveDatabases = computed(() => excludedLiveDatabases(props.form, props.template))
</script>

<template>
  <div
    v-if="liveDatabases.length > 0 && !form.database_backup_enabled"
    class="callout callout--warning"
    role="status"
    data-testid="template-databases-lost"
  >
    <TriangleAlert :size="16" />
    <p>
      <strong>The databases on these hosts will not be backed up.</strong> Database dumps are off,
      and the excludes leave out the live files in
      <span class="mono">{{ liveDatabases.join(', ') }}</span>. Turn on Databases below, or remove
      those excludes.
    </p>
  </div>
  <div
    v-else-if="liveDatabases.length > 0"
    class="callout callout--info"
    data-testid="template-databases-dumped"
  >
    <Info :size="16" />
    <p>
      The live database files are left out (<span class="mono">{{ liveDatabases.join(', ') }}</span
      >), so the databases are in the backup only as dumps. Each host dumps the servers set up under
      its Sources › Databases. A server that is not set up there is not backed up at all.
    </p>
  </div>
  <div
    v-if="paths.length > 0"
    class="callout callout--warning"
    data-testid="template-paths-exist"
  >
    <TriangleAlert :size="16" />
    <p>
      The backup of a host fails if one of these folders does not exist there:
      <span class="mono">{{ paths.join(', ') }}</span>. Remove the ones your hosts do not have.
    </p>
  </div>
  <div
    v-if="form.files_mode === 'own'"
    class="callout callout--info"
    data-testid="template-notes"
  >
    <Info :size="16" />
    <ul class="template-notes">
      <li
        v-for="note in template.notes"
        :key="note"
      >
        {{ note }}
      </li>
    </ul>
  </div>
</template>

<style scoped>
.template-notes {
  margin: 0;
  padding: 0;
  list-style: none;
  display: flex;
  flex-direction: column;
  gap: var(--space-3);
}
</style>
