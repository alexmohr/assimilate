<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { computed } from 'vue'
import {
  NTFY_PRIORITIES,
  serverMoved,
  serviceInfo,
  type ServiceChannelType,
  type ServiceDraft,
} from '../utils/serviceChannels'

/**
 * The fields of a messaging service channel (ntfy, Gotify, Telegram,
 * Pushover, Slack, Discord), for the new-channel wizard and the channel's own
 * page.
 */
const props = defineProps<{
  type: ServiceChannelType
  /** Marks the mandatory labels, which the create flow wants and edit does not. */
  showRequired?: boolean
  /** Whether the channel being edited has a secret saved, which is never shown. */
  hasStoredSecret?: boolean
  /** The server as saved, while editing. Its token is not sent anywhere else. */
  savedServerUrl?: string
}>()

/** Edited in place: the parent holds the draft the request is built from. */
const draft = defineModel<ServiceDraft>({ required: true })

const info = computed(() => serviceInfo(props.type))
const hasServer = computed((): boolean => props.type === 'ntfy' || props.type === 'gotify')
const needsReentry = computed(
  (): boolean =>
    hasServer.value &&
    !!props.hasStoredSecret &&
    !draft.value.clearSecret &&
    serverMoved(props.savedServerUrl, draft.value.serverUrl),
)
const secretHint = computed((): string => {
  if (needsReentry.value) {
    return `Enter the ${info.value.secretLabel.toLowerCase()} again: the saved one is only sent to the server it was saved for.`
  }
  return props.hasStoredSecret
    ? 'Saved for this channel and never shown. Type a new one only to replace it.'
    : info.value.secretHint
})
</script>

<template>
  <div
    v-if="hasServer"
    class="field"
  >
    <label
      class="field-label"
      for="service-server"
    >
      Server
      <span
        v-if="showRequired"
        class="required"
        >*</span
      >
    </label>
    <input
      id="service-server"
      v-model="draft.serverUrl"
      class="input mono"
      :placeholder="type === 'ntfy' ? 'https://ntfy.sh' : 'https://gotify.example.com'"
    />
  </div>

  <template v-if="type === 'ntfy'">
    <div class="field">
      <label
        class="field-label"
        for="service-topic"
      >
        Topic
        <span
          v-if="showRequired"
          class="required"
          >*</span
        >
      </label>
      <input
        id="service-topic"
        v-model="draft.topic"
        class="input mono"
        placeholder="backups"
      />
      <span class="field-hint">Anyone who knows a topic without access control can read it</span>
    </div>
    <div class="field-row">
      <div class="field">
        <label
          class="field-label"
          for="service-tags"
          >Tags</label
        >
        <input
          id="service-tags"
          v-model="draft.tags"
          class="input"
          placeholder="floppy_disk, backups"
        />
        <span class="field-hint">Comma-separated; an emoji short code shows as the emoji</span>
      </div>
      <div class="field field-narrow">
        <label
          class="field-label"
          for="service-ntfy-priority"
          >Priority</label
        >
        <select
          id="service-ntfy-priority"
          v-model="draft.ntfyPriority"
          class="input"
        >
          <option
            v-for="p in NTFY_PRIORITIES"
            :key="p.value"
            :value="p.value"
          >
            {{ p.label }}
          </option>
        </select>
      </div>
    </div>
  </template>

  <div
    v-if="type === 'gotify'"
    class="field"
  >
    <label
      class="field-label"
      for="service-gotify-priority"
      >Priority</label
    >
    <input
      id="service-gotify-priority"
      v-model.number="draft.gotifyPriority"
      class="input"
      type="number"
      min="0"
      max="10"
    />
    <span class="field-hint">0 to 10</span>
  </div>

  <div
    v-if="type === 'telegram'"
    class="field"
  >
    <label
      class="field-label"
      for="service-chat"
    >
      Chat ID
      <span
        v-if="showRequired"
        class="required"
        >*</span
      >
    </label>
    <input
      id="service-chat"
      v-model="draft.chatId"
      class="input mono"
      placeholder="-1001234567890"
    />
    <span class="field-hint">A number, or @ and the name of a public channel</span>
  </div>

  <div
    v-if="type === 'pushover'"
    class="field"
  >
    <label
      class="field-label"
      for="service-user"
    >
      User key
      <span
        v-if="showRequired"
        class="required"
        >*</span
      >
    </label>
    <input
      id="service-user"
      v-model="draft.userKey"
      class="input mono"
    />
    <span class="field-hint">Your user key, or the key of a delivery group</span>
  </div>

  <div class="field">
    <label
      class="field-label"
      for="service-secret"
    >
      {{ info.secretLabel }}
      <span
        v-if="showRequired && type !== 'ntfy'"
        class="required"
        >*</span
      >
    </label>
    <input
      id="service-secret"
      v-model="draft.secret"
      class="input"
      type="password"
      autocomplete="new-password"
      :disabled="draft.clearSecret"
      :placeholder="hasStoredSecret ? 'Saved - leave blank to keep it' : ''"
    />
    <span class="field-hint">{{ secretHint }}</span>
  </div>
  <label
    v-if="type === 'ntfy' && hasStoredSecret"
    class="remove-secret"
  >
    <input
      v-model="draft.clearSecret"
      type="checkbox"
      @change="draft.secret = ''"
    />
    Remove the saved token
  </label>
</template>

<style scoped>
.remove-secret {
  display: inline-flex;
  align-items: center;
  gap: var(--space-4);
  font-size: var(--fs-sm);
}
</style>
