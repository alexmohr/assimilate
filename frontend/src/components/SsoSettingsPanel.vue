<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
/**
 * The System page's single sign-on section: the OpenID Connect provider, what
 * its groups map to, and whether everyone but one emergency account has to use
 * it. The client secret is write-only.
 */
import { computed, onMounted, reactive, ref } from 'vue'
import { Trash2 } from '@lucide/vue'
import { listGroups, type Group } from '../api/groups'
import { listRoles, type Role } from '../api/roles'
import { getSsoSettings, updateSsoSettings } from '../api/sso'
import { listUsers, type User } from '../api/users'
import { useAsyncAction } from '../composables/useAsyncAction'
import { useToast } from '../composables/useToast'
import { baseRoleOf } from '../utils/userSettings'
import BaseSpinner from './BaseSpinner.vue'
import PaneRow from './PaneRow.vue'
import ToggleSwitch from './ToggleSwitch.vue'
import type { SsoGroupMapping, SsoMappingTarget, SsoSettings } from '../types/generated'

const toast = useToast()

/** One mapping as edited; `id` only keeps the rows apart. */
interface MappingRow {
  id: number
  claimValue: string
  target: SsoMappingTarget | null
}

const { error: loadError, run: runLoad } = useAsyncAction('Failed to load single sign-on')
const { loading: saving, error: saveError, run: runSave } = useAsyncAction('Failed to save')

const loaded = ref(false)
const secretSet = ref(false)
const redirectUri = ref<string | null>(null)
const roles = ref<Role[]>([])
const groups = ref<Group[]>([])
const admins = ref<User[]>([])

const form = reactive({
  enabled: false,
  issuer: '',
  clientId: '',
  clientSecret: '',
  scopes: '',
  buttonLabel: '',
  usernameClaim: '',
  groupsClaim: '',
  autoProvision: false,
  breakGlassUserId: null as number | null,
})
const mappings = ref<MappingRow[]>([])
let nextRowId = 0

const targets = computed((): { label: string; target: SsoMappingTarget }[] => [
  ...roles.value.map((role) => ({
    label: `Role: ${role.name}`,
    target: { kind: 'role' as const, id: role.id },
  })),
  ...groups.value.map((group) => ({
    label: `Group: ${group.name}`,
    target: { kind: 'group' as const, id: group.id },
  })),
])

function fill(settings: SsoSettings): void {
  form.enabled = settings.enabled
  form.issuer = settings.issuer
  form.clientId = settings.client_id
  form.clientSecret = ''
  form.scopes = settings.scopes
  form.buttonLabel = settings.button_label
  form.usernameClaim = settings.username_claim
  form.groupsClaim = settings.groups_claim ?? ''
  form.autoProvision = settings.auto_provision
  form.breakGlassUserId = settings.break_glass_user_id
  secretSet.value = settings.client_secret_set
  redirectUri.value = settings.redirect_uri
  mappings.value = settings.mappings.map((mapping) => ({
    id: nextRowId++,
    claimValue: mapping.claim_value,
    target: mapping.target,
  }))
}

onMounted(async () => {
  await runLoad(async () => {
    const [settings, roleList, groupList, users] = await Promise.all([
      getSsoSettings(),
      listRoles(),
      listGroups(),
      listUsers(),
    ])
    roles.value = roleList
    groups.value = groupList
    admins.value = users.filter((user) => baseRoleOf(user.role) === 'admin')
    fill(settings)
    loaded.value = true
  })
})

function addMapping(): void {
  mappings.value.push({ id: nextRowId++, claimValue: '', target: null })
}

function removeMapping(id: number): void {
  mappings.value = mappings.value.filter((row) => row.id !== id)
}

/** What is sent: both halves of a row are required, so none is dropped here. */
const mappingRequests = computed((): SsoGroupMapping[] =>
  mappings.value.flatMap(({ claimValue, target }) =>
    target === null ? [] : [{ claim_value: claimValue.trim(), target }],
  ),
)

async function save(): Promise<void> {
  await runSave(async () => {
    fill(
      await updateSsoSettings({
        enabled: form.enabled,
        issuer: form.issuer.trim(),
        client_id: form.clientId.trim(),
        ...(form.clientSecret === '' ? {} : { client_secret: form.clientSecret }),
        scopes: form.scopes,
        button_label: form.buttonLabel,
        username_claim: form.usernameClaim,
        groups_claim: form.groupsClaim.trim() || null,
        auto_provision: form.autoProvision,
        break_glass_user_id: form.enabled ? form.breakGlassUserId : null,
        mappings: mappingRequests.value,
      }),
    )
    toast.success('Single sign-on saved')
  })
}
</script>

<template>
  <div class="settings-pane">
    <p class="pane-lede">
      Let users sign in through an OpenID Connect provider such as Authentik, Keycloak or Authelia.
      Agents and API tokens are not affected.
    </p>

    <div
      v-if="loadError"
      class="error-banner"
    >
      {{ loadError }}
    </div>
    <BaseSpinner
      v-else-if="!loaded"
      size="lg"
    />
    <form
      v-else
      class="form-stack"
      @submit.prevent="save"
    >
      <div class="pane-rows">
        <PaneRow title="Enable single sign-on">
          <ToggleSwitch
            v-model="form.enabled"
            label="Enable single sign-on"
          />
        </PaneRow>
        <PaneRow
          help="redirect URI"
          title="Redirect URI"
        >
          <span
            v-if="redirectUri"
            class="mono sso-redirect-uri"
            >{{ redirectUri }}</span
          >
          <span
            v-else
            class="field-hint"
            >Set the public URL under General first.</span
          >
          <template #help>
            Register this address at the provider. It comes from the server's public URL.
          </template>
        </PaneRow>
        <PaneRow
          title="Issuer URL"
          label-for="sso-issuer"
          hint="Exactly as the provider names itself, with or without a slash at the end."
        >
          <input
            id="sso-issuer"
            v-model="form.issuer"
            class="input mono"
            placeholder="https://id.example.com"
            spellcheck="false"
          />
        </PaneRow>
        <PaneRow
          title="Client ID"
          label-for="sso-client-id"
        >
          <input
            id="sso-client-id"
            v-model="form.clientId"
            class="input mono"
            autocomplete="off"
            spellcheck="false"
          />
        </PaneRow>
        <PaneRow
          title="Client secret"
          label-for="sso-client-secret"
          hint="Stored encrypted and never shown again."
        >
          <input
            id="sso-client-secret"
            v-model="form.clientSecret"
            class="input mono"
            type="password"
            autocomplete="off"
            :placeholder="secretSet ? 'Leave empty to keep the stored one' : 'Secret'"
          />
        </PaneRow>
        <PaneRow
          title="Scopes"
          label-for="sso-scopes"
        >
          <input
            id="sso-scopes"
            v-model="form.scopes"
            class="input mono"
            spellcheck="false"
          />
        </PaneRow>
        <PaneRow
          title="Button label"
          label-for="sso-button-label"
        >
          <input
            id="sso-button-label"
            v-model="form.buttonLabel"
            class="input"
          />
        </PaneRow>
      </div>

      <p class="group-label">Accounts</p>
      <div class="pane-rows">
        <PaneRow
          help="create accounts automatically"
          title="Create accounts automatically"
        >
          <ToggleSwitch
            v-model="form.autoProvision"
            label="Create accounts automatically"
          />
          <template #help>
            Everyone who can sign in at the provider gets an account here, with the viewer role. It
            is never joined to an existing account of the same name: users link that one on their
            profile, or an admin does.
          </template>
        </PaneRow>
        <PaneRow
          title="Username claim"
          label-for="sso-username-claim"
        >
          <input
            id="sso-username-claim"
            v-model="form.usernameClaim"
            class="input mono"
            spellcheck="false"
          />
        </PaneRow>
        <PaneRow
          help="password sign-in"
          title="Password sign-in"
          label-for="sso-break-glass"
        >
          <select
            id="sso-break-glass"
            v-model="form.breakGlassUserId"
            class="input select-input"
            :disabled="!form.enabled"
          >
            <option :value="null">Everyone</option>
            <option
              v-for="admin in admins"
              :key="admin.id"
              :value="admin.id"
            >
              Only {{ admin.username }}
            </option>
          </select>
          <template #help>
            Choosing one admin requires single sign-on from everyone else. That admin keeps their
            password for when the provider is down. Somebody has to have signed in through the
            provider first, so a wrong setting cannot lock everyone out.
          </template>
        </PaneRow>
      </div>

      <p class="group-label">Groups</p>
      <div class="pane-rows">
        <PaneRow
          title="Groups claim"
          label-for="sso-groups-claim"
          hint="Leave empty to manage roles and groups only here."
        >
          <input
            id="sso-groups-claim"
            v-model="form.groupsClaim"
            class="input mono"
            placeholder="groups"
            spellcheck="false"
          />
        </PaneRow>
        <PaneRow
          help="mappings"
          title="Mappings"
          stack
        >
          <template #help>
            At every sign-in, a user gets the roles and groups their provider groups map to and
            loses the mapped ones they no longer belong to. Roles and groups without a mapping stay
            as they are, and the last admin with a password keeps the admin role.
          </template>
          <div class="sso-mappings">
            <div
              v-for="(row, index) in mappings"
              :key="row.id"
              class="sso-mapping"
              data-testid="sso-mapping"
            >
              <input
                v-model="row.claimValue"
                class="input mono"
                placeholder="Group at the provider"
                required
                spellcheck="false"
                :aria-label="`Provider group ${index + 1}`"
              />
              <select
                v-model="row.target"
                class="input select-input"
                required
                :aria-label="`Role or group ${index + 1}`"
              >
                <option
                  :value="null"
                  disabled
                >
                  Role or group
                </option>
                <option
                  v-for="option in targets"
                  :key="option.label"
                  :value="option.target"
                >
                  {{ option.label }}
                </option>
              </select>
              <button
                class="btn btn-ghost btn-icon"
                type="button"
                :aria-label="`Remove mapping ${index + 1}`"
                @click="removeMapping(row.id)"
              >
                <Trash2 :size="14" />
              </button>
            </div>
            <button
              class="btn btn-ghost btn-sm sso-add-mapping"
              type="button"
              @click="addMapping"
            >
              Add mapping
            </button>
          </div>
        </PaneRow>
      </div>

      <div
        v-if="saveError"
        class="form-error"
      >
        {{ saveError }}
      </div>
      <div class="info-actions">
        <button
          class="btn btn-primary"
          type="submit"
          :disabled="saving"
        >
          {{ saving ? 'Saving...' : 'Save' }}
        </button>
      </div>
    </form>
  </div>
</template>

<style scoped>
.sso-redirect-uri {
  overflow-wrap: anywhere;
}

.sso-mappings {
  display: flex;
  flex-direction: column;
  gap: var(--space-4);
}

.sso-mapping {
  display: grid;
  grid-template-columns: 1fr 1fr auto;
  gap: var(--space-4);
}

.sso-add-mapping {
  align-self: flex-start;
}
</style>
