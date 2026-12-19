<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import type { UpgradeSshForm } from '../utils/agentUpgrade'

/**
 * The SSH login for one host upgraded over SSH: host, user, password and port
 * in a row. Host is for a machine reached under another name than its
 * hostname, such as a fully qualified domain name. Shared by the review step
 * and a failed host's retry in the upgrade dialog, so a retry can change what
 * the first attempt used.
 */
defineProps<{
  /** Prefix for element ids, unique per host. */
  idPrefix: string
  /** The host the login is for, to tell the fields of several hosts apart. */
  host: string
  /** Where the server connects when Host is left empty, shown as its placeholder. */
  defaultHost: string
}>()

const form = defineModel<UpgradeSshForm>({ required: true })
</script>

<template>
  <div class="field-row upgrade-ssh-fields">
    <div class="field">
      <label
        class="field-label"
        :for="`${idPrefix}-host`"
        >Host</label
      >
      <input
        :id="`${idPrefix}-host`"
        v-model="form.host"
        class="input input-sm mono"
        :placeholder="defaultHost"
        autocomplete="off"
        spellcheck="false"
        :aria-label="`SSH host for ${host}`"
      />
    </div>
    <div class="field">
      <label
        class="field-label"
        :for="`${idPrefix}-user`"
        >User</label
      >
      <input
        :id="`${idPrefix}-user`"
        v-model="form.user"
        class="input input-sm mono"
        placeholder="root"
        autocomplete="off"
        spellcheck="false"
        :aria-label="`SSH user for ${host}`"
      />
    </div>
    <div class="field">
      <label
        class="field-label"
        :for="`${idPrefix}-password`"
        >Password</label
      >
      <input
        :id="`${idPrefix}-password`"
        v-model="form.password"
        class="input input-sm mono"
        type="password"
        placeholder="Empty = server SSH key"
        autocomplete="new-password"
        :aria-label="`SSH password for ${host}`"
      />
    </div>
    <div class="field field-narrow">
      <label
        class="field-label"
        :for="`${idPrefix}-port`"
        >Port</label
      >
      <input
        :id="`${idPrefix}-port`"
        v-model.number="form.port"
        class="input input-sm"
        type="number"
        min="1"
        max="65535"
        :aria-label="`SSH port for ${host}`"
      />
    </div>
  </div>
</template>

<style scoped>
.upgrade-ssh-fields {
  flex-wrap: wrap;
}
</style>
