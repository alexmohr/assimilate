<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts" generic="T extends ApiTokenRow">
import { Trash2 } from '@lucide/vue'
import { formatDate } from '../utils/format'
import { badgeClass } from '../utils/badge'
import {
  tokenExpiryState,
  tokenScopeLabel,
  tokenScopeTone,
  type ApiTokenRow,
} from '../utils/apiToken'
import { permissionSummary } from '../utils/tokenPermissions'

defineProps<{
  tokens: T[]
}>()

defineEmits<{
  delete: [token: T]
}>()
</script>

<template>
  <div class="table-wrap table-wrap--framed">
    <table class="data-table data-table--stack">
      <thead>
        <tr>
          <th>Name</th>
          <th>Created</th>
          <th>Last used</th>
          <th>Expires</th>
          <th>Actions</th>
        </tr>
      </thead>
      <tbody>
        <tr
          v-for="token in tokens"
          :key="token.id"
        >
          <td class="cell-name">
            {{ token.name }}
            <!-- Only the exceptions are marked: every other token is a full one. -->
            <span
              v-if="token.scope === 'monitoring'"
              class="badge"
              :class="badgeClass(tokenScopeTone(token.scope))"
              :title="tokenScopeLabel(token.scope)"
            >
              Monitoring
            </span>
            <span
              v-else-if="token.scope === 'restricted'"
              class="badge"
              :class="badgeClass(tokenScopeTone(token.scope))"
              :title="token.permissions ? permissionSummary(token.permissions) : undefined"
            >
              {{ tokenScopeLabel(token.scope) }}
            </span>
            <div
              v-if="token.scope === 'restricted' && token.permissions"
              class="token-permissions muted"
            >
              {{ permissionSummary(token.permissions) }}
            </div>
          </td>
          <td
            data-label="Created"
            class="cell-date"
          >
            {{ formatDate(token.created_at) }}
          </td>
          <td
            data-label="Last used"
            class="cell-date"
          >
            {{ formatDate(token.last_used_at, 'Never') }}
          </td>
          <!-- An expired token is red, one expiring within two weeks amber. -->
          <td
            data-label="Expires"
            class="cell-date"
            :class="`token-expiry--${tokenExpiryState(token.expires_at)}`"
          >
            <template v-if="tokenExpiryState(token.expires_at) === 'expired'">
              Expired {{ formatDate(token.expires_at ?? null) }}
            </template>
            <template v-else>{{ formatDate(token.expires_at ?? null, 'Never') }}</template>
          </td>
          <td>
            <button
              class="btn btn-sm btn-ghost btn-danger-text"
              title="Delete"
              @click="$emit('delete', token)"
            >
              <Trash2 :size="14" />
            </button>
          </td>
        </tr>
      </tbody>
    </table>
  </div>
</template>

<style scoped>
.cell-name {
  font-weight: 600;
  color: var(--text-primary);

  & .badge {
    margin-left: var(--space-3);
  }
}
.token-permissions {
  font-weight: 400;
  font-size: var(--fs-xs);
}

.token-expiry--soon {
  color: var(--warning);
}

.token-expiry--expired {
  color: var(--danger);
}

.token-expiry--none {
  color: var(--text-muted);
}
</style>
