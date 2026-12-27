<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import type { ApiTokenScope, RepoPermission, RolePermission } from '../types/generated'
import { getEffectivePermissions } from '../api/users'
import { listRepos } from '../api/repos'
import { useAuthStore } from '../stores/auth'
import { extractError } from '../utils/error'
import {
  ADMIN_ONLY_ROLE_PERMISSIONS,
  REPO_PERMISSIONS,
  ROLE_PERMISSIONS,
  draftProblem,
  heldRolePermissions,
  isSpanning,
  type TokenPermissionDraft,
} from '../utils/tokenPermissions'
import BaseSpinner from './BaseSpinner.vue'

/**
 * What a new API token may do: act as its owner everywhere, only scrape
 * `/metrics`, or hold just the permissions picked here - optionally on only
 * some repositories. Shared by the Profile's and the admin Tokens page's
 * create dialogs.
 */
const scope = defineModel<ApiTokenScope>({ required: true })
const draft = defineModel<TokenPermissionDraft>('permissions', { required: true })

const props = defineProps<{
  idPrefix: string
  /**
   * Whether a monitoring token is offered; only an admin may create one.
   * With it the access is a choice of three, without it a checkbox.
   */
  allowMonitoring: boolean
  /** The access select's id; `<idPrefix>-scope` unless given. */
  scopeId?: string
}>()

const scopeId = computed(() => props.scopeId ?? `${props.idPrefix}-scope`)

const authStore = useAuthStore()

/** The role permissions the user holds, the only ones a token of theirs can. */
const held = ref<RolePermission[]>([])
const repos = ref<{ id: number; name: string }[]>([])
const loading = ref(false)
const loadError = ref('')
let loaded = false

async function loadOptions(): Promise<void> {
  const userId = authStore.user?.id
  if (loaded || userId === undefined) return
  loading.value = true
  loadError.value = ''
  try {
    const [role, repoList] = await Promise.all([getEffectivePermissions(userId), listRepos()])
    held.value = heldRolePermissions(role)
    repos.value = repoList
      .map((repo) => ({ id: repo.id, name: repo.name }))
      .sort((a, b) => a.name.localeCompare(b.name))
    loaded = true
  } catch (e: unknown) {
    loadError.value = extractError(e, 'Failed to load your permissions')
  } finally {
    loading.value = false
  }
}

watch(
  scope,
  (value) => {
    if (value === 'restricted') void loadOptions()
  },
  { immediate: true },
)

const roleOptions = computed(() =>
  ROLE_PERMISSIONS.filter(
    (p) => held.value.includes(p.value) && !ADMIN_ONLY_ROLE_PERMISSIONS.includes(p.value),
  ),
)

function blocked(permission: RolePermission): boolean {
  return draft.value.limitRepos && isSpanning(permission)
}

/** `list` with `item` added, or taken out when it is already there. */
function toggled<T>(list: readonly T[], item: T): T[] {
  return list.includes(item) ? list.filter((entry) => entry !== item) : [...list, item]
}

function toggleRole(permission: RolePermission): void {
  draft.value = {
    ...draft.value,
    rolePermissions: toggled(draft.value.rolePermissions, permission),
  }
}

function toggleRepoPermission(permission: RepoPermission): void {
  draft.value = {
    ...draft.value,
    repoPermissions: toggled(draft.value.repoPermissions, permission),
  }
}

function toggleRepo(id: number): void {
  draft.value = { ...draft.value, repoIds: toggled(draft.value.repoIds, id) }
}

/** Limiting to repositories drops what no repository list can bound. */
function setLimit(limit: boolean): void {
  draft.value = {
    ...draft.value,
    limitRepos: limit,
    rolePermissions: limit
      ? draft.value.rolePermissions.filter((p) => !isSpanning(p))
      : draft.value.rolePermissions,
  }
}

const problem = computed(() => draftProblem(draft.value))

function hintFor(value: ApiTokenScope): string {
  switch (value) {
    case 'monitoring':
      return 'Can only scrape /metrics.'
    case 'restricted':
      return 'Holds only the permissions picked below, and never more than you do.'
    case 'full':
      return 'Acts as you on every API endpoint.'
  }
}

const scopeHint = computed(() => hintFor(scope.value))
</script>

<template>
  <!-- An admin picks one of three; anyone else only whether to restrict. -->
  <div
    v-if="props.allowMonitoring"
    class="field"
  >
    <label
      class="field-label"
      :for="scopeId"
      >Access</label
    >
    <select
      :id="scopeId"
      v-model="scope"
      class="input"
    >
      <option value="full">Full access</option>
      <option value="restricted">Restricted</option>
      <option value="monitoring">Monitoring (read-only)</option>
    </select>
    <span class="field-hint">{{ scopeHint }}</span>
  </div>
  <div
    v-else
    class="field"
  >
    <label class="perm-checkbox">
      <input
        :id="`${props.idPrefix}-restricted`"
        type="checkbox"
        :checked="scope === 'restricted'"
        @change="scope = scope === 'restricted' ? 'full' : 'restricted'"
      />
      <span>Only with the permissions I pick</span>
    </label>
    <span class="field-hint">{{ scopeHint }}</span>
  </div>

  <template v-if="scope === 'restricted'">
    <div
      v-if="loading"
      class="loading-row"
    >
      <BaseSpinner size="sm" />
    </div>
    <div
      v-else-if="loadError"
      class="form-error"
    >
      {{ loadError }}
    </div>
    <template v-else>
      <div class="field">
        <span class="field-label">Repository permissions</span>
        <div
          class="permissions-grid"
          :data-testid="`${props.idPrefix}-repo-permissions`"
        >
          <label
            v-for="perm in REPO_PERMISSIONS"
            :key="perm.value"
            class="perm-checkbox"
          >
            <input
              type="checkbox"
              :checked="draft.repoPermissions.includes(perm.value)"
              :value="perm.value"
              @change="toggleRepoPermission(perm.value)"
            />
            <span>{{ perm.label }}</span>
          </label>
        </div>
      </div>

      <div class="field">
        <label class="perm-checkbox">
          <input
            :id="`${props.idPrefix}-limit-repos`"
            type="checkbox"
            :checked="draft.limitRepos"
            @change="setLimit(!draft.limitRepos)"
          />
          <span>Only on some repositories</span>
        </label>
        <div
          v-if="draft.limitRepos"
          class="permissions-grid token-repo-list"
          :data-testid="`${props.idPrefix}-repos`"
        >
          <label
            v-for="repo in repos"
            :key="repo.id"
            class="perm-checkbox"
          >
            <input
              type="checkbox"
              :checked="draft.repoIds.includes(repo.id)"
              @change="toggleRepo(repo.id)"
            />
            <span>{{ repo.name }}</span>
          </label>
          <span
            v-if="repos.length === 0"
            class="muted"
            >You cannot reach any repository.</span
          >
        </div>
        <span class="field-hint">
          {{
            draft.limitRepos
              ? 'The token reaches these repositories and nothing else.'
              : 'The token reaches every repository you can.'
          }}
        </span>
      </div>

      <div
        v-if="roleOptions.length > 0"
        class="field"
      >
        <span class="field-label">Role permissions</span>
        <div
          class="permissions-grid"
          :data-testid="`${props.idPrefix}-role-permissions`"
        >
          <label
            v-for="perm in roleOptions"
            :key="perm.value"
            class="perm-checkbox"
            :class="{ 'perm-checkbox--disabled': blocked(perm.value) }"
            :title="blocked(perm.value) ? 'Reaches past any list of repositories' : undefined"
          >
            <input
              type="checkbox"
              :checked="draft.rolePermissions.includes(perm.value)"
              :disabled="blocked(perm.value)"
              @change="toggleRole(perm.value)"
            />
            <span>{{ perm.label }}</span>
          </label>
        </div>
        <span class="field-hint">
          Delete repo makes the token an admin.
          {{
            draft.limitRepos
              ? 'A token limited to repositories cannot hold it, nor see every repository or agent.'
              : ''
          }}
        </span>
      </div>

      <span
        v-if="problem"
        class="field-hint"
        >{{ problem }}</span
      >
    </template>
  </template>
</template>

<style scoped>
.token-repo-list {
  max-height: 12rem;
  overflow-y: auto;
}
</style>
